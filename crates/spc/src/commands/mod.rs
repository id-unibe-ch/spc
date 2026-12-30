pub mod github;
pub mod info;
pub mod login;
pub mod logout;
pub mod queue;
pub mod row;
pub mod status;
pub mod terminal_image;
pub mod ticket;
pub mod ui;

pub use spc_core::session::build_label;

use spc_core::client::ServiceNowClient;
use spc_core::credentials::LoginProfile;
use spc_core::instance;

/// Builds the client and checks the portal build; warns on stderr when it is not supported.
pub async fn connect(profile: &LoginProfile) -> anyhow::Result<ServiceNowClient> {
    let client = spc_core::session::connect(profile).await?;
    if let Some(message) = client
        .compatibility()
        .and_then(|compatibility| compatibility.message(instance::ignore_version()))
    {
        eprintln!("warning: {message}");
    }
    Ok(client)
}
