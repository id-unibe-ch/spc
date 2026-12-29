//! `spc-gui`: desktop GUI for the University of Bern ServiceNow portal.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bridge;
mod commands;
mod dto;
mod images;
mod login;
mod state;

use clap::{Parser, Subcommand};
use tauri::{Emitter, Manager, RunEvent, WindowEvent};

use spc_core::daemon::DaemonCommand;
use spc_core::daemon_supervisor::Supervisor;
use state::{AppState, lock};

#[derive(Debug, Parser)]
#[command(name = "spc-gui", version, about)]
struct Cli {
    /// Allow changes even if the portal build has not been verified with spc
    #[arg(long, global = true)]
    ignore_version: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the notification daemon (the GUI starts one automatically)
    Daemon(DaemonCommand),
}

fn main() {
    let cli = Cli::parse();
    spc_core::instance::set_ignore_version(cli.ignore_version);
    match cli.command {
        Some(Command::Daemon(daemon)) => run_daemon(daemon),
        None => run_gui(),
    }
}

fn run_daemon(daemon: DaemonCommand) {
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|runtime| runtime.block_on(daemon.run()));
    if let Err(error) = result {
        eprintln!("Error: {error:#}");
        std::process::exit(1);
    }
}

#[tauri::command]
async fn check_update() -> Option<String> {
    spc_core::update::check()
        .await
        .map(|update| update.to_string())
}

fn run_gui() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .manage(AppState::default())
        .register_asynchronous_uri_scheme_protocol(images::SCHEME, images::handle)
        .invoke_handler(tauri::generate_handler![
            check_update,
            commands::bootstrap,
            commands::login_portal,
            commands::logout,
            commands::sources,
            commands::columns,
            commands::save_columns,
            commands::list_page,
            commands::load_detail,
            commands::load_generic_detail,
            commands::render_detail,
            commands::open_image,
            commands::open_attachment,
            commands::download_attachment,
            commands::open_link,
            commands::preview_markdown,
            commands::answer_prompt,
            commands::cancel_prompts,
            commands::start_action,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let warn_handle = handle.clone();
                let supervisor = Supervisor::start(Box::new(move |warning| {
                    let _ = warn_handle.emit_to("main", "warning", warning);
                }));
                *lock(&handle.state::<AppState>().supervisor) = supervisor;
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" && matches!(event, WindowEvent::Destroyed) {
                window.state::<AppState>().prompts.cancel_all();
            }
        })
        .build(tauri::generate_context!())
        .unwrap_or_else(|error| {
            eprintln!("Error: could not start spc-gui: {error}");
            std::process::exit(1);
        });
    app.run(|app, event| {
        if let RunEvent::Exit = event {
            let supervisor = lock(&app.state::<AppState>().supervisor).take();
            if let Some(supervisor) = supervisor {
                tauri::async_runtime::block_on(supervisor.shutdown());
            }
        }
    });
}
