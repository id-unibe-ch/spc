mod activity;
mod assignment;
mod categorization;
mod cli;
mod client;
mod commands;
mod credentials;
mod description;
mod editor;
mod images;
mod journal;
mod resolution;
mod ticket;

use clap::Parser;

use crate::cli::Cli;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    cli.command.run(&cli.global).await
}
