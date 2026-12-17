use anyhow::{Context, bail};
use keyring::Entry;
use serde::{Deserialize, Serialize};
use std::fmt;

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

#[cfg(test)]
mod tests {
    use super::{LoginProfile, handle_delete_result};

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
}
