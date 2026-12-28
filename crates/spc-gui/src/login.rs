//! Portal sign-in in a separate window: waits for `window.g_ck` and the session cookie,
//! like `spc login`. The window has no IPC access (capabilities cover `main` only).
//! Tauri injects its initialization scripts into this window too, so app-wide script
//! options must stay harmless for the portal (`freezePrototype` blanks ServiceNow and SSO
//! pages; the main window freezes `Object.prototype` itself in `ui/js/freeze.js`).

use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use url::Url;

use spc_core::credentials::{SESSION_COOKIE, TOKEN_SCRIPT, page_token};

const LABEL: &str = "login";
const TIMEOUT: Duration = Duration::from_secs(300);
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Returns the token and cookie once the user has signed in.
pub async fn capture(app: &AppHandle, portal: &Url) -> anyhow::Result<(String, String)> {
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.destroy();
    }
    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::External(portal.clone()))
        .title("spc login")
        .inner_size(1000.0, 800.0)
        .incognito(true)
        // Like `spc login`: SSO pages may open pop-ups.
        .on_new_window(|_, _| NewWindowResponse::Allow)
        .build()
        .context("failed to open the login window")?;
    let result = wait(app, portal).await;
    let _ = window.destroy();
    result
}

async fn wait(app: &AppHandle, portal: &Url) -> anyhow::Result<(String, String)> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        tokio::time::sleep(POLL_INTERVAL).await;
        let Some(window) = app.get_webview_window(LABEL) else {
            bail!("login cancelled");
        };
        if Instant::now() >= deadline {
            bail!(
                "timed out after {TIMEOUT:?} waiting for window.g_ck and cookie {SESSION_COOKIE}"
            );
        }
        let Ok(current) = window.url() else {
            continue;
        };
        if current.origin() != portal.origin() {
            continue;
        }
        let (reply, answer) = tokio::sync::oneshot::channel();
        let reply = Mutex::new(Some(reply));
        let evaluated = window.eval_with_callback(TOKEN_SCRIPT, move |result| {
            if let Some(reply) = reply.lock().ok().and_then(|mut reply| reply.take()) {
                let _ = reply.send(result);
            }
        });
        if evaluated.is_err() {
            continue;
        }
        let Ok(Ok(response)) = tokio::time::timeout(POLL_INTERVAL * 4, answer).await else {
            continue;
        };
        let Some(token) = page_token(&response, portal) else {
            continue;
        };
        let Ok(cookies) = window.cookies_for_url(current) else {
            continue;
        };
        if let Some(cookie) = cookies
            .into_iter()
            .find(|cookie| cookie.name() == SESSION_COOKIE && !cookie.value().is_empty())
        {
            return Ok((token, cookie.value().to_owned()));
        }
    }
}
