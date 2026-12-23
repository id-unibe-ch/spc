mod actions;
mod activity;
mod amb;
mod assignment;
mod attachments;
mod attention;
mod categorization;
mod change;
mod cli;
mod client;
mod commands;
mod config;
mod creation;
mod credentials;
mod daemon_lock;
mod description;
mod editor;
mod http_debug;
mod images;
mod instance;
mod journal;
mod list_filter;
mod markdown;
mod notifier;
mod query;
mod queue;
mod reminder;
mod resolution;
mod saved_lists;
mod seen;
mod ticket;
mod ui;
mod update;
mod watch;
mod watchers;

use std::io::IsTerminal;

use clap::Parser;

use crate::cli::{Cli, Command};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    instance::set_ignore_version(cli.ignore_version);
    http_debug::init();
    // The TUI and the daemon report newer releases themselves.
    let update = (!matches!(cli.command, Command::Ui(_) | Command::Daemon(_))
        && std::io::stderr().is_terminal())
    .then(update::spawn);
    let result = cli.command.run().await;
    if let Some(handle) = update
        && let Some(update) = update::finish(handle).await
    {
        eprintln!("warning: {update}");
    }
    result
}
