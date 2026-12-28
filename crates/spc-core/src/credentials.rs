use anyhow::{Context, bail};
use keyring::Entry;
use serde::{Deserialize, Serialize};
use std::fmt;
use url::Url;

const KEYRING_SERVICE: &str = "serviceportal-cli";
const KEYRING_USERNAME: &str = "default";

#[derive(Deserialize, Serialize)]
pub struct LoginProfile {
    service_endpoint: String,
    token: String,
    user_activity: String,
}

impl fmt::Debug for LoginProfile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LoginProfile")
            .field("service_endpoint", &self.service_endpoint)
            .field("token", &"[REDACTED]")
            .field("user_activity", &"[REDACTED]")
            .finish()
    }
}

impl LoginProfile {
    pub fn new(service_endpoint: String, token: String, user_activity: String) -> Self {
        Self {
            service_endpoint,
            token,
            user_activity,
        }
    }

    pub fn service_endpoint(&self) -> &str {
        &self.service_endpoint
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn user_activity(&self) -> &str {
        &self.user_activity
    }
}

pub struct KeyringCredentialStore;

impl KeyringCredentialStore {
    pub fn save(profile: &LoginProfile) -> anyhow::Result<()> {
        let serialized =
            serde_json::to_string(profile).context("failed to serialize login profile")?;
        Self::entry()?
            .set_password(&serialized)
            .context("failed to save login profile to keychain")
    }

    pub fn load() -> anyhow::Result<LoginProfile> {
        let serialized = match Self::entry()?.get_password() {
            Ok(serialized) => serialized,
            Err(keyring::Error::NoEntry) => {
                bail!("no saved login; run `spc login` first")
            }
            Err(error) => {
                return Err(error).context("failed to load login profile from keychain");
            }
        };

        serde_json::from_str(&serialized).context("saved login profile is invalid")
    }

    pub fn delete() -> anyhow::Result<()> {
        handle_delete_result(Self::entry()?.delete_credential())
    }

    fn entry() -> anyhow::Result<Entry> {
        Entry::new(KEYRING_SERVICE, KEYRING_USERNAME)
            .context("failed to access the system keychain")
    }
}

fn handle_delete_result(result: keyring::Result<()>) -> anyhow::Result<()> {
    match result {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error).context("failed to delete login profile from keychain"),
    }
}

/// Session cookie that, together with the `g_ck` token, authenticates portal requests.
pub const SESSION_COOKIE: &str = "glide_user_activity";
/// Script evaluated in the login webview; its JSON result goes to [`page_token`].
pub const TOKEN_SCRIPT: &str =
    "({ url: location.href, token: typeof window.g_ck === 'string' ? window.g_ck : null })";

#[derive(Deserialize)]
struct PageToken {
    url: String,
    token: Option<String>,
}

/// The portal token from the [`TOKEN_SCRIPT`] result, only when it comes from the
/// portal's own origin.
pub fn page_token(response: &str, portal: &Url) -> Option<String> {
    let page: PageToken = serde_json::from_str(response).ok()?;
    let page_url = Url::parse(&page.url).ok()?;
    if page_url.origin() != portal.origin() {
        return None;
    }
    page.token.filter(|token| !token.is_empty())
}

/// Trims pasted input, including quotes from a console result and a `name=` prefix.
pub fn normalize_credential(value: &str, name: Option<&str>) -> Option<String> {
    let mut value = value.trim();
    if let Some(name) = name {
        value = value
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('='))
            .unwrap_or(value)
            .trim_end_matches(';');
    }
    let value = value.trim_matches(|c| c == '"' || c == '\'').trim();
    (!value.is_empty()).then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_complete_login_profile() {
        let profile = LoginProfile::new(
            "https://service.example".into(),
            "token".into(),
            "activity".into(),
        );

        let serialized = serde_json::to_string(&profile).unwrap();
        let restored: LoginProfile = serde_json::from_str(&serialized).unwrap();

        assert_eq!(restored.service_endpoint(), "https://service.example");
        assert!(serialized.contains("\"token\":\"token\""));
        assert!(serialized.contains("\"user_activity\":\"activity\""));
    }

    #[test]
    fn deleting_missing_profile_succeeds() {
        assert!(handle_delete_result(Err(keyring::Error::NoEntry)).is_ok());
        assert!(handle_delete_result(Ok(())).is_ok());
    }

    #[test]
    fn deleting_profile_propagates_keychain_errors() {
        let error = handle_delete_result(Err(keyring::Error::NoDefaultStore)).unwrap_err();
        assert!(format!("{error:#}").contains("failed to delete login profile from keychain"));
        assert!(format!("{error:#}").contains("No default"));
    }

    #[test]
    fn normalizes_pasted_credentials() {
        assert_eq!(normalize_credential("  'abc'\n", None), Some("abc".into()));
        assert_eq!(
            normalize_credential("glide_user_activity=xyz;", Some(SESSION_COOKIE)),
            Some("xyz".into())
        );
        assert_eq!(
            normalize_credential("xyz=", Some(SESSION_COOKIE)),
            Some("xyz=".into())
        );
        for empty in ["", "  ", "\"\"", "glide_user_activity="] {
            assert!(
                normalize_credential(empty, Some(SESSION_COOKIE)).is_none(),
                "{empty}"
            );
        }
    }

    #[test]
    fn reads_token_only_from_portal_origin() {
        let portal = Url::parse("https://portal.example/app").unwrap();
        assert_eq!(
            page_token(
                r#"{"url":"https://portal.example/after-login","token":"secret"}"#,
                &portal
            ),
            Some("secret".into())
        );
        for response in [
            r#"{"url":"https://idp.example/login","token":"secret"}"#,
            r#"{"url":"https://portal.example.evil.test/","token":"secret"}"#,
            r#"{"url":"http://portal.example/","token":"secret"}"#,
            r#"{"url":"https://portal.example/","token":""}"#,
            r#"{"url":"https://portal.example/","token":null}"#,
            "null",
            "invalid",
        ] {
            assert!(page_token(response, &portal).is_none(), "{response}");
        }
    }
}
