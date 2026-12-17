use clap::{Args, Parser, Subcommand};

use crate::commands::{incident::IncidentCommand, login::LoginCommand, status::StatusCommand};

pub const DEFAULT_URL: &str = "https://serviceportaltest.unibe.ch";

#[derive(Debug, Parser)]
#[command(version, about = "Service portal CLI")]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Args)]
pub struct GlobalArgs {
    /// Base URL of the service portal
    #[arg(long, global = true, default_value = DEFAULT_URL)]
    pub url: String,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Log in via browser and save the session
    Login(LoginCommand),
    /// Check whether the saved session is still valid
    Status(StatusCommand),
    /// Manage incidents
    Incident(IncidentCommand),
}

impl Command {
    pub async fn run(self, global: &GlobalArgs) -> anyhow::Result<()> {
        match self {
            Command::Login(cmd) => cmd.run(global).await,
            Command::Status(cmd) => cmd.run().await,
            Command::Incident(cmd) => cmd.run(global).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{Cli, Command};

    #[test]
    fn parses_status_command() {
        let cli = Cli::try_parse_from(["spc", "status"]).unwrap();
        assert!(matches!(cli.command, Command::Status(_)));
    }

    #[test]
    fn incident_images_accepts_optional_positive_open_index() {
        assert!(Cli::try_parse_from(["spc", "incident", "images", "INC001"]).is_ok());
        assert!(
            Cli::try_parse_from(["spc", "incident", "images", "INC001", "--open", "2"]).is_ok()
        );
        assert!(
            Cli::try_parse_from(["spc", "incident", "images", "INC001", "--open", "0"]).is_err()
        );
        assert!(Cli::try_parse_from(["spc", "incident", "images"]).is_err());
    }

    #[test]
    fn incident_supports_only_list_and_show() {
        assert!(Cli::try_parse_from(["spc", "incident", "list", "--offset", "5"]).is_ok());
        assert!(
            Cli::try_parse_from(["spc", "incident", "show", "INC001", "--format", "json"]).is_ok()
        );
        assert!(Cli::try_parse_from(["spc", "incident", "show", "INC001", "--timeline"]).is_ok());
        for args in [
            &["spc", "incident", "list", "--limit", "0"][..],
            &["spc", "incident", "list", "--state", "new"],
            &["spc", "incident", "create"],
            &["spc", "incident", "update", "INC001"],
        ] {
            assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
        }
    }
}
