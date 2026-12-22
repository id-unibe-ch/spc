use std::{
    env,
    ffi::OsStr,
    io::IsTerminal,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use anyhow::{Context, bail};
use clap::Args;
use serde::Deserialize;
use tao::{
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop},
    platform::run_return::EventLoopExtRunReturn,
    window::WindowBuilder,
};
use thirtyfour::manager::BrowserKind;
use thirtyfour::prelude::*;
use url::Url;
use wry::WebViewBuilder;

#[cfg(target_os = "linux")]
use tao::platform::unix::WindowExtUnix;
#[cfg(target_os = "linux")]
use webkit2gtk::{
    WebViewExt,
    gio::{TlsBackend, prelude::TlsBackendExt},
};
#[cfg(target_os = "linux")]
use wry::{WebViewBuilderExtUnix, WebViewExtUnix};

use crate::client::{CurrentUser, ServiceNowClient};
use crate::credentials::{KeyringCredentialStore, LoginProfile};

const COOKIE_NAME: &str = "glide_user_activity";
const TIMEOUT: Duration = Duration::from_secs(300);
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const TOKEN_SCRIPT: &str =
    "({ url: location.href, token: typeof window.g_ck === 'string' ? window.g_ck : null })";

#[derive(Debug, Args)]
pub struct LoginCommand {
    /// Base URL of the service portal
    #[arg(value_name = "URL")]
    pub url: String,

    /// Use Chrome via ChromeDriver instead of the native login window
    #[arg(long)]
    pub chrome: bool,

    /// Skip the login window; enter the token and cookie copied from your browser
    #[arg(long)]
    pub manual: bool,

    /// Portal token (`g_ck`); implies --manual. Arguments are visible in shell
    /// history, so omit it to be prompted
    #[arg(long, value_name = "G_CK")]
    pub token: Option<String>,

    /// Value of the `glide_user_activity` cookie; implies --manual. Arguments are
    /// visible in shell history, so omit it to be prompted
    #[arg(long, value_name = "VALUE")]
    pub cookie: Option<String>,
}

struct Session {
    token: String,
    cookie: String,
}

#[derive(Deserialize)]
struct PageToken {
    url: String,
    token: Option<String>,
}

impl LoginCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        let url = Url::parse(&self.url).context("invalid service portal URL")?;
        if url.scheme() != "https" || url.host_str().is_none() {
            bail!("service portal URL must use HTTPS");
        }

        if self.manual || self.token.is_some() || self.cookie.is_some() {
            let token = credential(self.token, "Token (g_ck)", None)?;
            let cookie = credential(
                self.cookie,
                &format!("Cookie ({COOKIE_NAME})"),
                Some(COOKIE_NAME),
            )?;
            let profile = LoginProfile::new(self.url, token, cookie);
            let user = validate_profile(&profile).await?;
            KeyringCredentialStore::save(&profile)?;
            println!("Login saved for {}.", user.name());
            super::connect(&profile).await?;
            return Ok(());
        }

        let session = if self.chrome {
            login_in_chrome(&url).await?
        } else {
            println!("Starting browser and navigating to URL");
            login_in_webview(&url)?
        };
        let profile = LoginProfile::new(self.url, session.token, session.cookie);
        KeyringCredentialStore::save(&profile)?;
        println!("Login saved.");
        super::connect(&profile).await?;
        Ok(())
    }
}

/// Chrome found on `path` (other than the bundled one), then at an `installed` location,
/// otherwise the bundled binary.
fn preferred_chrome_binary(bundled: &Path, path: &OsStr, installed: &[PathBuf]) -> PathBuf {
    for dir in env::split_paths(path).filter(|dir| Some(dir.as_path()) != bundled.parent()) {
        for name in chrome_binary_names() {
            let binary = dir.join(name);
            if executable(&binary) {
                return binary;
            }
        }
    }
    installed
        .iter()
        .find(|binary| executable(binary))
        .cloned()
        .unwrap_or_else(|| bundled.to_path_buf())
}

fn chrome_binary_names() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        &["chrome.exe", "google-chrome.exe"]
    }
    #[cfg(not(target_os = "windows"))]
    {
        &["google-chrome-stable", "google-chrome"]
    }
}

/// Standard install locations of Chrome outside `PATH`.
fn installed_chrome_paths() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(env::var_os)
            .map(|directory| {
                PathBuf::from(directory)
                    .join("Google")
                    .join("Chrome")
                    .join("Application")
                    .join("chrome.exe")
            })
            .collect()
    }
    #[cfg(target_os = "macos")]
    {
        let app = "Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
        let mut paths = vec![Path::new("/").join(app)];
        if let Some(home) = env::var_os("HOME") {
            paths.push(Path::new(&home).join(app));
        }
        paths
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Vec::new()
    }
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
fn executable(path: &Path) -> bool {
    path.is_file()
}

async fn login_in_chrome(portal: &Url) -> anyhow::Result<Session> {
    let mut caps = DesiredCapabilities::chrome();
    if let Some(bundled) = env::var_os("SPC_CHROME_BINARY") {
        let path = env::var_os("PATH").unwrap_or_default();
        let binary = preferred_chrome_binary(Path::new(&bundled), &path, &installed_chrome_paths());
        caps.set_binary(
            binary
                .to_str()
                .context("Chrome binary path is not valid UTF-8")?,
        )?;
    }
    let driver = WebDriver::managed(caps)
        .driver_binary(BrowserKind::Chrome, "chromedriver")
        .await
        .context("failed to start ChromeDriver; ensure chromedriver is available on PATH")?;

    println!("Starting Chrome and navigating to URL");
    driver
        .goto(portal.as_str())
        .await
        .context("failed to navigate to the service portal in Chrome")?;

    println!("Waiting for portal login");
    let result = wait_for_session(&driver).await;

    println!("Exiting Chrome");
    driver.quit().await.context("failed to close Chrome")?;
    result
}

async fn read_js_var(driver: &WebDriver) -> WebDriverResult<Option<String>> {
    let ret = driver
        .execute(
            "const v = window[arguments[0]]; return typeof v === 'string' && v.length > 0 ? v : null;",
            vec!["g_ck".into()],
        )
        .await?;
    ret.convert()
}

async fn read_cookie(driver: &WebDriver) -> WebDriverResult<Option<String>> {
    let cookies = driver.get_all_cookies().await?;
    Ok(cookies
        .into_iter()
        .find(|cookie| cookie.name == COOKIE_NAME && !cookie.value.is_empty())
        .map(|cookie| cookie.value))
}

async fn wait_for_session(driver: &WebDriver) -> anyhow::Result<Session> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let token = read_js_var(driver).await.ok().flatten();
        let cookie = read_cookie(driver).await.ok().flatten();
        if let (Some(token), Some(cookie)) = (token, cookie) {
            return Ok(Session { token, cookie });
        }
        if Instant::now() >= deadline {
            bail!("timed out after {TIMEOUT:?} waiting for window.g_ck and cookie {COOKIE_NAME}");
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// Uses the given value or asks for it with a hidden prompt.
fn credential(value: Option<String>, prompt: &str, name: Option<&str>) -> anyhow::Result<String> {
    let value = match value {
        Some(value) => value,
        None => {
            if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
                bail!("{prompt} is required; pass it as an option or run in a terminal");
            }
            dialoguer::Password::new()
                .with_prompt(prompt)
                .allow_empty_password(true)
                .interact()
                .context("failed to read input")?
        }
    };
    normalize_credential(&value, name).with_context(|| format!("{prompt} must not be empty"))
}

/// Trims pasted input, including quotes from a console result and a `name=` prefix.
fn normalize_credential(value: &str, name: Option<&str>) -> Option<String> {
    let mut value = value.trim();
    if let Some(name) = name {
        value = value
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('='))
            .unwrap_or(value)
            .trim_end_matches(';');
    }
    let value = value.trim_matches(|c| c == '"' || c == '\'').trim();
    (!value.is_empty()).then(|| value.to_owned())
}

async fn validate_profile(profile: &LoginProfile) -> anyhow::Result<CurrentUser> {
    ServiceNowClient::new(profile)?
        .current_user()
        .await
        .context("the portal did not accept the token and cookie; nothing was saved")
}

fn page_token(response: &str, portal: &Url) -> Option<String> {
    let page: PageToken = serde_json::from_str(response).ok()?;
    let page_url = Url::parse(&page.url).ok()?;
    if page_url.origin() != portal.origin() {
        return None;
    }
    page.token.filter(|token| !token.is_empty())
}

#[cfg(target_os = "linux")]
fn report_load_failures(view: &webkit2gtk::WebView) {
    view.connect_load_failed(|_, _, uri, error| {
        eprintln!("warning: failed to load {uri}: {error}");
        false
    });
    view.connect_load_failed_with_tls_errors(|_, uri, _, flags| {
        eprintln!("warning: TLS error loading {uri}: {flags:?}");
        false
    });
}

fn login_in_webview(portal: &Url) -> anyhow::Result<Session> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        bail!("login requires a graphical desktop (DISPLAY or WAYLAND_DISPLAY)");
    }

    let mut event_loop = EventLoop::new();
    // Without a GIO TLS module (glib-networking) WebKitGTK cannot load any
    // HTTPS page and only shows a blank window.
    #[cfg(target_os = "linux")]
    if !TlsBackend::default().supports_tls() {
        bail!(
            "WebKitGTK has no TLS support; install glib-networking \
             (or add its gio modules to GIO_EXTRA_MODULES)"
        );
    }
    let window = WindowBuilder::new()
        .with_title("spc login")
        .build(&event_loop)
        .context("failed to open login window")?;
    let (sender, receiver) = mpsc::channel::<String>();
    let builder = WebViewBuilder::new()
        .with_url(portal.as_str())
        .with_incognito(true)
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Allow);
    #[cfg(target_os = "linux")]
    let webview = {
        // tao already places a GtkBox in the window, which can hold only one
        // child; the webview must go into that box or it is never shown.
        let vbox = window
            .default_vbox()
            .context("login window has no GTK container")?;
        builder
            .build_gtk(vbox)
            .context("failed to start WebKitGTK login view")?
    };
    #[cfg(target_os = "linux")]
    report_load_failures(&webview.webview());
    #[cfg(not(target_os = "linux"))]
    let webview = builder
        .build(&window)
        .context("failed to start login webview")?;

    println!("Waiting for portal login (close the window to cancel)");
    let deadline = Instant::now() + TIMEOUT;
    let mut next_poll = Instant::now();
    let mut session = None;
    let mut cancelled = false;
    event_loop.run_return(|event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(next_poll.min(deadline));
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                window_id,
                ..
            } if window_id == window.id() => {
                cancelled = true;
                *control_flow = ControlFlow::Exit;
            }
            Event::MainEventsCleared if Instant::now() >= next_poll => {
                next_poll = Instant::now() + POLL_INTERVAL;
                if let Ok(current) = webview.url()
                    && let Ok(current) = Url::parse(&current)
                    && current.origin() == portal.origin()
                {
                    while let Ok(response) = receiver.try_recv() {
                        if let Some(token) = page_token(&response, portal)
                            && let Ok(cookies) = webview.cookies_for_url(current.as_str())
                            && let Some(cookie) = cookies.into_iter().find(|cookie| {
                                cookie.name() == COOKIE_NAME && !cookie.value().is_empty()
                            })
                        {
                            session = Some(Session {
                                token,
                                cookie: cookie.value().to_owned(),
                            });
                            *control_flow = ControlFlow::Exit;
                            return;
                        }
                    }

                    let sender = sender.clone();
                    let _ = webview.evaluate_script_with_callback(TOKEN_SCRIPT, move |result| {
                        let _ = sender.send(result);
                    });
                } else {
                    while receiver.try_recv().is_ok() {}
                }

                if Instant::now() >= deadline {
                    *control_flow = ControlFlow::Exit;
                } else {
                    *control_flow = ControlFlow::WaitUntil(next_poll.min(deadline));
                }
            }
            _ => {}
        }
    });

    drop(webview);
    drop(window);
    if cancelled {
        bail!("login cancelled");
    }
    session.context(format!(
        "timed out after {TIMEOUT:?} waiting for window.g_ck and cookie {COOKIE_NAME}"
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn local_chrome_overrides_fallback_binary() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let fallback_dir = temp.path().join("fallback");
        fs::create_dir(&fallback_dir)?;
        let fallback = fallback_dir.join(chrome_binary_names()[0]);
        let local = temp.path().join(chrome_binary_names()[1]);
        fs::write(&local, "")?;
        #[cfg(unix)]
        fs::set_permissions(&local, fs::Permissions::from_mode(0o755))?;

        let path = env::join_paths([fallback_dir, temp.path().to_path_buf()])?;
        assert_eq!(preferred_chrome_binary(&fallback, &path, &[]), local);
        Ok(())
    }

    #[test]
    fn installed_chrome_is_preferred_over_fallback() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let fallback = temp.path().join(chrome_binary_names()[0]);
        let path = env::join_paths([temp.path()])?;
        let missing = temp.path().join("missing").join("chrome");
        let installed = temp.path().join("installed");
        fs::write(&installed, "")?;
        #[cfg(unix)]
        fs::set_permissions(&installed, fs::Permissions::from_mode(0o755))?;

        assert_eq!(
            preferred_chrome_binary(&fallback, &path, std::slice::from_ref(&missing)),
            fallback
        );
        assert_eq!(
            preferred_chrome_binary(&fallback, &path, &[missing, installed.clone()]),
            installed
        );
        Ok(())
    }

    #[test]
    fn reads_token_only_from_portal_origin() {
        let portal = Url::parse("https://portal.example/app").unwrap();
        assert_eq!(
            page_token(
                r#"{"url":"https://portal.example/after-login","token":"secret"}"#,
                &portal
            ),
            Some("secret".into())
        );
        for response in [
            r#"{"url":"https://idp.example/login","token":"secret"}"#,
            r#"{"url":"https://portal.example.evil.test/","token":"secret"}"#,
            r#"{"url":"http://portal.example/","token":"secret"}"#,
            r#"{"url":"https://portal.example/","token":""}"#,
            r#"{"url":"https://portal.example/","token":null}"#,
            "null",
            "invalid",
        ] {
            assert!(page_token(response, &portal).is_none(), "{response}");
        }
    }

    #[test]
    fn normalizes_pasted_credentials() {
        assert_eq!(normalize_credential("  'abc'\n", None), Some("abc".into()));
        assert_eq!(
            normalize_credential("glide_user_activity=xyz;", Some(COOKIE_NAME)),
            Some("xyz".into())
        );
        assert_eq!(
            normalize_credential("xyz=", Some(COOKIE_NAME)),
            Some("xyz=".into())
        );
        for empty in ["", "  ", "\"\"", "glide_user_activity="] {
            assert!(
                normalize_credential(empty, Some(COOKIE_NAME)).is_none(),
                "{empty}"
            );
        }
    }

    #[tokio::test]
    async fn validates_manual_profile_with_both_credentials() {
        let mut server = mockito::Server::new_async().await;
        let accepted = server
            .mock("GET", "/api/now/ui/user/current_user")
            .match_header("x-usertoken", "token")
            .match_header("cookie", "glide_user_activity=activity")
            .with_body(r#"{"result":{"user_name":"jdoe"}}"#)
            .create_async()
            .await;
        let profile = LoginProfile::new(server.url(), "token".into(), "activity".into());
        assert_eq!(
            validate_profile(&profile).await.unwrap().user_name,
            Some("jdoe".into())
        );
        accepted.assert_async().await;

        server
            .mock("GET", "/api/now/ui/user/current_user")
            .with_status(401)
            .create_async()
            .await;
        let profile = LoginProfile::new(server.url(), "wrong".into(), "activity".into());
        let error = validate_profile(&profile).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("nothing was saved"),
            "{error:#}"
        );
    }
}
