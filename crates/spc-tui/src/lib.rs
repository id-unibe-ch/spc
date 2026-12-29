//! `spc ui`: a three-pane terminal UI (ticket types, ticket list, ticket detail).

mod app;
mod bridge;
mod columns;
mod create;
mod detail;
mod filter;
mod picker;
mod render;
pub mod tables;
mod theme;

use std::io::{IsTerminal, stdout};
use std::sync::Arc;
use std::sync::mpsc::{self as std_mpsc, TryRecvError};
use std::time::Duration;

use anyhow::{Context, bail};
use crossterm::cursor::Show;
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::DefaultTerminal;
use ratatui_image::picker::{Picker as ImagePicker, ProtocolType};
use tokio::sync::mpsc::{self, UnboundedSender};

pub use app::Message;
use app::{App, Compose};

use spc_core::client::ServiceNowClient;
use spc_core::credentials::KeyringCredentialStore;
use spc_core::daemon_supervisor::Supervisor;
use spc_core::editor;
use theme::Theme;

const INPUT_POLL: Duration = Duration::from_millis(50);

pub async fn run() -> anyhow::Result<()> {
    if !std::io::stdin().is_terminal() || !stdout().is_terminal() {
        bail!("`spc ui` needs an interactive terminal");
    }
    let theme = match Theme::load() {
        Ok(theme) => theme,
        Err(error) => {
            eprintln!("Warning: {error:#}; using the built-in TUI theme");
            Theme::default()
        }
    };
    let profile =
        KeyringCredentialStore::load().context("no saved session; run `spc login` first")?;
    let client = Arc::new(spc_core::session::connect(&profile).await?);
    let user = client
        .current_user()
        .await
        .context("the saved session is not valid; run `spc login` again")?;

    let mut terminal = ratatui::init();
    let result = run_app(&mut terminal, client, &user, &theme).await;
    ratatui::restore();
    result
}

/// Detects kitty/sixel/iTerm2 graphics; `None` when images can only be listed.
fn image_picker() -> Option<ImagePicker> {
    let picker = ImagePicker::from_query_stdio().ok()?;
    (picker.protocol_type() != ProtocolType::Halfblocks).then_some(picker)
}

async fn run_app(
    terminal: &mut DefaultTerminal,
    client: Arc<ServiceNowClient>,
    user: &spc_core::client::CurrentUser,
    theme: &Theme,
) -> anyhow::Result<()> {
    // Must run before the input thread starts reading stdin.
    let graphics = image_picker();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let input = spawn_input(tx.clone());
    let build_warning = client
        .compatibility()
        .and_then(|compatibility| compatibility.message(spc_core::instance::ignore_version()));
    let update_tx = tx.clone();
    let daemon_tx = tx.clone();
    let supervisor = Supervisor::start(Box::new(move |warning| {
        let _ = daemon_tx.send(Message::Warning(warning));
    }));
    let mut app = App::new(client, tx, user, graphics);
    app.start();
    if let Some(warning) = build_warning {
        app.warn(warning);
    }
    tokio::spawn(async move {
        if let Some(update) = spc_core::update::check().await {
            let _ = update_tx.send(Message::UpdateAvailable(update.to_string()));
        }
    });

    let result = event_loop(terminal, &mut app, &mut rx, &input, theme).await;
    if let Some(supervisor) = supervisor {
        supervisor.shutdown().await;
    }
    result
}

async fn event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    rx: &mut mpsc::UnboundedReceiver<Message>,
    input: &std_mpsc::Sender<Control>,
    theme: &Theme,
) -> anyhow::Result<()> {
    loop {
        terminal.draw(|frame| render::draw(frame, app, theme))?;
        app.after_draw();
        if app.quit {
            return Ok(());
        }
        let Some(message) = rx.recv().await else {
            return Ok(());
        };
        app.handle(message);
        while let Ok(message) = rx.try_recv() {
            app.handle(message);
        }
        if let Some(compose) = app.take_compose() {
            suspend_for_editor(terminal, input, compose)?;
        }
        if app.take_clear() {
            terminal.clear()?;
        }
    }
}

enum Control {
    Pause(std_mpsc::Sender<()>),
    Resume,
}

/// Reads terminal events on a thread so it can be paused while `$EDITOR` owns the terminal.
fn spawn_input(tx: UnboundedSender<Message>) -> std_mpsc::Sender<Control> {
    let (control, commands) = std_mpsc::channel();
    std::thread::spawn(move || {
        loop {
            match commands.try_recv() {
                Ok(Control::Pause(ack)) => {
                    let _ = ack.send(());
                    loop {
                        match commands.recv() {
                            Ok(Control::Resume) => break,
                            Ok(Control::Pause(ack)) => {
                                let _ = ack.send(());
                            }
                            Err(_) => return,
                        }
                    }
                }
                Ok(Control::Resume) | Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => return,
            }
            match crossterm::event::poll(INPUT_POLL) {
                Ok(true) => match crossterm::event::read() {
                    Ok(event) => {
                        if tx.send(Message::Input(event)).is_err() {
                            return;
                        }
                    }
                    Err(_) => return,
                },
                Ok(false) => {}
                Err(_) => return,
            }
        }
    });
    control
}

/// Hands the terminal to the editor like `git commit`, then restores the UI.
fn suspend_for_editor(
    terminal: &mut DefaultTerminal,
    input: &std_mpsc::Sender<Control>,
    compose: Compose,
) -> anyhow::Result<()> {
    let (ack, paused) = std_mpsc::channel();
    if input.send(Control::Pause(ack)).is_ok() {
        let _ = paused.recv();
    }
    disable_raw_mode()?;
    execute!(stdout(), LeaveAlternateScreen, Show)?;
    let result = editor::edit(&compose.initial, &compose.header);
    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen)?;
    terminal.hide_cursor()?;
    terminal.clear()?;
    let _ = input.send(Control::Resume);
    let _ = compose.reply.send(result);
    Ok(())
}
