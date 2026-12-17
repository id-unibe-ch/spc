use clap::{Args, Parser, Subcommand};

use crate::commands::{incident::IncidentCommand, login::LoginCommand};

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
    /// Log in via browser and print session token and cookie
    Login(LoginCommand),
    /// Manage incidents
    Incident(IncidentCommand),
}

impl Command {
    pub async fn run(self, global: &GlobalArgs) -> anyhow::Result<()> {
        match self {
            Command::Login(cmd) => cmd.run(global).await,
            Command::Incident(cmd) => cmd.run(global).await,
        }
    }
}
