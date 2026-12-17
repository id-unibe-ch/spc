use std::{
    env,
    ffi::OsStr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use clap::Args;
use thirtyfour::manager::BrowserKind;
use thirtyfour::prelude::*;

use crate::credentials::{KeyringCredentialStore, LoginProfile};

const JS_VAR: &str = "g_ck";
const COOKIE_NAME: &str = "glide_user_activity";
const TIMEOUT: Duration = Duration::from_secs(300);
const POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Args)]
pub struct LoginCommand {
    /// Base URL of the service portal
    #[arg(value_name = "URL")]
    pub url: String,
}

struct Session {
    token: String,
    cookie: String,
}

impl LoginCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        let mut caps = DesiredCapabilities::chrome();
        if let Some(bundled) = env::var_os("SPC_CHROME_BINARY") {
            let path = env::var_os("PATH").unwrap_or_default();
            let binary = preferred_chrome_binary(Path::new(&bundled), &path);
            caps.set_binary(
                binary
                    .to_str()
                    .context("Chrome binary path is not valid UTF-8")?,
            )?;
        }
        let driver = WebDriver::managed(caps)
            .driver_binary(BrowserKind::Chrome, "chromedriver")
            .await?;

        println!("Starting browser and navigate to url");
        driver.goto(&self.url).await?;

        println!("Wait until cookie and header is available");
        let result = wait_for_session(&driver).await;

        println!("Exiting browser");
        driver.quit().await?;

        let session = result?;
        let profile = LoginProfile::new(self.url, session.token, session.cookie);
        KeyringCredentialStore::save(&profile)?;
        println!("Login saved.");
        Ok(())
    }
}

fn preferred_chrome_binary(bundled: &Path, path: &OsStr) -> PathBuf {
    for dir in env::split_paths(path).filter(|dir| Some(dir.as_path()) != bundled.parent()) {
        for name in ["google-chrome-stable", "google-chrome"] {
            let binary = dir.join(name);
            if executable(&binary) {
                return binary;
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let system_chrome =
            Path::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
        if executable(system_chrome) {
            return system_chrome.to_path_buf();
        }
        if let Some(home) = env::var_os("HOME") {
            let user_chrome = Path::new(&home)
                .join("Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
            if executable(&user_chrome) {
                return user_chrome;
            }
        }
    }

    bundled.to_path_buf()
}

fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

async fn read_js_var(driver: &WebDriver) -> WebDriverResult<Option<String>> {
    let ret = driver
        .execute(
            "const v = window[arguments[0]]; return typeof v === 'string' && v.length > 0 ? v : null;",
            vec![JS_VAR.into()],
        )
        .await?;
    ret.convert()
}

async fn read_cookie(driver: &WebDriver) -> WebDriverResult<Option<String>> {
    let cookies = driver.get_all_cookies().await?;
    Ok(cookies
        .into_iter()
        .find(|c| c.name == COOKIE_NAME && !c.value.is_empty())
        .map(|c| c.value))
}

async fn wait_for_session(driver: &WebDriver) -> anyhow::Result<Session> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        // Errors are transient while the page navigates (e.g. SSO redirects).
        let token = read_js_var(driver).await.ok().flatten();
        let cookie = read_cookie(driver).await.ok().flatten();
        if let (Some(token), Some(cookie)) = (token, cookie) {
            return Ok(Session { token, cookie });
        }
        if Instant::now() >= deadline {
            bail!(
                "timed out after {TIMEOUT:?} waiting for window.{JS_VAR} and cookie {COOKIE_NAME}"
            );
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt};

    use super::*;

    #[test]
    fn local_chrome_overrides_bundled_browser() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let bundled_dir = temp.path().join("bundled");
        fs::create_dir(&bundled_dir)?;
        let bundled = bundled_dir.join("google-chrome-stable");
        let local = temp.path().join("google-chrome");
        fs::write(&local, "")?;
        fs::set_permissions(&local, fs::Permissions::from_mode(0o755))?;

        let path = env::join_paths([bundled_dir, temp.path().to_path_buf()])?;
        assert_eq!(preferred_chrome_binary(&bundled, &path), local);
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn bundled_browser_is_used_without_local_chrome() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let bundled = temp.path().join("google-chrome-stable");
        let path = env::join_paths([temp.path()])?;

        assert_eq!(preferred_chrome_binary(&bundled, &path), bundled);
        Ok(())
    }
}
