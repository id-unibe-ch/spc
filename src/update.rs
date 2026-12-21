//! Release check: warns when GitHub has a newer spc release than the running binary.
//!
//! The latest release is read from the GitHub API at most once per [`CACHE_TTL`] and cached in
//! the user's state directory (`$XDG_STATE_HOME/spc/update.json`, or the local data directory
//! on macOS). Every failure is silent: the check never affects a command. It is disabled with
//! `[update] check = false` in `spc/config.toml`.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::config::UpdateConfig;

const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/id-unibe-ch/spc/releases/latest";
const CACHE_FILE: &str = "update.json";
/// How long a check result (including a failed check) is reused.
const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const TIMEOUT: Duration = Duration::from_secs(2);

/// A newer release than the running binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub current: Version,
    pub latest: Version,
    pub url: String,
}

impl fmt::Display for Update {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "spc {} is outdated; the latest release is {}: {}",
            self.current, self.latest, self.url
        )
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct Cache {
    /// Unix seconds of the last check, successful or not.
    checked_at: u64,
    /// Empty when no release is known (e.g. the first check failed).
    tag: String,
    url: String,
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
}

/// Returns the newer release, if any; `None` when disabled, up to date, or on any failure.
pub async fn check() -> Option<Update> {
    if !UpdateConfig::load()
        .map(|config| config.check)
        .unwrap_or(true)
    {
        return None;
    }
    check_with(LATEST_RELEASE_URL, &cache_path()?, now()?).await
}

/// Runs [`check`] in the background.
pub fn spawn() -> tokio::task::JoinHandle<Option<Update>> {
    tokio::spawn(check())
}

/// Waits briefly for a background check; never blocks longer than the HTTP timeout.
pub async fn finish(handle: tokio::task::JoinHandle<Option<Update>>) -> Option<Update> {
    tokio::time::timeout(TIMEOUT, handle).await.ok()?.ok()?
}

async fn check_with(url: &str, cache_path: &Path, now: u64) -> Option<Update> {
    let cached = read_cache(cache_path);
    let cache = match cached {
        Some(cache) if is_fresh(&cache, now) => cache,
        stale => {
            let cache = match fetch(url).await {
                Some(release) => Cache {
                    checked_at: now,
                    tag: release.tag_name,
                    url: release.html_url,
                },
                // Keep the last known release but wait a full period before retrying.
                None => Cache {
                    checked_at: now,
                    ..stale.unwrap_or_default()
                },
            };
            write_cache(cache_path, &cache);
            cache
        }
    };
    newer(env!("CARGO_PKG_VERSION"), &cache.tag, &cache.url)
}

fn is_fresh(cache: &Cache, now: u64) -> bool {
    // A timestamp in the future (clock changes) counts as stale.
    now.checked_sub(cache.checked_at)
        .is_some_and(|age| age < CACHE_TTL.as_secs())
}

/// The release if it is a stable version newer than `current`.
fn newer(current: &str, tag: &str, url: &str) -> Option<Update> {
    let current = Version::parse(current).ok()?;
    let latest = Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()?;
    (latest.pre.is_empty() && latest > current).then(|| Update {
        current,
        latest,
        url: url.to_owned(),
    })
}

async fn fetch(url: &str) -> Option<Release> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("spc/", env!("CARGO_PKG_VERSION")))
        .timeout(TIMEOUT)
        .build()
        .ok()?;
    client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()
}

fn cache_path() -> Option<PathBuf> {
    let dir = dirs::state_dir().or_else(dirs::data_local_dir)?;
    Some(dir.join("spc").join(CACHE_FILE))
}

fn read_cache(path: &Path) -> Option<Cache> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn write_cache(path: &Path, cache: &Cache) {
    let Ok(json) = serde_json::to_vec(cache) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, json);
}

fn now() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn release_body(tag: &str) -> String {
        format!(r#"{{"tag_name":"{tag}","html_url":"https://example.com/{tag}"}}"#)
    }

    #[test]
    fn compares_versions() {
        let update = newer("0.3.0", "v0.4.0", "https://example.com").unwrap();
        assert_eq!(update.latest, Version::new(0, 4, 0));
        assert_eq!(
            update.to_string(),
            "spc 0.3.0 is outdated; the latest release is 0.4.0: https://example.com"
        );
        assert!(newer("0.3.0", "0.10.0", "").is_some());
        assert!(newer("0.4.0", "v0.4.0", "").is_none());
        assert!(newer("0.5.0", "v0.4.0", "").is_none());
        assert!(newer("0.3.0", "v0.4.0-rc.1", "").is_none());
        assert!(newer("0.3.0", "latest", "").is_none());
        assert!(newer("0.3.0", "", "").is_none());
    }

    #[tokio::test]
    async fn fetches_and_caches_the_latest_release() {
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", "/latest")
            .match_header("accept", "application/vnd.github+json")
            .with_body(release_body("v999.0.0"))
            .expect(1)
            .create_async()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spc").join(CACHE_FILE);
        let url = format!("{}/latest", server.url());

        let update = check_with(&url, &path, NOW).await.unwrap();
        assert_eq!(update.latest, Version::new(999, 0, 0));
        assert_eq!(update.url, "https://example.com/v999.0.0");
        // Served from the cache within the period.
        let cached = check_with(&url, &path, NOW + CACHE_TTL.as_secs() - 1).await;
        assert_eq!(cached, Some(update));
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn refreshes_a_stale_cache() {
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", "/latest")
            .with_body(release_body("v0.0.1"))
            .expect(1)
            .create_async()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE_FILE);
        write_cache(
            &path,
            &Cache {
                checked_at: NOW - CACHE_TTL.as_secs(),
                tag: "v999.0.0".to_owned(),
                url: String::new(),
            },
        );

        assert!(
            check_with(&format!("{}/latest", server.url()), &path, NOW)
                .await
                .is_none()
        );
        mock.assert_async().await;
        let cache = read_cache(&path).unwrap();
        assert_eq!((cache.checked_at, cache.tag.as_str()), (NOW, "v0.0.1"));
    }

    #[tokio::test]
    async fn failures_are_silent_and_postpone_the_next_check() {
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", "/latest")
            .with_status(403)
            .expect(1)
            .create_async()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE_FILE);
        let url = format!("{}/latest", server.url());
        write_cache(
            &path,
            &Cache {
                checked_at: NOW - CACHE_TTL.as_secs() - 1,
                tag: "v999.0.0".to_owned(),
                url: "https://example.com".to_owned(),
            },
        );

        // The last known release is still reported.
        let update = check_with(&url, &path, NOW).await.unwrap();
        assert_eq!(update.latest, Version::new(999, 0, 0));
        assert_eq!(read_cache(&path).unwrap().checked_at, NOW);
        assert!(check_with(&url, &path, NOW + 1).await.is_some());
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn malformed_response_reports_nothing() {
        let mut server = mockito::Server::new_async().await;
        server
            .mock("GET", "/latest")
            .with_body("not json")
            .create_async()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE_FILE);
        assert!(
            check_with(&format!("{}/latest", server.url()), &path, NOW)
                .await
                .is_none()
        );
    }
}
