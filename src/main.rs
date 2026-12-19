mod actions;
mod activity;
mod assignment;
mod attention;
mod categorization;
mod change;
mod cli;
mod client;
mod commands;
mod creation;
mod credentials;
mod description;
mod editor;
mod images;
mod journal;
mod list_filter;
mod query;
mod resolution;
mod saved_lists;
mod seen;
mod ticket;
mod ui;

use clap::Parser;

use crate::cli::Cli;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    cli.command.run().await
}
