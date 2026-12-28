use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Context;
use reqwest::{Method, RequestBuilder, Response, Url, header::SET_COOKIE};

use crate::config;

/// Which of the client's HTTP clients sent a request; each has its own cookie jar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Channel {
    Rest,
    Bus,
    Anonymous,
}

impl Channel {
    fn label(self) -> &'static str {
        match self {
            Self::Rest => "rest",
            Self::Bus => "bus",
            Self::Anonymous => "anonymous",
        }
    }
}

static HTTP_DEBUG: OnceLock<Arc<HttpDebug>> = OnceLock::new();

pub struct HttpDebug {
    file: Mutex<File>,
    warned: AtomicBool,
}

impl HttpDebug {
    pub(crate) fn open(path: &Path) -> anyhow::Result<Self> {
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(path)
            .with_context(|| format!("could not open HTTP debug log {}", path.display()))?;
        Ok(Self {
            file: Mutex::new(file),
            warned: AtomicBool::new(false),
        })
    }

    /// Appends `<local time> [<pid>] <channel> <method> <path> <outcome>`.
    fn record(&self, channel: Channel, method: &Method, path: &str, outcome: &str) {
        let line = format!(
            "{} [{}] {} {method} {path} {outcome}",
            timestamp(),
            std::process::id(),
            channel.label()
        );
        let result = self
            .file
            .lock()
            .map_err(|error| error.to_string())
            .and_then(|mut file| writeln!(file, "{line}").map_err(|error| error.to_string()));
        if let Err(error) = result
            && !self.warned.swap(true, Ordering::Relaxed)
        {
            eprintln!("warning: could not write HTTP debug log: {error}");
        }
    }

    pub async fn send(
        &self,
        channel: Channel,
        request: RequestBuilder,
        method: &Method,
        url: &Url,
        external: bool,
    ) -> reqwest::Result<Response> {
        let path = if external {
            "[external]".to_owned()
        } else {
            sanitized_path(url.path())
        };
        self.record(channel, method, &path, "request");
        let result = request.send().await;
        match &result {
            Ok(response) => self.record(channel, method, &path, &outcome(response)),
            Err(_) => self.record(channel, method, &path, "transport error"),
        }
        result
    }
}

/// Status plus the names (never the values) of cookies the response sets, which show when
/// ServiceNow starts a new session.
fn outcome(response: &Response) -> String {
    let names: Vec<&str> = response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| value.split_once('=').map(|(name, _)| name.trim()))
        .collect();
    if names.is_empty() {
        response.status().to_string()
    } else {
        format!("{} set-cookie={}", response.status(), names.join(","))
    }
}

fn timestamp() -> String {
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.millisecond()
    )
}

/// The log without the time and pid of each line.
#[cfg(test)]
pub(crate) fn without_prefix(log: &str) -> String {
    log.lines()
        .map(|line| {
            let (prefix, rest) = line.split_once("] ").expect("log line prefix");
            assert!(prefix.contains(" ["), "{line}");
            format!("{rest}\n")
        })
        .collect()
}

fn sanitized_path(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/api/now/v2/table/") {
        let (table, record) = rest.split_once('/').unwrap_or((rest, ""));
        let known_table = crate::ticket::TicketKind::from_table(table).is_some()
            || matches!(
                table,
                "task"
                    | "sys_ux_my_list"
                    | "sys_user_group"
                    | "sys_user_grmember"
                    | "sys_user"
                    | "sys_user_has_role"
                    | "cmdb_ci_service_business"
                    | "service_offering"
                    | "u_competence_center"
                    | "cmdb_ci_service"
                    | "cmdb_ci"
            );
        if known_table {
            return if record.is_empty() {
                format!("/api/now/v2/table/{table}")
            } else {
                format!("/api/now/v2/table/{table}/{{sys_id}}")
            };
        }
    }
    if path == "/api/now/v1/attachment" {
        return path.to_owned();
    }
    if path.starts_with("/api/now/v1/attachment/") {
        return "/api/now/v1/attachment/{sys_id}/file".to_owned();
    }
    if let Some(rest) = path.strip_prefix("/api/sn_chg_rest/v1/change") {
        return match rest {
            "" => path.to_owned(),
            _ if rest.ends_with("/nextstates") => {
                "/api/sn_chg_rest/v1/change/{sys_id}/nextstates".to_owned()
            }
            _ => "/api/sn_chg_rest/v1/change/{sys_id}".to_owned(),
        };
    }
    if matches!(
        path,
        "/login.do"
            | "/api/now/ui/user/current_user"
            | "/api/now/sp/page"
            | "/amb"
            | "/amb_session_setup.do"
    ) {
        return path.to_owned();
    }
    "[other]".to_owned()
}

pub fn init() {
    let path = match config::http_log_file() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("warning: HTTP debug logging disabled: {error:#}");
            return;
        }
    };
    if let Some(path) = path {
        match HttpDebug::open(&path) {
            Ok(logger) => {
                let _ = HTTP_DEBUG.set(Arc::new(logger));
            }
            Err(error) => eprintln!("warning: HTTP debug logging disabled: {error:#}"),
        }
    }
}

pub fn configured() -> Option<Arc<HttpDebug>> {
    HTTP_DEBUG.get().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_sanitized_paths_without_query_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("http.log");
        let logger = HttpDebug::open(&path).unwrap();
        let url = Url::parse(
            "https://portal.example/api/now/v2/table/incident/0123456789abcdef0123456789abcdef?token=secret",
        )
        .unwrap();
        logger.record(
            Channel::Rest,
            &Method::PATCH,
            &sanitized_path(url.path()),
            "403 Forbidden",
        );
        logger.record(
            Channel::Anonymous,
            &Method::GET,
            "[external]",
            "transport error",
        );
        drop(logger);
        HttpDebug::open(&path).unwrap().record(
            Channel::Bus,
            &Method::POST,
            "/amb",
            "200 OK set-cookie=JSESSIONID",
        );
        let log = std::fs::read_to_string(path).unwrap();
        assert_eq!(
            without_prefix(&log),
            "rest PATCH /api/now/v2/table/incident/{sys_id} 403 Forbidden\n\
             anonymous GET [external] transport error\n\
             bus POST /amb 200 OK set-cookie=JSESSIONID\n"
        );
        assert!(!log.contains("secret"));
        assert!(!log.contains("0123456789abcdef"));
        assert_eq!(sanitized_path("/private/customer/name"), "[other]");
    }
}
