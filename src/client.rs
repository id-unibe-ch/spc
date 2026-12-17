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

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const CURRENT_USER_PATH: &str = "/api/now/ui/user/current_user";
const TOKEN_HEADER: &str = "X-UserToken";
const COOKIE_NAME: &str = "glide_user_activity";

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
        let mut endpoint = self.base_url.clone();
        endpoint.set_path(CURRENT_USER_PATH);
        endpoint.set_query(None);
        endpoint.set_fragment(None);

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

        let envelope: ResultEnvelope<CurrentUser> = response
            .json()
            .await
            .context("unexpected current user response")?;
        Ok(envelope.result)
    }
}

#[cfg(test)]
mod tests {
    use super::CurrentUser;

    #[test]
    fn name_prefers_display_name_and_falls_back_to_user_name() {
        let user: CurrentUser =
            serde_json::from_str(r#"{"user_name":"jdoe","user_display_name":"Jane Doe"}"#).unwrap();
        assert_eq!(user.name(), "Jane Doe");

        let user: CurrentUser = serde_json::from_str(r#"{"user_name":"jdoe"}"#).unwrap();
        assert_eq!(user.name(), "jdoe");
    }
}
