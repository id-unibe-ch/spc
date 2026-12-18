//! Development helper: sends a read-only GET request to the live ServiceNow portal
//! with the credentials saved by `spc login` and prints the response.
//!
//! ```sh
//! cargo run --example probe -- /api/now/table/incident -q sysparm_limit=1
//! cargo run --example probe -- /api/now/ui/user/current_user --include
//! cargo run --example probe -- /some/page.do --raw
//! ```

use std::{process::ExitCode, sync::Arc, time::Duration};

use anyhow::{Context, bail};
use clap::Parser;
use reqwest::{
    Client, Url,
    cookie::Jar,
    header::{ACCEPT, HeaderMap, HeaderValue},
    redirect::Policy,
};

#[allow(dead_code)]
#[path = "../src/credentials.rs"]
mod credentials;

use credentials::{KeyringCredentialStore, LoginProfile};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const TOKEN_HEADER: &str = "X-UserToken";
const COOKIE_NAME: &str = "glide_user_activity";

/// Send a GET request to the saved ServiceNow portal (credentials from the keychain).
#[derive(Debug, Parser)]
struct Args {
    /// Path relative to the portal (e.g. `/api/now/table/incident`) or a same-origin URL
    target: String,
    /// Query parameter `key=value` (repeatable, URL-encoded automatically)
    #[arg(short, long = "query", value_name = "KEY=VALUE", value_parser = parse_pair)]
    query: Vec<(String, String)>,
    /// Print the body verbatim instead of pretty-printing JSON
    #[arg(long)]
    raw: bool,
    /// Print response headers to stderr
    #[arg(short, long)]
    include: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Args::parse()).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> anyhow::Result<bool> {
    let profile = KeyringCredentialStore::load()?;
    let base = Url::parse(profile.service_endpoint())
        .context("saved service endpoint is not a valid URL")?;
    let mut url = resolve(&base, &args.target)?;
    if !args.query.is_empty() {
        url.query_pairs_mut().extend_pairs(&args.query);
    }

    let response = client(&profile, &base)?
        .get(url.clone())
        .send()
        .await
        .with_context(|| format!("GET {url} failed"))?;

    let status = response.status();
    eprintln!("GET {url} -> {status}");
    if args.include {
        for (name, value) in response.headers() {
            eprintln!("{name}: {}", value.to_str().unwrap_or("<binary>"));
        }
        eprintln!();
    }

    let body = response
        .text()
        .await
        .context("failed to read response body")?;
    println!("{}", render(&body, args.raw));
    Ok(status.is_success())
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
        .timeout(REQUEST_TIMEOUT)
        .build()
        .context("failed to build HTTP client")
}

/// Joins a relative target to the portal; absolute URLs must share the portal's origin
/// so the credentials never leave it.
fn resolve(base: &Url, target: &str) -> anyhow::Result<Url> {
    let url = match Url::parse(target) {
        Ok(url) => url,
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            let path = if target.starts_with('/') {
                target.to_owned()
            } else {
                format!("/{target}")
            };
            base.join(&path)
                .with_context(|| format!("invalid path {target:?}"))?
        }
        Err(error) => return Err(error).with_context(|| format!("invalid URL {target:?}")),
    };
    if url.origin() != base.origin() {
        bail!(
            "refusing to send credentials to {}; only {} is allowed",
            url.origin().ascii_serialization(),
            base.origin().ascii_serialization()
        );
    }
    Ok(url)
}

fn parse_pair(value: &str) -> Result<(String, String), String> {
    value
        .split_once('=')
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .filter(|(key, _)| !key.is_empty())
        .ok_or_else(|| format!("expected KEY=VALUE, got {value:?}"))
}

fn render(body: &str, raw: bool) -> String {
    if raw {
        return body.to_owned();
    }
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|json| serde_json::to_string_pretty(&json).ok())
        .unwrap_or_else(|| body.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://portal.example").unwrap()
    }

    #[test]
    fn resolves_relative_paths_against_portal() {
        for target in ["/api/now/table/incident?x=1", "api/now/table/incident?x=1"] {
            assert_eq!(
                resolve(&base(), target).unwrap().as_str(),
                "https://portal.example/api/now/table/incident?x=1"
            );
        }
    }

    #[test]
    fn accepts_same_origin_urls_and_rejects_foreign_ones() {
        assert!(resolve(&base(), "https://portal.example/x").is_ok());
        for target in [
            "https://evil.example/x",
            "http://portal.example/x",
            "//evil.example/x",
        ] {
            assert!(resolve(&base(), target).is_err(), "{target}");
        }
    }

    #[test]
    fn parses_query_pairs() {
        assert_eq!(
            parse_pair("sysparm_query=a=b^c").unwrap(),
            ("sysparm_query".into(), "a=b^c".into())
        );
        assert!(parse_pair("novalue").is_err());
        assert!(parse_pair("=x").is_err());
    }

    #[test]
    fn pretty_prints_json_unless_raw() {
        assert_eq!(render("{\"a\":1}", false), "{\n  \"a\": 1\n}");
        assert_eq!(render("{\"a\":1}", true), "{\"a\":1}");
        assert_eq!(render("<html>", false), "<html>");
    }
}
