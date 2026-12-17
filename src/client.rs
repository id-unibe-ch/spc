use std::{sync::Arc, time::Duration};

use anyhow::{Context, bail};
use reqwest::{
    Client, StatusCode, Url,
    cookie::Jar,
    header::{ACCEPT, HeaderMap, HeaderValue},
    redirect::Policy,
};
use serde::Deserialize;

use crate::credentials::LoginProfile;
use crate::incident::{
    Incident, IncidentListRequest, IncidentSummary, parse_list_response, parse_lookup_response,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const CURRENT_USER_PATH: &str = "/api/now/ui/user/current_user";
const TOKEN_HEADER: &str = "X-UserToken";
const COOKIE_NAME: &str = "glide_user_activity";
const INCIDENT_PATH: &str = "/api/now/table/incident";
const INCIDENT_FIELDS: &str = "number,short_description,state,priority,assigned_to,assignment_group,u_description_html,description,u_technical_service,service_offering,business_service";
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

pub struct ServiceNowClient {
    base_url: Url,
    client: Client,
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

        Ok(Self { base_url, client })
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

    async fn get(&self, path: &str, query: &[(&str, String)]) -> anyhow::Result<Vec<u8>> {
        let mut endpoint = self.base_url.clone();
        endpoint.set_path(path);
        endpoint.set_query(None);
        endpoint.set_fragment(None);
        if !query.is_empty() {
            endpoint.query_pairs_mut().extend_pairs(query);
        }

        let response = self
            .client
            .get(endpoint)
            .send()
            .await
            .context("request to service portal failed")?;

        match response.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => bail!("session was rejected"),
            status if status.is_redirection() => bail!("session was redirected (expired?)"),
            status if !status.is_success() => bail!("service portal returned {status}"),
            _ => {}
        }

        let body = response
            .bytes()
            .await
            .context("failed to read service portal response")?;
        Ok(body.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use mockito::{Matcher, Server};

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

    #[test]
    fn name_prefers_display_name_and_falls_back_to_user_name() {
        let user: CurrentUser =
            serde_json::from_str(r#"{"user_name":"jdoe","user_display_name":"Jane Doe"}"#).unwrap();
        assert_eq!(user.name(), "Jane Doe");

        let user: CurrentUser = serde_json::from_str(r#"{"user_name":"jdoe"}"#).unwrap();
        assert_eq!(user.name(), "jdoe");
    }
}
