mod cli;
mod commands;

use std::io::IsTerminal;

use clap::Parser;

use crate::cli::{Cli, Command};
use spc_core::{http_debug, instance, update};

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
