//! Settings read from `spc/config.toml` in the XDG config directory (shared with the TUI theme).

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::ticket::TicketKind;

const DEFAULT_POLL_INTERVAL: u64 = 60;

pub fn path() -> anyhow::Result<PathBuf> {
    confy::get_configuration_file_path("spc", Some("config"))
        .context("could not resolve the configuration path")
}

/// How `spc daemon` learns about changes.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    /// Message bus, falling back to polling while it is unavailable
    #[default]
    Auto,
    /// Message bus only
    Amb,
    /// Polling only
    Poll,
}

/// Which changes produce a notification.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct NotifySettings {
    pub reply: bool,
    /// Customer comments on resolved tickets (often thanks, possibly "not fixed").
    pub resolved_reply: bool,
    pub new_in_group: bool,
    pub assigned_to_me: bool,
    pub updated: bool,
    /// Tickets listing the user as watcher or work notes watcher (not assigned to them or
    /// their groups); also widens what `spc daemon` loads.
    pub watched: bool,
}

impl Default for NotifySettings {
    fn default() -> Self {
        Self {
            reply: true,
            resolved_reply: true,
            new_in_group: true,
            assigned_to_me: true,
            updated: true,
            watched: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DaemonConfig {
    /// Seconds between polls (fallback) and full resyncs (message bus).
    pub poll_interval: u64,
    pub transport: Transport,
    pub kinds: Vec<TicketKind>,
    pub notify: NotifySettings,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            poll_interval: DEFAULT_POLL_INTERVAL,
            transport: Transport::default(),
            kinds: TicketKind::ALL.to_vec(),
            notify: NotifySettings::default(),
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct File {
    daemon: DaemonSection,
    update: UpdateConfig,
    ui: UiConfig,
    debug: DebugSection,
}

/// `[ui]`: behavior of `spc ui`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct UiConfig {
    /// Start `spc daemon` while the TUI runs, unless one is already running.
    pub start_daemon: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self { start_daemon: true }
    }
}

impl UiConfig {
    pub fn load() -> anyhow::Result<Self> {
        Ok(load_file(&path()?)?.ui)
    }
}

/// `[update]`: the check for newer spc releases.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct UpdateConfig {
    pub check: bool,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self { check: true }
    }
}

impl UpdateConfig {
    pub fn load() -> anyhow::Result<Self> {
        Ok(load_file(&path()?)?.update)
    }
}

fn load_file(path: &Path) -> anyhow::Result<File> {
    if !path
        .try_exists()
        .with_context(|| format!("could not check configuration file {}", path.display()))?
    {
        return Ok(File::default());
    }
    confy::load_path(path)
        .with_context(|| format!("could not load configuration file {}", path.display()))
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct DebugSection {
    http_log_file: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct DaemonSection {
    poll_interval: Option<u64>,
    transport: Option<Transport>,
    kinds: Option<Vec<String>>,
    notify: NotifySettings,
}

pub fn http_log_file() -> anyhow::Result<Option<PathBuf>> {
    http_log_file_from(&path()?)
}

fn http_log_file_from(path: &Path) -> anyhow::Result<Option<PathBuf>> {
    if !path
        .try_exists()
        .with_context(|| format!("could not check configuration file {}", path.display()))?
    {
        return Ok(None);
    }
    let file: File = confy::load_path(path)
        .with_context(|| format!("could not load configuration file {}", path.display()))?;
    Ok(file.debug.http_log_file)
}

impl DaemonConfig {
    pub fn load() -> anyhow::Result<Self> {
        Self::load_from(&path()?)
    }

    fn load_from(path: &Path) -> anyhow::Result<Self> {
        Self::from_section(load_file(path)?.daemon)
    }

    fn from_section(section: DaemonSection) -> anyhow::Result<Self> {
        let defaults = Self::default();
        let poll_interval = section.poll_interval.unwrap_or(defaults.poll_interval);
        if poll_interval == 0 {
            bail!("daemon.poll_interval must be at least 1 second");
        }
        let kinds = match section.kinds {
            None => defaults.kinds,
            Some(names) => names
                .iter()
                .map(|name| {
                    TicketKind::ALL
                        .into_iter()
                        .find(|kind| kind.command() == name)
                        .with_context(|| {
                            format!(
                                "unknown ticket kind {name:?} in daemon.kinds (expected one of {})",
                                TicketKind::ALL.map(TicketKind::command).join(", ")
                            )
                        })
                })
                .collect::<anyhow::Result<_>>()?,
        };
        Ok(Self {
            poll_interval,
            transport: section.transport.unwrap_or(defaults.transport),
            kinds,
            notify: section.notify,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(toml: &str) -> anyhow::Result<DaemonConfig> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, toml).unwrap();
        DaemonConfig::load_from(&path)
    }

    #[test]
    fn missing_file_and_section_use_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            DaemonConfig::load_from(&dir.path().join("none.toml")).unwrap(),
            DaemonConfig::default()
        );
        assert_eq!(
            parse("[theme]\naccent = \"red\"\n").unwrap(),
            DaemonConfig::default()
        );
    }

    #[test]
    fn reads_daemon_section() {
        let config = parse(
            "[daemon]\npoll_interval = 120\ntransport = \"poll\"\nkinds = [\"incident\", \"case\"]\n\
             [daemon.notify]\nupdated = false\nwatched = false\nresolved_reply = false\n",
        )
        .unwrap();
        assert_eq!(config.poll_interval, 120);
        assert_eq!(config.transport, Transport::Poll);
        assert_eq!(
            config.kinds,
            vec![TicketKind::Incident, TicketKind::UniBeCase]
        );
        assert!(!config.notify.updated && !config.notify.watched && !config.notify.resolved_reply);
        assert!(config.notify.reply && config.notify.new_in_group && config.notify.assigned_to_me);
    }

    #[test]
    fn reads_update_section() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert!(load_file(&path).unwrap().update.check);
        std::fs::write(&path, "[daemon]\npoll_interval = 5\n").unwrap();
        assert!(load_file(&path).unwrap().update.check);
        std::fs::write(&path, "[update]\ncheck = false\n").unwrap();
        assert!(!load_file(&path).unwrap().update.check);
    }

    #[test]
    fn reads_ui_section() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert!(load_file(&path).unwrap().ui.start_daemon);
        std::fs::write(&path, "[ui]\nstart_daemon = false\n").unwrap();
        assert!(!load_file(&path).unwrap().ui.start_daemon);
    }

    #[test]
    fn rejects_unknown_kinds_and_zero_interval() {
        assert!(parse("[daemon]\nkinds = [\"request\"]\n").is_err());
        assert!(parse("[daemon]\npoll_interval = 0\n").is_err());
    }

    #[test]
    fn reads_optional_http_log_file_alongside_existing_sections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert!(http_log_file_from(&path).unwrap().is_none());
        std::fs::write(
            &path,
            "[theme]\naccent = \"red\"\n[daemon]\npoll_interval = 60\n\
             [debug]\nhttp_log_file = \"/tmp/spc-http.log\"\n",
        )
        .unwrap();
        assert_eq!(
            http_log_file_from(&path).unwrap(),
            Some(PathBuf::from("/tmp/spc-http.log"))
        );
    }
}
