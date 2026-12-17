use std::time::{Duration, Instant};

use anyhow::bail;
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
        let caps = DesiredCapabilities::chrome();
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
