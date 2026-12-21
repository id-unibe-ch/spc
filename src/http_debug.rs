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
use reqwest::{Method, RequestBuilder, Response, Url};

use crate::config;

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

    fn record(&self, method: &Method, path: &str, outcome: &str) {
        let result = self
            .file
            .lock()
            .map_err(|error| error.to_string())
            .and_then(|mut file| {
                writeln!(file, "{method} {path} {outcome}").map_err(|error| error.to_string())
            });
        if let Err(error) = result
            && !self.warned.swap(true, Ordering::Relaxed)
        {
            eprintln!("warning: could not write HTTP debug log: {error}");
        }
    }

    pub async fn send(
        &self,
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
        self.record(method, &path, "request");
        let result = request.send().await;
        match &result {
            Ok(response) => self.record(method, &path, &response.status().to_string()),
            Err(_) => self.record(method, &path, "transport error"),
        }
        result
    }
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
        logger.record(&Method::PATCH, &sanitized_path(url.path()), "403 Forbidden");
        logger.record(&Method::GET, "[external]", "transport error");
        drop(logger);
        HttpDebug::open(&path)
            .unwrap()
            .record(&Method::GET, "/login.do", "200 OK");
        let log = std::fs::read_to_string(path).unwrap();
        assert_eq!(
            log,
            "PATCH /api/now/v2/table/incident/{sys_id} 403 Forbidden\n\
             GET [external] transport error\n\
             GET /login.do 200 OK\n"
        );
        assert!(!log.contains("secret"));
        assert!(!log.contains("0123456789abcdef"));
        assert_eq!(sanitized_path("/private/customer/name"), "[other]");
    }
}
