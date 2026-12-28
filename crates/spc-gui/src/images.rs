//! `spc-img://localhost/<generation>/<index>`: images of a loaded ticket, fetched by the
//! backend (authenticated for the portal, anonymous elsewhere) and validated as images.

use std::sync::Arc;

use tauri::http::{Request, Response, StatusCode, header};
use tauri::{Manager, Runtime, UriSchemeContext, UriSchemeResponder};

use spc_core::images::{fetch, image_content_type};

use crate::state::{AppState, Fetched, lock};

pub const SCHEME: &str = "spc-img";

/// `(generation, index)` from the request path.
pub fn parse_path(path: &str) -> Option<(u64, usize)> {
    let mut parts = path.trim_start_matches('/').split('/');
    let generation = parts.next()?.parse().ok()?;
    let index = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((generation, index))
}

fn respond(responder: UriSchemeResponder, status: StatusCode, content_type: &str, body: Vec<u8>) {
    let response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "private, max-age=3600")
        .header("X-Content-Type-Options", "nosniff")
        .body(body);
    match response {
        Ok(response) => responder.respond(response),
        Err(_) => responder.respond(Response::new(Vec::new())),
    }
}

fn fail(responder: UriSchemeResponder, status: StatusCode, message: String) {
    respond(responder, status, "text/plain", message.into_bytes());
}

pub fn handle<R: Runtime>(
    context: UriSchemeContext<'_, R>,
    request: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    if context.webview_label() != "main" {
        return fail(responder, StatusCode::FORBIDDEN, "forbidden".into());
    }
    let Some((generation, index)) = parse_path(request.uri().path()) else {
        return fail(responder, StatusCode::NOT_FOUND, "no such image".into());
    };
    let app = context.app_handle().clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let fetched = async {
            let loaded = state.detail(generation)?;
            if let Some(fetched) = lock(&loaded.images).get(&index) {
                return Ok(fetched.clone());
            }
            let image = loaded
                .detail
                .images
                .get(index)
                .ok_or_else(|| format!("image {} does not exist", index + 1))?;
            let session = state.session()?;
            let download = fetch(&session.client, image)
                .await
                .map_err(|error| format!("{error:#}"))?;
            let content_type = image_content_type(
                download
                    .content_type
                    .as_deref()
                    .or(image.content_type.as_deref()),
                &download.bytes,
            )
            .map_err(|error| format!("{error:#}"))?;
            let fetched = Arc::new(Fetched {
                content_type,
                bytes: download.bytes,
            });
            lock(&loaded.images).insert(index, fetched.clone());
            Ok::<_, String>(fetched)
        }
        .await;
        match fetched {
            Ok(fetched) => respond(
                responder,
                StatusCode::OK,
                &fetched.content_type,
                fetched.bytes.clone(),
            ),
            Err(message) => fail(responder, StatusCode::BAD_GATEWAY, message),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_generation_and_index_only() {
        assert_eq!(parse_path("/3/0"), Some((3, 0)));
        assert_eq!(parse_path("/3"), None);
        assert_eq!(parse_path("/3/0/x"), None);
        assert_eq!(parse_path("/../0"), None);
    }
}
