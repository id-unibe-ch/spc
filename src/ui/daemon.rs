//! Runs `spc daemon` alongside the TUI unless one is already running (issue #37).
//!
//! The child is started as `spc daemon --managed` with a piped stdin: it exits when stdin
//! closes, so it also stops when the TUI dies without cleaning up. Its output goes to
//! `daemon.log` next to the lock file. While another daemon holds the lock (a manual one or
//! one owned by another TUI), the supervisor checks again periodically and takes over when
//! it is gone. A daemon that fails is started again after a growing delay.

use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use anyhow::Context;
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::Message;
use crate::config::UiConfig;
use crate::daemon_lock;

/// How often a running daemon owned by someone else is checked for.
const RETRY: Duration = Duration::from_secs(60);
/// How long the daemon may take to stop after its stdin closed.
const STOP_GRACE: Duration = Duration::from_secs(2);
/// First delay before restarting a failed daemon; doubled per failure up to [`MAX_RESTART`].
const FIRST_RESTART: Duration = Duration::from_secs(30);
const MAX_RESTART: Duration = Duration::from_secs(600);
const LOG_NAME: &str = "daemon.log";

pub(super) struct Supervisor {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Supervisor {
    /// Starts supervising unless disabled by `[ui] start_daemon = false`.
    pub(super) fn start(tx: UnboundedSender<Message>) -> Option<Self> {
        match UiConfig::load() {
            Ok(config) if !config.start_daemon => return None,
            Ok(_) => {}
            Err(error) => {
                let _ = tx.send(Message::Warning(format!(
                    "not starting spc daemon: {error:#}"
                )));
                return None;
            }
        }
        let lock = match daemon_lock::path() {
            Ok(path) => path,
            Err(error) => {
                let _ = tx.send(Message::Warning(format!(
                    "not starting spc daemon: {error:#}"
                )));
                return None;
            }
        };
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(supervise(lock, tx, stopped));
        Some(Self { stop, task })
    }

    /// Stops the daemon if this TUI started it.
    pub(super) async fn shutdown(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn supervise(lock: PathBuf, tx: UnboundedSender<Message>, mut stop: oneshot::Receiver<()>) {
    let mut restart = FIRST_RESTART;
    loop {
        match daemon_lock::is_held(&lock) {
            Ok(true) => {}
            Ok(false) => {
                let log = lock.with_file_name(LOG_NAME);
                let mut child = match spawn(&log) {
                    Ok(child) => child,
                    Err(error) => {
                        let _ = tx.send(Message::Warning(format!(
                            "could not start spc daemon: {error:#}"
                        )));
                        return;
                    }
                };
                // `Child::wait` would close a stdin left in the child, which stops the daemon.
                let stdin = child.stdin.take();
                let started = tokio::time::Instant::now();
                tokio::select! {
                    status = child.wait() => {
                        // A clean exit means another daemon won the race; keep checking.
                        if let Some(warning) = exit_warning(status, &log) {
                            let delay = restart_delay(restart, started.elapsed());
                            restart = (delay * 2).min(MAX_RESTART);
                            let _ = tx.send(Message::Warning(format!(
                                "{warning}; restarting in {}s",
                                delay.as_secs()
                            )));
                            tokio::select! {
                                () = tokio::time::sleep(delay) => {}
                                _ = &mut stop => return,
                            }
                            continue;
                        }
                    }
                    _ = &mut stop => {
                        stop_child(child, stdin).await;
                        return;
                    }
                }
            }
            Err(error) => {
                let _ = tx.send(Message::Warning(format!(
                    "not starting spc daemon: {error:#}"
                )));
                return;
            }
        }
        tokio::select! {
            () = tokio::time::sleep(RETRY) => {}
            _ = &mut stop => return,
        }
    }
}

fn spawn(log: &Path) -> anyhow::Result<Child> {
    let exe = std::env::current_exe().context("could not locate the spc executable")?;
    let output = std::fs::File::create(log)
        .with_context(|| format!("could not create {}", log.display()))?;
    Command::new(exe)
        .args(["daemon", "--managed"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(output)
        .kill_on_drop(true)
        .spawn()
        .context("could not run `spc daemon`")
}

/// Closes stdin so the daemon exits by itself; kills it if it does not in time.
async fn stop_child(mut child: Child, stdin: Option<ChildStdin>) {
    drop(stdin);
    if tokio::time::timeout(STOP_GRACE, child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
    }
}

/// Delay before restarting a daemon that failed after running for `ran`: the planned one,
/// or [`FIRST_RESTART`] again after a run longer than [`MAX_RESTART`].
fn restart_delay(planned: Duration, ran: Duration) -> Duration {
    if ran > MAX_RESTART {
        FIRST_RESTART
    } else {
        planned
    }
}

fn exit_warning(status: std::io::Result<ExitStatus>, log: &Path) -> Option<String> {
    match status {
        Ok(status) if status.success() => None,
        Ok(status) => Some(format!(
            "spc daemon stopped ({status}); see {}",
            log.display()
        )),
        Err(error) => Some(format!("could not watch spc daemon: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn only_failed_exits_warn() {
        use std::os::unix::process::ExitStatusExt;

        let log = Path::new("/tmp/daemon.log");
        assert_eq!(exit_warning(Ok(ExitStatus::from_raw(0)), log), None);
        let warning = exit_warning(Ok(ExitStatus::from_raw(1 << 8)), log).unwrap();
        assert!(warning.contains("/tmp/daemon.log"), "{warning}");
    }

    #[test]
    fn restart_delay_resets_after_a_long_run() {
        let planned = Duration::from_secs(240);
        assert_eq!(restart_delay(planned, Duration::from_secs(5)), planned);
        assert_eq!(
            restart_delay(planned, Duration::from_secs(3600)),
            FIRST_RESTART
        );
    }
}
