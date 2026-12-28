use clap::Args;

use spc_core::credentials::KeyringCredentialStore;

#[derive(Debug, Args)]
pub struct InfoCommand {}

impl InfoCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        let Ok(profile) = KeyringCredentialStore::load() else {
            println!("Not logged in");
            return Ok(());
        };

        let client = match super::connect(&profile).await {
            Ok(client) => client,
            Err(error) => {
                println!("Not logged in ({error:#})");
                return Ok(());
            }
        };

        match client.current_user().await {
            Ok(user) => println!(
                "Logged in as {} ({})",
                user.name(),
                profile.service_endpoint()
            ),
            Err(error) => println!("Not logged in ({error:#})"),
        }
        if let Some(compatibility) = client.compatibility() {
            println!("Portal {}", super::build_label(compatibility));
        }
        Ok(())
    }
}
