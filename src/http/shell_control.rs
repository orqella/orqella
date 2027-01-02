use super::*;
use crate::shells::{
    self,
    store::{self, Registry},
};

pub(super) fn controller(recovery: bool) -> Response {
    let html = include_str!("../assets/control.html")
        .replace("{{mode}}", if recovery { "recovery" } else { "boot" })
        .replace(
            "{{presentation}}",
            if recovery { "recovery" } else { "opening" },
        )
        .replace(
            "{{title}}",
            if recovery {
                "Shells and recovery"
            } else {
                "Opening Orqella"
            },
        )
        .replace(
            "{{status}}",
            if recovery {
                "Checking access…"
            } else {
                "Connecting to your workspace…"
            },
        );
    ([
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; script-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'self'"),
    ], Html(html)).into_response()
}

pub(super) async fn recovery(State(state): State<Arc<AppState>>) -> Response {
    if !state.config().server.dashboard {
        return StatusCode::NOT_FOUND.into_response();
    }
    controller(true)
}

pub(super) fn js(source: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        source,
    )
        .into_response()
}

// Only compress the two fixed, public chooser modules. Neither contains
// session data. Reuse the encoded bytes without caching anything on clients.
fn chooser_js(
    headers: &HeaderMap,
    source: &'static str,
    compressed: &'static std::sync::OnceLock<Option<Vec<u8>>>,
) -> Response {
    use std::io::Write;

    let mut response = js(source);
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    // Browsers offer bare gzip. Keep identity for transports that strip
    // encodings, wildcards and weighted offers (in particular gzip;q=0).
    let gzip = headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|coding| coding.trim().eq_ignore_ascii_case("gzip"));
    if gzip
        && let Some(bytes) = compressed.get_or_init(|| {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(source.as_bytes()).ok()?;
            encoder.finish().ok()
        })
    {
        response
            .headers_mut()
            .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        *response.body_mut() = Body::from(bytes.as_slice());
    }
    response
}

pub(super) async fn script(headers: HeaderMap) -> Response {
    static COMPRESSED: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
    chooser_js(&headers, include_str!("../assets/control.js"), &COMPRESSED)
}

pub(super) fn reconnect(challenge: uuid::Uuid) -> Response {
    ([
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; script-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'self'"),
    ], Html(format!(r#"<!doctype html>
        <html lang="en"><head><meta charset="utf-8">
        <meta name="viewport" content="width=device-width,initial-scale=1">
        <title>Reconnect · Orqella</title>
        <style>:root{{color-scheme:light dark;font:100%/1.5 system-ui,sans-serif}}main{{max-width:36rem;margin:8vh auto;padding:1rem}}button{{font:inherit;padding:.75rem 1rem}}</style>
        <script defer src="/__orqella/reconnect.js" data-challenge="{challenge}"></script></head>
        <body><main><h1>You’ve been signed out</h1>
        <p>A dashboard you opened is no longer approved. Close other tabs that used it before reconnecting to this hub.</p>
        <button type="button">Reconnect</button><p role="status"></p></main></body></html>"#))).into_response()
}

pub(super) async fn reconnect_script() -> Response {
    js(include_str!("../assets/reconnect.js"))
}
pub(super) async fn session(headers: HeaderMap) -> Response {
    static COMPRESSED: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
    chooser_js(
        &headers,
        include_str!("../../shell-kit/kit.js"),
        &COMPRESSED,
    )
}
pub(super) async fn shortcut() -> Response {
    js(include_str!("../assets/shortcut.js"))
}

pub(super) async fn product(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !state.config().server.dashboard {
        return StatusCode::NOT_FOUND.into_response();
    }
    let session = cookie_value(&headers, "orqella_session");
    if key != store::EMBEDDED && !session.is_some_and(|token| state.session_valid(token)) {
        return controller(false);
    }
    // This hint can only narrow eligibility. Recheck the actual generation.
    let shared = headers
        .get("x-orqella-shell-client")
        .is_some_and(|h| h == "connect-shared-origin");
    let mut parts = key.split('~');
    let key = parts.next().unwrap_or_default();
    let parse_id = |id: &str| id.parse::<uuid::Uuid>();
    let (Ok(revision), Ok(known_good), None) = (
        parts.next().map(parse_id).transpose(),
        parts.next().map(parse_id).transpose(),
        parts.next(),
    ) else {
        return controller(true);
    };
    match shells::product_index(&state.paths, key, shared, revision, known_good) {
        Ok(page) => {
            if let Some(revision) = page.revision
                && !session.is_some_and(|token| state.bind_shell(token, key, revision))
            {
                return controller(true);
            }
            shell::document(&state, &headers, page)
        }
        Err(_) => controller(true),
    }
}

fn summary(state: &AppState, registry: &Registry) -> Response {
    let config = state.config();
    let mut value = registry.summary(&state.paths);
    value["background_checks"] = json!(config.shell.auto_check);
    value["hub"] = json!(config.machine_id);
    let preview = shells::development_files(&state.paths, &config, registry);
    value["development"] = json!(matches!(preview, Ok(Some(_))));
    value["development_error"] = json!(preview.err().map(|e| e.to_string()));
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

pub(super) async fn products(State(state): State<Arc<AppState>>) -> Response {
    match Registry::read(&state.paths) {
        Ok(registry) => summary(&state, &registry),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Cannot read shell registry. Open the embedded UI or reset locally.",
        )
            .into_response(),
    }
}

pub(super) async fn publisher(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(channel): Json<shells::Channel>,
) -> Response {
    let Ok(_guard) = state.shell_lock.try_lock() else {
        return (StatusCode::CONFLICT, "shell operation in progress").into_response();
    };
    let approval = match headers
        .get("x-orqella-approve")
        .map(HeaderValue::to_str)
        .transpose()
    {
        Ok(value) => value,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    match shells::publisher(
        &shells::FeedClients::for_hub(&state),
        &state.paths,
        channel,
        approval,
    )
    .await
    {
        Ok(value) => {
            if approval.is_some() {
                state.audit(
                    "shell.install.publisher",
                    json!({ "digest": value["digest"] }),
                );
            }
            Json(value).into_response()
        }
        Err(error) if error.is::<store::HistoryReviewRequired>() => {
            api_error(StatusCode::CONFLICT, "review_required", error.to_string())
        }
        Err(error) => (StatusCode::BAD_REQUEST, format!("{error:#}")).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProductUpdate {
    revision: uuid::Uuid,
    apply_manifest: Option<String>,
    repair_generation: Option<uuid::Uuid>,
}

pub(super) async fn update(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
    Json(body): Json<ProductUpdate>,
) -> Response {
    let Ok(_guard) = state.shell_lock.try_lock() else {
        return (StatusCode::CONFLICT, "shell operation in progress").into_response();
    };
    let Ok(registry) = Registry::read(&state.paths) else {
        return (StatusCode::CONFLICT, "cannot read shell registry").into_response();
    };
    if body.revision != registry.revision {
        return api_error(
            StatusCode::CONFLICT,
            "stale_revision",
            store::StaleRevision.to_string(),
        );
    }
    if key != store::EMBEDDED && registry.active(&key).is_err() {
        return (StatusCode::NOT_FOUND, "no approved installation").into_response();
    }
    let config = state.config();
    let feeds = shells::FeedClients::for_hub(&state);
    let (action, result) = match (body.apply_manifest, body.repair_generation) {
        (Some(_), Some(_)) => {
            return (StatusCode::BAD_REQUEST, "choose either update or repair").into_response();
        }
        (None, Some(generation)) => (
            "shell.repair",
            shells::repair(&feeds, &state.paths, &key, body.revision, generation).await,
        ),
        (Some(digest), None) => (
            "shell.update",
            shells::apply_product(&feeds, &config, &state.paths, &registry, &key, &digest).await,
        ),
        (None, None) => {
            return match shells::check_product(&feeds, &config, &state.paths, &registry, &key).await
            {
                Ok(status) => Json(status).into_response(),
                Err(error) => (StatusCode::CONFLICT, error.to_string()).into_response(),
            };
        }
    };
    match result {
        Ok(manifest) => {
            state.audit(action, json!({ "installation": key, "version": manifest.version, "digest": manifest.tree_sha256 }));
            Json(json!({ "installed": true, "version": manifest.version })).into_response()
        }
        Err(error) => (StatusCode::CONFLICT, format!("{error:#}")).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Mutation {
    revision: uuid::Uuid,
    change: store::Change,
}

/// Permit only a minimal receipt past the caller's own disconnect signal.
#[derive(Clone)]
pub(super) struct SignedOut;

pub(super) async fn change(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Mutation>,
) -> Response {
    // Revocation and rollback must remain available during a slow download.
    // The store's publication lock and revision check invalidate stale work.
    let change = json!(&body.change);
    match store::change(&state.paths, body.revision, body.change) {
        Ok(registry) => {
            state.refresh_shell_sessions();
            state.audit(
                "shell.change",
                json!({ "revision": registry.revision, "change": change }),
            );
            if crate::pairing::current_access().is_some_and(|lease| !lease.valid()) {
                let mut response = (
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({ "ok": true, "signed_out": true,
                        "reconnect_required": shell::reconnect_challenge(&state, &headers).is_some() })),
                )
                    .into_response();
                response.extensions_mut().insert(SignedOut);
                return response;
            }
            summary(&state, &registry)
        }
        Err(error) if error.is::<store::StaleRevision>() => {
            api_error(StatusCode::CONFLICT, "stale_revision", error.to_string())
        }
        Err(error)
            if error.is::<shells::package::ConnectReviewRequired>()
                || error.is::<store::HistoryReviewRequired>() =>
        {
            api_error(StatusCode::CONFLICT, "review_required", error.to_string())
        }
        Err(error) => (StatusCode::CONFLICT, error.to_string()).into_response(),
    }
}

pub(super) async fn package(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    use sha2::{Digest, Sha256};
    let digest = hex::encode(Sha256::digest(&bytes));
    let confirmation = headers
        .get("x-orqella-approve")
        .map(|value| value.as_bytes().to_owned());
    let expected = headers
        .get("x-orqella-revision")
        .and_then(|s| s.to_str().ok())
        .and_then(|s| s.parse::<uuid::Uuid>().ok());
    let repair = headers.get("x-orqella-repair").cloned();
    let reviewed_connect = headers.get("x-orqella-reviewed-connect").cloned();
    if let Some(proof) = &confirmation {
        if proof != digest.as_bytes() {
            return api_error(
                StatusCode::BAD_REQUEST,
                "stale_digest",
                "archive changed after review",
            );
        }
        if expected.is_none() {
            return api_error(
                StatusCode::BAD_REQUEST,
                "review_required",
                "missing registry revision",
            );
        }
    }
    let action = if repair.is_some() {
        "shell.repair.local"
    } else {
        "shell.install.local"
    };
    let paths = state.paths.clone();
    let _guard = state.shell_lock.lock().await;
    let result = tokio::task::spawn_blocking(move || -> Result<Value> {
        let dir = shells::package::unpack(&bytes)?;
        let manifest = shells::package::verify(dir.path())?;
        if !manifest.supported() {
            bail!("incompatible shell");
        }
        let repair = repair
            .map(|id| -> Result<_> { Ok(id.to_str()?.parse::<uuid::Uuid>()?) })
            .transpose()?;
        if let Some(generation) = repair {
            let registry = Registry::read(&paths)?;
            let key = store::Origin::Local.identity(&manifest.product.id);
            if expected != Some(registry.revision)
                || registry.active(&key).is_err()
                || !registry.products[&key]
                    .releases
                    .iter()
                    .any(|r| r.generation == generation && r.approved && r.manifest == manifest)
                || registry.products[&key].pinned
            {
                bail!(
                    "The archive or current selection does not match the release chosen for repair."
                );
            }
        }
        if confirmation.is_some() {
            manifest
                .check_local_report(reviewed_connect.as_ref().map(|v| v.to_str()).transpose()?)?;
            let revision = expected.context("missing registry revision")?;
            let files = shells::package::collect(&dir.path().join("web"), false)?;
            store::install(
                &paths,
                &manifest,
                files,
                store::Publication {
                    repair,
                    ..store::Publication::local(false, Some(revision))
                },
            )?;
            Ok(json!({ "installed": true, "digest": digest }))
        } else {
            Ok(
                json!({ "installed": false, "digest": digest, "manifest": manifest,
                "connect_attested": manifest.connect_attested() }),
            )
        }
    })
    .await;
    match result {
        Ok(Ok(value)) => {
            if value["installed"] == true {
                state.audit(action, value.clone());
            }
            Json(value).into_response()
        }
        Ok(Err(error)) if error.is::<store::StaleRevision>() => {
            api_error(StatusCode::BAD_REQUEST, "stale_revision", error.to_string())
        }
        Ok(Err(error)) if error.is::<shells::package::ConnectReviewRequired>() => api_error(
            StatusCode::BAD_REQUEST,
            "review_required",
            error.to_string(),
        ),
        Ok(Err(error)) => (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
