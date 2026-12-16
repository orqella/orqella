//! Streaming downloads for module sidecars.
//!
//! `download.prepare` mints a ticket (see `crate::downloads`). The shell then
//! loads the returned URL as a download. This route streams the sidecar
//! response, sets `Content-Disposition`, and forwards simple range requests so
//! browsers can resume.
//!
//! Local downloads require a privileged shell session. Peer downloads are
//! proxied by the hub with the peer token and served on the peer by the
//! matching `/api/v1/peer/downloads/...` route.

use super::*;
use futures_util::StreamExt;

// Only representation and seek metadata may cross onto the dashboard origin.
pub(super) fn transfer_headers(
    status: StatusCode,
    headers: &HeaderMap,
) -> axum::http::response::Builder {
    let mut response = Response::builder()
        .status(status)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(
            header::CONTENT_SECURITY_POLICY,
            "sandbox; default-src 'none'",
        );
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_RANGE,
        header::CONTENT_LENGTH,
        header::ACCEPT_RANGES,
        header::ETAG,
        header::LAST_MODIFIED,
    ] {
        if let Some(value) = headers.get(&name) {
            response = response.header(name, value);
        }
    }
    response
}

pub(super) async fn local_download(
    State(state): State<Arc<AppState>>,
    Path((id, _filename)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if api_auth_level(&state, &headers) != AuthLevel::Privileged {
        return download_error(
            StatusCode::FORBIDDEN,
            "a privileged local Orqella session is required",
        );
    }
    serve_ticket(&state, &id, &headers).await
}

pub(super) async fn local_download_bare(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    local_download(State(state), Path((id, String::new())), headers).await
}

pub(super) async fn peer_download(
    State(state): State<Arc<AppState>>,
    Path((id, _filename)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    serve_ticket(&state, &id, &headers).await
}

pub(super) async fn peer_download_bare(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    peer_download(State(state), Path((id, String::new())), headers).await
}

pub(super) async fn node_download(
    State(state): State<Arc<AppState>>,
    Path((node, id, filename)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    if api_auth_level(&state, &headers) != AuthLevel::Privileged {
        return download_error(
            StatusCode::FORBIDDEN,
            "a privileged local Orqella session is required",
        );
    }
    if node == "local" {
        return serve_ticket(&state, &id, &headers).await;
    }
    let peer = match peer_by_id(&state, &node) {
        Ok(peer) => peer,
        Err(error) => return (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    };
    let Some(peer_url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    let Ok(destination) = state.destination_lease(&peer) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let encoded = crate::util::percent_encode(&filename);
    let target = format!(
        "{}/api/v1/peer/downloads/{}{}",
        peer_url.trim_end_matches('/'),
        id,
        if encoded.is_empty() {
            String::new()
        } else {
            format!("/{encoded}")
        }
    );
    let mut request = state
        .client
        .get(target)
        .header("X-Orqella-Peer-Token", &peer.token);
    if let Some(range) = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
    {
        request = request.header(header::RANGE, range);
    }
    let upstream = match request.send().await {
        Ok(response) => response,
        Err(_) => {
            return download_error(
                StatusCode::BAD_GATEWAY,
                "could not reach the download machine",
            );
        }
    };
    let status = upstream.status();
    if !status.is_success() {
        let code = if status == StatusCode::UNAUTHORIZED {
            StatusCode::BAD_GATEWAY
        } else {
            status
        };
        return download_error(
            code,
            if code == StatusCode::NOT_FOUND {
                "this download link has expired"
            } else {
                "the machine could not send the file"
            },
        );
    }
    let disposition = upstream
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.starts_with("attachment;"))
        .unwrap_or("attachment");
    let response = transfer_headers(status, upstream.headers())
        .header(header::CONTENT_DISPOSITION, disposition);
    let stream = upstream
        .bytes_stream()
        .map(|result| result.map_err(std::io::Error::other));
    guard_stream(
        response
            .body(Body::from_stream(stream))
            .unwrap_or_else(|_| {
                (StatusCode::BAD_GATEWAY, "could not build download response").into_response()
            }),
        destination.map(AccessLease::Peer),
    )
}

async fn serve_ticket(state: &Arc<AppState>, id: &str, headers: &HeaderMap) -> Response {
    let Some(ticket) = state.downloads.get(id) else {
        return download_error(StatusCode::NOT_FOUND, "this download link has expired");
    };
    module_response(ticket.lease.clone(), stream_ticket(state, ticket, headers)).await
}

async fn stream_ticket(
    state: &Arc<AppState>,
    ticket: crate::downloads::DownloadTicket,
    headers: &HeaderMap,
) -> Response {
    let Some(module) = state.modules.get(&ticket.module) else {
        return download_error(StatusCode::NOT_FOUND, "this download link has expired");
    };
    if !module.state.enabled || !module.grants("backend") || !module.grants("downloads") {
        return download_error(
            StatusCode::FORBIDDEN,
            "the module is disabled or no longer has download permission",
        );
    }
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let upstream = match state
        .sidecars
        .download_stream(&ticket.module, &ticket.path, range)
        .await
    {
        Ok(response) => response,
        Err(_) => {
            return download_error(StatusCode::BAD_GATEWAY, "could not read the sidecar file");
        }
    };
    let status = upstream.status();
    if !status.is_success() {
        return download_error(status, "the sidecar did not return a file");
    }
    let mut response = transfer_headers(status, upstream.headers()).header(
        header::CONTENT_DISPOSITION,
        content_disposition(&ticket.filename),
    );
    if response
        .headers_ref()
        .and_then(|headers| headers.get(header::CONTENT_TYPE))
        .is_none()
    {
        response = response.header(
            header::CONTENT_TYPE,
            ticket
                .content_type
                .as_deref()
                .unwrap_or("application/octet-stream"),
        );
    }
    let stream = upstream
        .bytes_stream()
        .map(|result| result.map_err(std::io::Error::other));
    response
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| {
            (StatusCode::BAD_GATEWAY, "could not build download response").into_response()
        })
}

/// Stream an arbitrary GET path from a module sidecar through the daemon,
/// preserving status and byte-range headers. Used by the same-origin media
/// capability route (`/m/<id>/media/<token>/…`) so `<video>`, HLS playlists and
/// segments can be read from the page origin without exposing the sidecar
/// token or relaxing CSP.
pub(super) async fn stream_sidecar_path(
    state: &Arc<AppState>,
    module: &str,
    path: &str,
    headers: &HeaderMap,
) -> Response {
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let upstream = match state.sidecars.download_stream(module, path, range).await {
        Ok(response) => response,
        Err(_) => {
            return (StatusCode::BAD_GATEWAY, "could not read the sidecar file").into_response();
        }
    };
    let status = upstream.status();
    if !status.is_success() {
        return (status, "the sidecar did not return the file").into_response();
    }
    let response = transfer_headers(status, upstream.headers());
    let stream = upstream
        .bytes_stream()
        .map(|result| result.map_err(std::io::Error::other));
    response
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| {
            (StatusCode::BAD_GATEWAY, "could not build media response").into_response()
        })
}

/// Error responses are attachments too. The shell starts downloads from a
/// top-level link; a plain error page would navigate the dashboard away.
fn download_error(status: StatusCode, message: &str) -> Response {
    (
        status,
        [
            (
                header::CONTENT_TYPE,
                "text/plain; charset=utf-8".to_string(),
            ),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"orqella-download-error.txt\"".to_string(),
            ),
            (header::CACHE_CONTROL, "private, no-store".to_string()),
        ],
        format!("{message}\n"),
    )
        .into_response()
}

pub(super) fn content_disposition(filename: &str) -> String {
    let ascii = filename
        .chars()
        .map(|character| {
            if character.is_ascii()
                && !character.is_ascii_control()
                && character != '"'
                && character != '\\'
            {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    let encoded = crate::util::percent_encode(filename);
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_disposition_keeps_ascii_and_encodes_unicode() {
        assert_eq!(
            content_disposition("report.pdf"),
            "attachment; filename=\"report.pdf\"; filename*=UTF-8''report.pdf"
        );
        let value = content_disposition("résumé \"2026\".pdf");
        assert!(value.contains("filename=\"r_sum_ _2026_.pdf\""));
        assert!(value.contains("filename*=UTF-8''r%C3%A9sum%C3%A9%20%222026%22.pdf"));
    }
}
