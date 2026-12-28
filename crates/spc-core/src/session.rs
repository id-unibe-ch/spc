//! Building a checked client from a saved login.

use crate::client::ServiceNowClient;
use crate::credentials::LoginProfile;
use crate::instance::{self, Compatibility};

/// Builds the client and checks the portal build; the result is in `client.compatibility()`.
pub async fn connect(profile: &LoginProfile) -> anyhow::Result<ServiceNowClient> {
    let mut client = ServiceNowClient::new(profile)?;
    client.check_instance().await;
    Ok(client)
}

/// Short build description for headers, e.g. `build 11-03-2026_1626 (unsupported, read-only)`.
pub fn build_label(compatibility: &Compatibility) -> String {
    let build = compatibility.build().unwrap_or("unknown");
    if compatibility.is_supported() {
        format!("build {build}")
    } else if instance::ignore_version() {
        format!("build {build} (unsupported, writes allowed)")
    } else {
        format!("build {build} (unsupported, read-only)")
    }
}
