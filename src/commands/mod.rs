pub mod daemon;
pub mod info;
pub mod login;
pub mod logout;
pub mod queue;
pub mod status;
pub mod ticket;
pub mod ui;

use crate::client::ServiceNowClient;
use crate::credentials::LoginProfile;
use crate::instance::{self, Compatibility};

/// Builds the client and checks the portal build; warns on stderr when it is not supported.
pub async fn connect(profile: &LoginProfile) -> anyhow::Result<ServiceNowClient> {
    let mut client = ServiceNowClient::new(profile)?;
    if let Some(message) = client
        .check_instance()
        .await
        .message(instance::ignore_version())
    {
        eprintln!("warning: {message}");
    }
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
