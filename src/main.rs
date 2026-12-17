mod cli;
mod client;
mod commands;
mod credentials;

use clap::Parser;

use crate::cli::Cli;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    cli.command.run(&cli.global).await
}
