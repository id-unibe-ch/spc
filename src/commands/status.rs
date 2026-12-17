use clap::Args;

use crate::client::ServiceNowClient;
use crate::credentials::KeyringCredentialStore;

#[derive(Debug, Args)]
pub struct StatusCommand {}

impl StatusCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        let Ok(profile) = KeyringCredentialStore::load() else {
            println!("Not logged in");
            return Ok(());
        };

        let user = match ServiceNowClient::new(&profile) {
            Ok(client) => client.current_user().await,
            Err(error) => Err(error),
        };

        match user {
            Ok(user) => println!(
                "Logged in as {} ({})",
                user.name(),
                profile.service_endpoint()
            ),
            Err(error) => println!("Not logged in ({error:#})"),
        }
        Ok(())
    }
}
