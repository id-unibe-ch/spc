use clap::Args;

use spc_core::credentials::KeyringCredentialStore;

#[derive(Debug, Args)]
pub struct LogoutCommand {}

impl LogoutCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        KeyringCredentialStore::delete()?;
        println!("Logged out.");
        Ok(())
    }
}
