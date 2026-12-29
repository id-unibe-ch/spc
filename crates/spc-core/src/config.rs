//! Settings read from `spc/config.toml` in the XDG config directory (shared with the TUI theme).

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::columns::{ColumnSet, Columns};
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
    columns: ColumnsSection,
}

/// `[columns]`: the list columns of every front end, in display order.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct ColumnsSection {
    tickets: Option<Vec<String>>,
    outages: Option<Vec<String>>,
}

impl Columns {
    pub fn load() -> anyhow::Result<Self> {
        Self::load_from(&path()?)
    }

    fn load_from(path: &Path) -> anyhow::Result<Self> {
        let section = load_file(path)?.columns;
        let mut columns = Self::default();
        for (set, names) in [
            (ColumnSet::Tickets, section.tickets),
            (ColumnSet::Outages, section.outages),
        ] {
            if let Some(names) = names {
                columns.set(
                    set,
                    set.parse(&names)
                        .with_context(|| format!("invalid columns.{}", set.key()))?,
                );
            }
        }
        Ok(columns)
    }

    /// Writes the columns of `set` to `config.toml`, keeping every other setting and comment.
    pub fn save(&self, set: ColumnSet) -> anyhow::Result<()> {
        self.save_to(&path()?, set)
    }

    fn save_to(&self, path: &Path, set: ColumnSet) -> anyhow::Result<()> {
        let context = || format!("could not save the columns to {}", path.display());
        // Write through a symlinked configuration instead of replacing the link.
        let target = match std::fs::canonicalize(path) {
            Ok(target) => target,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => path.to_owned(),
            Err(error) => return Err(error).with_context(context),
        };
        let permissions = match std::fs::metadata(&target) {
            Ok(metadata) => Some(metadata.permissions()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).with_context(context),
        };
        if permissions.as_ref().is_some_and(|p| p.readonly()) {
            bail!("{}: the file is read-only", context());
        }
        let text = match permissions {
            Some(_) => std::fs::read_to_string(&target).with_context(context)?,
            None => String::new(),
        };
        let mut document: toml_edit::DocumentMut = text.parse().with_context(context)?;
        let names: toml_edit::Array = self.get(set).iter().map(|column| column.id()).collect();
        document
            .entry("columns")
            .or_insert_with(toml_edit::table)
            .as_table_like_mut()
            .with_context(|| format!("{}: `columns` is not a table", context()))?
            .insert(set.key(), toml_edit::value(names));

        let directory = target.parent().with_context(context)?;
        std::fs::create_dir_all(directory).with_context(context)?;
        let mut file = tempfile::NamedTempFile::new_in(directory).with_context(context)?;
        file.write_all(document.to_string().as_bytes())
            .with_context(context)?;
        if let Some(permissions) = permissions {
            file.as_file()
                .set_permissions(permissions)
                .with_context(context)?;
        }
        file.persist(&target).with_context(context)?;
        Ok(())
    }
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
    fn columns_are_saved_without_losing_other_settings() {
        use crate::columns::ListColumn;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(Columns::load_from(&path).unwrap(), Columns::default());
        std::fs::write(&path, "# mine\n[theme]\naccent = \"red\" # keep\n").unwrap();
        let columns = Columns {
            tickets: vec![ListColumn::Number, ListColumn::Requester],
            ..Columns::default()
        };
        columns.save_to(&path, ColumnSet::Tickets).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# mine\n[theme]\naccent = \"red\" # keep\n"));
        assert!(!text.contains("outages"));
        assert_eq!(Columns::load_from(&path).unwrap(), columns);

        let columns = Columns {
            outages: vec![ListColumn::Number, ListColumn::Begin],
            ..columns
        };
        columns.save_to(&path, ColumnSet::Outages).unwrap();
        assert_eq!(Columns::load_from(&path).unwrap(), columns);

        std::fs::write(&path, "[columns]\ntickets = [\"nope\"]\n").unwrap();
        assert!(Columns::load_from(&path).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn column_saves_follow_symlinks_and_refuse_read_only_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("managed.toml");
        let path = dir.path().join("config.toml");
        std::fs::write(&target, "# managed\n").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let columns = Columns::default();
        columns.save_to(&path, ColumnSet::Tickets).unwrap();
        assert!(path.is_symlink());
        assert!(
            std::fs::read_to_string(&target)
                .unwrap()
                .contains("[columns]")
        );

        let original = std::fs::read_to_string(&target).unwrap();
        let mut permissions = std::fs::metadata(&target).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&target, permissions).unwrap();
        assert!(columns.save_to(&path, ColumnSet::Outages).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), original);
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
