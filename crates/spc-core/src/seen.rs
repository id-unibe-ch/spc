//! Local record of when the user last looked at each ticket, used for [`Attention::Updated`].
//!
//! Stored as JSON in the user's state directory (`$XDG_STATE_HOME/spc/seen.json`, or the local
//! data directory on macOS). Timestamps are ServiceNow's raw `sys_updated_on` values (UTC,
//! `YYYY-MM-DD HH:MM:SS`), which order correctly as text.
//!
//! [`Attention::Updated`]: crate::attention::Attention::Updated

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

use crate::ticket::Tracking;

const FILE_NAME: &str = "seen.json";
/// Entries are forgotten after this long; older updates then count as seen.
const RETENTION: Duration = Duration::days(180);

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct Seen {
    /// Updates at or before this time count as seen (set when the file is created).
    baseline: String,
    /// Last seen `sys_updated_on` per ticket sys_id.
    tickets: BTreeMap<String, String>,
    #[serde(skip)]
    path: Option<PathBuf>,
    #[serde(skip)]
    dirty: bool,
}

impl Seen {
    /// Loads the store from the default location; a missing file starts a new baseline.
    pub fn load() -> anyhow::Result<Self> {
        let dir = dirs::state_dir()
            .or_else(dirs::data_local_dir)
            .context("could not determine the state directory")?;
        Self::load_from(dir.join("spc").join(FILE_NAME))
    }

    /// Loads the default store; on failure warns and falls back to [`Seen::disabled`].
    pub fn load_or_warn(warn: &mut impl FnMut(String)) -> Self {
        Self::load().unwrap_or_else(|error| {
            warn(format!("could not load seen tickets: {error:#}"));
            Self::disabled()
        })
    }

    /// Marks the record seen and saves; failures are only warned about.
    pub fn mark_and_save(&mut self, tracking: &Tracking, warn: &mut impl FnMut(String)) {
        self.mark(tracking);
        if let Err(error) = self.save() {
            warn(format!("could not save seen tickets: {error:#}"));
        }
    }

    /// A store that remembers nothing and is never saved (used when loading failed).
    pub fn disabled() -> Self {
        Self {
            baseline: now(),
            ..Self::default()
        }
    }

    pub fn load_from(path: PathBuf) -> anyhow::Result<Self> {
        let mut seen = match read(&path)? {
            Some(seen) => seen,
            None => Self {
                baseline: now(),
                dirty: true,
                ..Self::default()
            },
        };
        seen.path = Some(path);
        Ok(seen)
    }

    /// Whether the record changed after the user last saw it.
    pub fn is_unseen(&self, tracking: &Tracking) -> bool {
        if tracking.updated_on.is_empty() {
            return false;
        }
        let seen = self.tickets.get(&tracking.sys_id).unwrap_or(&self.baseline);
        tracking.updated_on > *seen
    }

    /// Remembers the record's current version as seen.
    pub fn mark(&mut self, tracking: &Tracking) {
        if tracking.sys_id.is_empty() || !self.is_unseen(tracking) {
            return;
        }
        self.tickets
            .insert(tracking.sys_id.clone(), tracking.updated_on.clone());
        self.dirty = true;
    }

    /// Writes changes, merged with entries other `spc` processes saved meanwhile.
    pub fn save(&mut self) -> anyhow::Result<()> {
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        if !self.dirty {
            return Ok(());
        }
        if let Some(stored) = read(&path)? {
            for (sys_id, updated_on) in stored.tickets {
                let entry = self.tickets.entry(sys_id).or_default();
                if updated_on > *entry {
                    *entry = updated_on;
                }
            }
            self.baseline = self.baseline.clone().min(stored.baseline);
        }
        self.prune(&format_utc(OffsetDateTime::now_utc() - RETENTION));
        write(&path, self)?;
        self.dirty = false;
        Ok(())
    }

    /// Moves the baseline up to `cutoff` and drops entries it already covers.
    fn prune(&mut self, cutoff: &str) {
        if self.baseline.as_str() < cutoff {
            self.baseline = cutoff.to_owned();
        }
        let baseline = self.baseline.clone();
        self.tickets.retain(|_, updated_on| *updated_on > baseline);
    }
}

fn read(path: &Path) -> anyhow::Result<Option<Seen>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("{} is not a valid seen file", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("could not read {}", path.display())),
    }
}

fn write(path: &Path, seen: &Seen) -> anyhow::Result<()> {
    let dir = path.parent().context("seen file has no parent directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    let mut file = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("could not write to {}", dir.display()))?;
    serde_json::to_writer(&mut file, seen)?;
    file.flush()?;
    file.persist(path)
        .with_context(|| format!("could not save {}", path.display()))?;
    Ok(())
}

fn now() -> String {
    format_utc(OffsetDateTime::now_utc())
}

fn format_utc(value: OffsetDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        value.year(),
        u8::from(value.month()),
        value.day(),
        value.hour(),
        value.minute(),
        value.second()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracking(sys_id: &str, updated_on: &str) -> Tracking {
        Tracking {
            sys_id: sys_id.into(),
            updated_on: updated_on.into(),
            ..Tracking::default()
        }
    }

    fn store(baseline: &str) -> Seen {
        Seen {
            baseline: baseline.into(),
            ..Seen::default()
        }
    }

    #[test]
    fn updates_after_baseline_or_last_view_are_unseen() {
        let mut seen = store("2026-01-10 00:00:00");
        assert!(!seen.is_unseen(&tracking("a", "2026-01-09 23:59:59")));
        assert!(seen.is_unseen(&tracking("a", "2026-01-10 00:00:01")));
        assert!(!seen.is_unseen(&tracking("a", "")));

        seen.mark(&tracking("a", "2026-02-01 08:00:00"));
        assert!(!seen.is_unseen(&tracking("a", "2026-02-01 08:00:00")));
        assert!(seen.is_unseen(&tracking("a", "2026-02-01 08:00:01")));
        // Marking an older version never moves the entry back.
        seen.mark(&tracking("a", "2026-01-20 00:00:00"));
        assert_eq!(seen.tickets["a"], "2026-02-01 08:00:00");
    }

    #[test]
    fn prune_raises_baseline_without_reflagging_old_entries() {
        let mut seen = store("2026-01-01 00:00:00");
        seen.mark(&tracking("old", "2026-01-05 00:00:00"));
        seen.mark(&tracking("new", "2026-03-05 00:00:00"));
        seen.prune("2026-02-01 00:00:00");
        assert_eq!(seen.baseline, "2026-02-01 00:00:00");
        assert_eq!(seen.tickets.keys().collect::<Vec<_>>(), ["new"]);
        assert!(!seen.is_unseen(&tracking("old", "2026-01-05 00:00:00")));
    }

    #[test]
    fn saves_atomically_and_merges_concurrent_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join(FILE_NAME);
        let mut first = Seen::load_from(path.clone()).unwrap();
        let mut second = Seen::load_from(path.clone()).unwrap();
        let later = format_utc(OffsetDateTime::now_utc() + Duration::days(1));
        first.mark(&tracking("a", &later));
        first.save().unwrap();
        second.mark(&tracking("b", &later));
        second.save().unwrap();

        let reloaded = Seen::load_from(path).unwrap();
        assert!(!reloaded.is_unseen(&tracking("a", &later)));
        assert!(!reloaded.is_unseen(&tracking("b", &later)));
        assert!(!reloaded.dirty);
    }

    #[test]
    fn rejects_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, "not json").unwrap();
        assert!(Seen::load_from(path).is_err());
    }
}
