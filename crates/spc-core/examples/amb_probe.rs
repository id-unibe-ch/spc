//! Development helper: connects to the portal's Asynchronous Message Bus (AMB, CometD/Bayeux
//! long-polling) with the credentials saved by `spc login`, subscribes to one record watcher
//! channel, and prints every message. It only sends Bayeux meta messages (handshake, connect,
//! subscribe, disconnect) and the AMB session setup; it never publishes or changes records.
//!
//! ```sh
//! cargo run --example amb_probe -- incident 'active=true'
//! cargo run --example amb_probe -- incident 'assigned_to=<sys_id>' --seconds 300
//! ```

use std::{process::ExitCode, sync::Arc, time::Duration};

use anyhow::{Context, bail};
use base64::Engine;
use clap::Parser;
use reqwest::{
    Client, Url,
    cookie::Jar,
    header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue},
    redirect::Policy,
};
use serde_json::{Value, json};

#[allow(dead_code)]
#[path = "../src/credentials.rs"]
mod credentials;

use credentials::{KeyringCredentialStore, LoginProfile};

const TOKEN_HEADER: &str = "X-UserToken";
const COOKIE_NAME: &str = "glide_user_activity";

/// Subscribe to a ServiceNow record watcher channel and print AMB messages.
#[derive(Debug, Parser)]
struct Args {
    /// Table to watch (e.g. `incident`)
    table: String,
    /// Encoded query the watched records must match
    query: String,
    /// Stop after SECONDS
    #[arg(long, default_value_t = 120)]
    seconds: u64,
    /// Skip the `/amb_session_setup.do` request after the handshake
    #[arg(long)]
    no_session_setup: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Args::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> anyhow::Result<()> {
    let profile = KeyringCredentialStore::load()?;
    let base = Url::parse(profile.service_endpoint())
        .context("saved service endpoint is not a valid URL")?;
    let client = client(&profile, &base)?;
    let amb = base.join("/amb")?;
    let channel = channel(&args.table, &args.query);
    eprintln!("channel {channel}");

    let reply = send(
        &client,
        &amb,
        json!([{
            "id": "1",
            "version": "1.0",
            "minimumVersion": "1.0",
            "channel": "/meta/handshake",
            "supportedConnectionTypes": ["long-polling"],
            "advice": {"timeout": 60000, "interval": 0},
        }]),
    )
    .await?;
    let client_id = reply
        .as_array()
        .and_then(|messages| messages.iter().find(|m| m["channel"] == "/meta/handshake"))
        .filter(|m| m["successful"] == true)
        .and_then(|m| m["clientId"].as_str())
        .map(str::to_owned)
        .context("handshake was not successful")?;

    if !args.no_session_setup {
        let response = client
            .post(base.join("/amb_session_setup.do")?)
            .header(CONTENT_TYPE, "application/json;charset=UTF-8")
            .header("X-CometD-SessionID", &client_id)
            .send()
            .await?;
        let status = response.status();
        eprintln!(
            "POST /amb_session_setup.do -> {status}: {}",
            response.text().await?
        );
    }

    send(
        &client,
        &amb,
        json!([{
            "id": "2",
            "channel": "/meta/subscribe",
            "subscription": channel,
            "clientId": client_id,
        }]),
    )
    .await?;

    // REST uses its own cookie jar: the bus's load balancer and Bayeux cookies break it.
    let response = self::client(&profile, &base)?
        .get(base.join("/api/now/ui/user/current_user")?)
        .send()
        .await?;
    eprintln!("GET current_user after subscribe -> {}", response.status());

    let deadline = tokio::time::Instant::now() + Duration::from_secs(args.seconds);
    let mut id = 3;
    while tokio::time::Instant::now() < deadline {
        send(
            &client,
            &amb,
            json!([{
                "id": id.to_string(),
                "channel": "/meta/connect",
                "connectionType": "long-polling",
                "clientId": client_id,
            }]),
        )
        .await?;
        id += 1;
    }

    send(
        &client,
        &amb,
        json!([{"id": id.to_string(), "channel": "/meta/disconnect", "clientId": client_id}]),
    )
    .await?;
    Ok(())
}

async fn send(client: &Client, amb: &Url, messages: Value) -> anyhow::Result<Value> {
    let channel = messages[0]["channel"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let response = client
        .post(amb.clone())
        .json(&messages)
        .send()
        .await
        .with_context(|| format!("{channel} failed"))?;
    let status = response.status();
    for cookie in response.headers().get_all("set-cookie") {
        let name = cookie
            .to_str()
            .unwrap_or_default()
            .split('=')
            .next()
            .unwrap_or_default();
        eprintln!("  set-cookie {name}");
    }
    let body = response.text().await?;
    eprintln!("{channel} -> {status}");
    let value: Value = serde_json::from_str(&body).unwrap_or(Value::String(body));
    println!("{}", serde_json::to_string_pretty(&value)?);
    if !status.is_success() {
        bail!("{channel} returned {status}");
    }
    Ok(value)
}

/// Record watcher channel as built by the portal's `amb.getChannelRW`.
fn channel(table: &str, query: &str) -> String {
    let filter = base64::engine::general_purpose::STANDARD
        .encode(query)
        .replace('=', "-");
    format!("/rw/default/{table}/{filter}")
}

fn client(profile: &LoginProfile, base: &Url) -> anyhow::Result<Client> {
    let mut headers = HeaderMap::new();
    let mut token = HeaderValue::from_str(profile.token())
        .context("saved token is not a valid header value")?;
    token.set_sensitive(true);
    headers.insert(TOKEN_HEADER, token);
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

    let jar = Jar::default();
    jar.add_cookie_str(&format!("{COOKIE_NAME}={}", profile.user_activity()), base);

    Client::builder()
        .default_headers(headers)
        .cookie_provider(Arc::new(jar))
        .redirect(Policy::none())
        .timeout(Duration::from_secs(90))
        .build()
        .context("failed to build HTTP client")
}
