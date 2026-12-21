mod actions;
mod activity;
mod amb;
mod assignment;
mod attention;
mod categorization;
mod change;
mod cli;
mod client;
mod commands;
mod config;
mod creation;
mod credentials;
mod description;
mod editor;
mod images;
mod instance;
mod journal;
mod list_filter;
mod notifier;
mod query;
mod resolution;
mod saved_lists;
mod seen;
mod ticket;
mod ui;
mod watch;

use clap::Parser;

use crate::cli::Cli;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    instance::set_ignore_version(cli.ignore_version);
    cli.command.run().await
}
