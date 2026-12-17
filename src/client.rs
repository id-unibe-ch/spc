use std::{sync::Arc, time::Duration};

use anyhow::{Context, bail};
use reqwest::{
    Client, Response, StatusCode, Url,
    cookie::Jar,
    header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue},
    redirect::Policy,
};
use serde::Deserialize;

use crate::activity::{ActivityEntry, parse_portal_stream};
use crate::credentials::LoginProfile;
use crate::images::{Attachment, is_valid_sys_id};
use crate::incident::{
    Incident, IncidentListRequest, IncidentSummary, parse_list_response, parse_lookup_response,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const CURRENT_USER_PATH: &str = "/api/now/ui/user/current_user";
const TOKEN_HEADER: &str = "X-UserToken";
const COOKIE_NAME: &str = "glide_user_activity";
const INCIDENT_PATH: &str = "/api/now/table/incident";
const ATTACHMENT_PATH: &str = "/api/now/attachment";
const MAX_DOWNLOAD_BYTES: usize = 25 * 1024 * 1024;
const INCIDENT_FIELDS: &str = "sys_id,number,short_description,state,priority,impact,urgency,caller_id,u_affected_user,opened_by,company,assigned_to,assignment_group,u_description_html,description,u_technical_service,service_offering,business_service,comments_and_work_notes";
const PORTAL_PAGE_PATH: &str = "/api/now/sp/page";
const TICKET_PAGE_ID: &str = "ticket";
const INCIDENT_LIST_FIELDS: &str = "number,short_description,state,priority,assignment_group";

#[derive(Debug, Deserialize)]
pub struct CurrentUser {
    #[serde(default)]
    pub user_name: Option<String>,
    #[serde(default)]
    pub user_display_name: Option<String>,
}

impl CurrentUser {
    pub fn name(&self) -> &str {
        self.user_display_name
            .as_deref()
            .filter(|name| !name.is_empty())
            .or(self.user_name.as_deref())
            .unwrap_or("unknown user")
    }
}

#[derive(Deserialize)]
struct ResultEnvelope<T> {
    result: T,
}

pub struct Download {
    pub bytes: Vec<u8>,
    pub content_type: Option<String>,
}

pub struct ServiceNowClient {
    base_url: Url,
    client: Client,
    /// Used for URLs outside the portal so credentials never leave its origin.
    anonymous: Client,
}

impl ServiceNowClient {
    pub fn new(profile: &LoginProfile) -> anyhow::Result<Self> {
        let base_url = Url::parse(profile.service_endpoint())
            .context("saved service endpoint is not a valid URL")?;

        let mut headers = HeaderMap::new();
        let mut token = HeaderValue::from_str(profile.token())
            .context("saved token is not a valid header value")?;
        token.set_sensitive(true);
        headers.insert(TOKEN_HEADER, token);
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

        let jar = Jar::default();
        jar.add_cookie_str(
            &format!("{COOKIE_NAME}={}", profile.user_activity()),
            &base_url,
        );

        let client = Client::builder()
            .default_headers(headers)
            .cookie_provider(Arc::new(jar))
            .redirect(Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .build()
            .context("failed to build HTTP client")?;
        let anonymous = Client::builder()
            .redirect(Policy::limited(5))
            .timeout(REQUEST_TIMEOUT)
            .build()
            .context("failed to build HTTP client")?;

        Ok(Self {
            base_url,
            client,
            anonymous,
        })
    }

    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    pub async fn current_user(&self) -> anyhow::Result<CurrentUser> {
        let body = self.get(CURRENT_USER_PATH, &[]).await?;
        let envelope: ResultEnvelope<CurrentUser> =
            serde_json::from_slice(&body).context("unexpected current user response")?;
        Ok(envelope.result)
    }

    pub async fn list_incidents(
        &self,
        request: IncidentListRequest,
    ) -> anyhow::Result<Vec<IncidentSummary>> {
        let body = self
            .get(
                INCIDENT_PATH,
                &[
                    ("sysparm_query", "ORDERBYDESCnumber".to_owned()),
                    ("sysparm_limit", request.limit.to_string()),
                    ("sysparm_offset", request.offset.to_string()),
                    ("sysparm_fields", INCIDENT_LIST_FIELDS.to_owned()),
                    ("sysparm_display_value", "true".to_owned()),
                ],
            )
            .await?;
        parse_list_response(&body)
    }

    pub async fn incident(&self, number: &str) -> anyhow::Result<Incident> {
        let body = self
            .get(
                INCIDENT_PATH,
                &[
                    ("sysparm_query", format!("number={number}")),
                    ("sysparm_limit", "2".to_owned()),
                    ("sysparm_fields", INCIDENT_FIELDS.to_owned()),
                    ("sysparm_display_value", "true".to_owned()),
                ],
            )
            .await?;
        parse_lookup_response(&body, number)
    }

    /// Loads the incident's activity stream from the Service Portal ticket page.
    /// Returns `None` if the page does not contain a stream for this incident.
    pub async fn incident_activity(
        &self,
        incident_sys_id: &str,
    ) -> anyhow::Result<Option<Vec<ActivityEntry>>> {
        if !is_valid_sys_id(incident_sys_id) {
            bail!("incident sys_id is invalid");
        }
        let body = self
            .get(
                PORTAL_PAGE_PATH,
                &[
                    ("id", TICKET_PAGE_ID.to_owned()),
                    ("table", "incident".to_owned()),
                    ("sys_id", incident_sys_id.to_owned()),
                ],
            )
            .await?;
        parse_portal_stream(&body, incident_sys_id)
    }

    /// Lists image attachments of an incident.
    pub async fn image_attachments(
        &self,
        incident_sys_id: &str,
    ) -> anyhow::Result<Vec<Attachment>> {
        if !is_valid_sys_id(incident_sys_id) {
            bail!("incident sys_id is invalid");
        }
        let body = self
            .get(
                ATTACHMENT_PATH,
                &[
                    (
                        "sysparm_query",
                        format!(
                            "table_name=incident^table_sys_id={incident_sys_id}^content_typeSTARTSWITHimage/"
                        ),
                    ),
                    ("sysparm_fields", "sys_id,file_name,content_type".to_owned()),
                ],
            )
            .await?;
        let envelope: ResultEnvelope<Vec<Attachment>> = serde_json::from_slice(&body)
            .context("service portal returned a malformed attachment list")?;
        Ok(envelope.result)
    }

    pub async fn attachment_file(&self, sys_id: &str) -> anyhow::Result<Download> {
        if !is_valid_sys_id(sys_id) {
            bail!("attachment sys_id is invalid");
        }
        let response = self
            .send(
                self.endpoint(&format!("{ATTACHMENT_PATH}/{sys_id}/file"), &[]),
                "*/*",
            )
            .await?;
        read_download(response).await
    }

    /// Downloads a URL; portal credentials are only sent to the portal's own origin.
    pub async fn download(&self, url: &Url) -> anyhow::Result<Download> {
        if !matches!(url.scheme(), "http" | "https") {
            bail!("unsupported URL scheme {}", url.scheme());
        }
        let response = if url.origin() == self.base_url.origin() {
            self.send(url.clone(), "*/*").await?
        } else {
            let response = self
                .anonymous
                .get(url.clone())
                .send()
                .await
                .with_context(|| {
                    format!("request to {} failed", url.host_str().unwrap_or("host"))
                })?;
            if !response.status().is_success() {
                bail!(
                    "{} returned {}",
                    url.host_str().unwrap_or("host"),
                    response.status()
                );
            }
            response
        };
        read_download(response).await
    }

    async fn get(&self, path: &str, query: &[(&str, String)]) -> anyhow::Result<Vec<u8>> {
        let response = self
            .send(self.endpoint(path, query), "application/json")
            .await?;
        let body = response
            .bytes()
            .await
            .context("failed to read service portal response")?;
        Ok(body.to_vec())
    }

    fn endpoint(&self, path: &str, query: &[(&str, String)]) -> Url {
        let mut endpoint = self.base_url.clone();
        endpoint.set_path(path);
        endpoint.set_query(None);
        endpoint.set_fragment(None);
        if !query.is_empty() {
            endpoint.query_pairs_mut().extend_pairs(query);
        }
        endpoint
    }

    async fn send(&self, url: Url, accept: &'static str) -> anyhow::Result<Response> {
        let response = self
            .client
            .get(url)
            .header(ACCEPT, accept)
            .send()
            .await
            .context("request to service portal failed")?;

        match response.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => bail!("session was rejected"),
            status if status.is_redirection() => bail!("session was redirected (expired?)"),
            status if !status.is_success() => bail!("service portal returned {status}"),
            _ => Ok(response),
        }
    }
}

async fn read_download(mut response: Response) -> anyhow::Result<Download> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_DOWNLOAD_BYTES as u64)
    {
        bail!(
            "image is larger than {} MB",
            MAX_DOWNLOAD_BYTES / 1024 / 1024
        );
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.context("failed to download image")? {
        if bytes.len() + chunk.len() > MAX_DOWNLOAD_BYTES {
            bail!(
                "image is larger than {} MB",
                MAX_DOWNLOAD_BYTES / 1024 / 1024
            );
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Download {
        bytes,
        content_type,
    })
}

#[cfg(test)]
mod tests {
    use mockito::{Matcher, Server};

    use reqwest::Url;

    use super::{CurrentUser, ServiceNowClient};
    use crate::credentials::LoginProfile;
    use crate::incident::IncidentListRequest;

    fn client(server: &Server) -> ServiceNowClient {
        let profile = LoginProfile::new(server.url(), "token".into(), "activity".into());
        ServiceNowClient::new(&profile).unwrap()
    }

    #[tokio::test]
    async fn lists_incidents_with_reference_query_and_credentials() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/now/table/incident")
            .match_header("x-usertoken", "token")
            .match_header("cookie", "glide_user_activity=activity")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sysparm_query".into(), "ORDERBYDESCnumber".into()),
                Matcher::UrlEncoded("sysparm_limit".into(), "5".into()),
                Matcher::UrlEncoded("sysparm_offset".into(), "10".into()),
                Matcher::UrlEncoded(
                    "sysparm_fields".into(),
                    "number,short_description,state,priority,assignment_group".into(),
                ),
                Matcher::UrlEncoded("sysparm_display_value".into(), "true".into()),
            ]))
            .with_body(r#"{"result":[{"number":"INC002","short_description":"Second","state":"New","priority":"2 - High","assignment_group":""}]}"#)
            .create_async()
            .await;

        let incidents = client(&server)
            .list_incidents(IncidentListRequest::new(5, 10).unwrap())
            .await
            .unwrap();

        assert_eq!(incidents[0].number, "INC002");
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn shows_exact_incident_with_detail_fields() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/now/table/incident")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sysparm_query".into(), "number=INC001".into()),
                Matcher::UrlEncoded("sysparm_limit".into(), "2".into()),
                Matcher::UrlEncoded("sysparm_display_value".into(), "true".into()),
                Matcher::Regex("u_description_html".into()),
            ]))
            .with_body(r#"{"result":[{"number":"INC001","short_description":"Broken","state":"New","priority":"1 - Critical","u_description_html":"<p>Hi</p>"}]}"#)
            .create_async()
            .await;

        let incident = client(&server).incident("INC001").await.unwrap();

        assert_eq!(incident.u_description_html, "<p>Hi</p>");
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn loads_activity_from_portal_ticket_page() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/api/now/sp/page")
            .match_header("x-usertoken", "token")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("id".into(), "ticket".into()),
                Matcher::UrlEncoded("table".into(), "incident".into()),
                Matcher::UrlEncoded("sys_id".into(), "abc123".into()),
            ]))
            .with_body(r#"{"result":{"widgets":[{"stream":{"sys_id":"abc123","entries":[{"element":"comments","sys_created_on":"2026-12-10 14:25:32","name":"Caller","value":"Hi"}]}}]}}"#)
            .create_async()
            .await;
        let client = client(&server);

        let activity = client.incident_activity("abc123").await.unwrap().unwrap();

        assert_eq!(activity.len(), 1);
        assert_eq!(activity[0].author, "Caller");
        assert!(client.incident_activity("a^ORx").await.is_err());
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn reports_rejected_redirected_and_failed_requests() {
        for (status, expected) in [
            (401, "rejected"),
            (403, "rejected"),
            (302, "redirected"),
            (503, "503"),
        ] {
            let mut server = Server::new_async().await;
            server
                .mock("GET", "/api/now/table/incident")
                .match_query(Matcher::Any)
                .with_status(status)
                .with_header("location", "https://example.invalid/")
                .create_async()
                .await;

            let error = client(&server).incident("INC001").await.unwrap_err();

            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[tokio::test]
    async fn lists_image_attachments_and_downloads_files() {
        let mut server = Server::new_async().await;
        let list = server
            .mock("GET", "/api/now/attachment")
            .match_query(Matcher::UrlEncoded(
                "sysparm_query".into(),
                "table_name=incident^table_sys_id=abc123^content_typeSTARTSWITHimage/".into(),
            ))
            .with_body(r#"{"result":[{"sys_id":"def456","file_name":"shot.png","content_type":"image/png"}]}"#)
            .create_async()
            .await;
        let file = server
            .mock("GET", "/api/now/attachment/def456/file")
            .match_header("x-usertoken", "token")
            .with_header("content-type", "image/png")
            .with_body("png-bytes")
            .create_async()
            .await;
        let client = client(&server);

        let attachments = client.image_attachments("abc123").await.unwrap();
        let download = client
            .attachment_file(&attachments[0].sys_id)
            .await
            .unwrap();

        assert_eq!(attachments[0].file_name, "shot.png");
        assert_eq!(download.bytes, b"png-bytes");
        assert_eq!(download.content_type.as_deref(), Some("image/png"));
        assert!(client.image_attachments("a^ORx").await.is_err());
        list.assert_async().await;
        file.assert_async().await;
    }

    #[tokio::test]
    async fn sends_credentials_only_to_portal_origin() {
        let mut portal = Server::new_async().await;
        let mut other = Server::new_async().await;
        let portal_mock = portal
            .mock("GET", "/img.png")
            .match_header("x-usertoken", "token")
            .with_body("a")
            .create_async()
            .await;
        let other_mock = other
            .mock("GET", "/img.png")
            .match_header("x-usertoken", Matcher::Missing)
            .match_header("cookie", Matcher::Missing)
            .with_body("b")
            .create_async()
            .await;
        let client = client(&portal);

        let url = |server: &Server| Url::parse(&format!("{}/img.png", server.url())).unwrap();
        assert_eq!(client.download(&url(&portal)).await.unwrap().bytes, b"a");
        assert_eq!(client.download(&url(&other)).await.unwrap().bytes, b"b");
        portal_mock.assert_async().await;
        other_mock.assert_async().await;
    }

    #[tokio::test]
    async fn rejects_oversized_downloads() {
        let mut server = Server::new_async().await;
        server
            .mock("GET", "/big.png")
            .with_body(vec![0u8; super::MAX_DOWNLOAD_BYTES + 1])
            .create_async()
            .await;

        let url = Url::parse(&format!("{}/big.png", server.url())).unwrap();
        let error = client(&server).download(&url).await.err().unwrap();

        assert!(error.to_string().contains("larger than"), "{error}");
    }

    #[test]
    fn name_prefers_display_name_and_falls_back_to_user_name() {
        let user: CurrentUser =
            serde_json::from_str(r#"{"user_name":"jdoe","user_display_name":"Jane Doe"}"#).unwrap();
        assert_eq!(user.name(), "Jane Doe");

        let user: CurrentUser = serde_json::from_str(r#"{"user_name":"jdoe"}"#).unwrap();
        assert_eq!(user.name(), "jdoe");
    }
}
