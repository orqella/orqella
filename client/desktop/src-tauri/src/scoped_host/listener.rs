//! Dedicated native loopback listener for the trusted scoped host and its
//! per-window work origins.
//!
//! Only the exact pinned trusted asset closure, work bootstrap closure, and
//! capability routes for a live window are served. Capability requests are
//! translated to the accepted combined owner HTTP/socket transport; browser
//! cookies and authorization headers are ignored and the sealed page material
//! is attached server-side only.

use super::assets::{
    PinnedAsset, TRUSTED_CSP, TRUSTED_SCRIPT_CSP, trusted_route, work_csp, work_route,
};
use super::bridge::{ScopedHostBackend, WindowDescriptor, WindowPhase, WindowRecord, WindowTable};
use super::dispatch::{CandidateProofEndpoint, DispatchRequest};
use super::lease::{LeaseUse, WindowState};
use super::profile_port::{ProfilePortError, ScopedHostPortGuard};
use super::socket::{
    MAX_SOCKET_FRAME_BYTES, MAX_SOCKET_MESSAGE_BYTES, ScopedSocket, ScopedSocketError,
    ScopedSocketRequest, SocketMessage,
};
use super::transport::{
    HostEndpoint, ModuleEndpoint, ScopedHttpError, ScopedHttpRequest, ScopedResponseHead,
    SharedAsset, valid_relative_module_path,
};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{
    CloseFrame as AxumCloseFrame, Message as AxumMessage, WebSocket, WebSocketUpgrade,
};
use axum::extract::{OriginalUri, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use futures_util::{SinkExt, StreamExt};
use std::fmt;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

const MAX_HOST_BODY_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ListenerError {
    ProfilePort(ProfilePortError),
    Bind(String),
}

impl fmt::Display for ListenerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProfilePort(error) => write!(f, "{error}"),
            Self::Bind(error) => write!(f, "scoped host listener bind failed: {error}"),
        }
    }
}

impl std::error::Error for ListenerError {}

impl From<ProfilePortError> for ListenerError {
    fn from(value: ProfilePortError) -> Self {
        Self::ProfilePort(value)
    }
}

pub(crate) struct ListenerState {
    pub(crate) port: u16,
    pub(crate) trusted_host: String,
    pub(crate) trusted_origin: String,
    pub(crate) backend: Arc<dyn ScopedHostBackend>,
    pub(crate) windows: Arc<WindowTable>,
}

impl ListenerState {
    pub(crate) fn new(
        port: u16,
        backend: Arc<dyn ScopedHostBackend>,
        windows: Arc<WindowTable>,
    ) -> Arc<Self> {
        Arc::new(Self {
            port,
            trusted_host: format!("{}:{port}", super::profile_port::TRUSTED_HOST),
            trusted_origin: format!("{}:{port}", super::profile_port::TRUSTED_ORIGIN_PREFIX),
            backend,
            windows,
        })
    }

    pub(crate) fn register_window(&self, descriptor: WindowDescriptor) -> Arc<WindowRecord> {
        let record = WindowRecord::new(descriptor);
        self.windows.register(record.clone());
        record
    }

    /// Close only this native window's transport/owner slot. Core recovery rows
    /// and approval state are preserved; Close never calls conceal/purge.
    pub(crate) fn close_window_record(&self, record: &Arc<WindowRecord>) {
        record.coerce_closed_by_owner();
        let _ = self.backend.close_window(record.descriptor.window_intent);
        self.windows.unregister(record);
    }
}

pub(crate) struct ScopedHostListener {
    state: Arc<ListenerState>,
    guard: Option<ScopedHostPortGuard>,
    tasks: std::sync::Mutex<Vec<JoinHandle<()>>>,
}

impl ScopedHostListener {
    pub(crate) async fn start(
        mut guard: ScopedHostPortGuard,
        backend: Arc<dyn ScopedHostBackend>,
        windows: Arc<WindowTable>,
    ) -> Result<Self, ListenerError> {
        let port = guard.port();
        let listeners = guard.take_listeners()?;
        let ipv4 = TcpListener::from_std(listeners.ipv4)
            .map_err(|error| ListenerError::Bind(error.to_string()))?;
        let ipv6 = TcpListener::from_std(listeners.ipv6)
            .map_err(|error| ListenerError::Bind(error.to_string()))?;
        let state = ListenerState::new(port, backend, windows);
        let router = Router::new()
            .fallback(any(handle_request))
            .with_state(state.clone());
        let mut tasks = Vec::with_capacity(2);
        for listener in [ipv4, ipv6] {
            let router = router.clone();
            tasks.push(tokio::spawn(async move {
                let _ = axum::serve(listener, router).await;
            }));
        }
        Ok(Self {
            state,
            guard: Some(guard),
            tasks: std::sync::Mutex::new(tasks),
        })
    }

    pub(crate) fn port(&self) -> u16 {
        self.state.port
    }

    pub(crate) fn trusted_origin(&self) -> &str {
        &self.state.trusted_origin
    }

    pub(crate) fn state(&self) -> Arc<ListenerState> {
        self.state.clone()
    }

    pub(crate) fn webkit_dir(&self) -> Option<&std::path::Path> {
        self.guard.as_ref().map(|guard| guard.webkit_dir())
    }

    pub(crate) async fn shutdown(mut self) {
        let tasks = std::mem::take(&mut *self.tasks.lock().expect("listener tasks"));
        for task in &tasks {
            task.abort();
        }
        for task in tasks {
            let _ = task.await;
        }
        self.guard.take();
    }
}

impl Drop for ScopedHostListener {
    fn drop(&mut self) {
        if let Ok(mut tasks) = self.tasks.lock() {
            for task in tasks.drain(..) {
                task.abort();
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostRoute {
    Session,
    Info,
    Modules,
    Nodes,
    ModuleAccess(Uuid),
    Capabilities,
    Recovery,
    ModuleRecovery,
    ModuleDetail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CapabilityKind {
    Host,
    Module,
}

struct TrustedCapability {
    token: String,
    kind: CapabilityKind,
    path_and_query: String,
}

fn hex_lower(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn parse_trusted_capability(uri: &Uri) -> Option<TrustedCapability> {
    let path = uri.path();
    let rest = path.strip_prefix("/__orqella/scoped/")?;
    let (token, after) = rest.split_once('/')?;
    if !hex_lower(token, 64) {
        return None;
    }
    let (kind, cap_path) = if let Some(path) = after.strip_prefix("host") {
        if !path.starts_with('/') {
            return None;
        }
        (CapabilityKind::Host, path)
    } else {
        let path = after.strip_prefix("module")?;
        if !path.starts_with('/') {
            return None;
        }
        (CapabilityKind::Module, path)
    };
    let mut path_and_query = cap_path.to_owned();
    if let Some(query) = uri.query() {
        path_and_query.push('?');
        path_and_query.push_str(query);
    }
    Some(TrustedCapability {
        token: token.to_owned(),
        kind,
        path_and_query,
    })
}

fn simple_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.contains(['\\', '#', '%'])
        && path
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !byte.is_ascii_whitespace())
}

fn parse_host_route(
    module_id: &str,
    method: &Method,
    path_and_query: &str,
) -> Result<HostRoute, StatusCode> {
    let (path, query) = match path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path_and_query, None),
    };
    if !simple_path(path) {
        return Err(StatusCode::NOT_FOUND);
    }
    let require_get = || {
        if *method == Method::GET {
            Ok(())
        } else {
            Err(StatusCode::METHOD_NOT_ALLOWED)
        }
    };
    let no_query = |query: Option<&str>| {
        if query.is_none() {
            Ok(())
        } else {
            Err(StatusCode::BAD_REQUEST)
        }
    };
    let route = match path {
        "/__orqella/session" => {
            require_get()?;
            no_query(query)?;
            HostRoute::Session
        }
        "/api/v1/info" => {
            require_get()?;
            no_query(query)?;
            HostRoute::Info
        }
        "/api/v1/nodes/local/modules" => {
            require_get()?;
            no_query(query)?;
            HostRoute::Modules
        }
        "/api/v1/nodes" => {
            require_get()?;
            no_query(query)?;
            HostRoute::Nodes
        }
        "/api/v1/nodes/local/capabilities" => {
            require_get()?;
            no_query(query)?;
            HostRoute::Capabilities
        }
        "/api/v1/views/recovery" => {
            require_get()?;
            no_query(query)?;
            HostRoute::Recovery
        }
        "/api/v1/nodes/local/module-access" => {
            require_get()?;
            let query = query.ok_or(StatusCode::BAD_REQUEST)?;
            let mut pairs = url::form_urlencoded::parse(query.as_bytes());
            let Some((key, value)) = pairs.next() else {
                return Err(StatusCode::BAD_REQUEST);
            };
            if key != "after" || pairs.next().is_some() {
                return Err(StatusCode::BAD_REQUEST);
            }
            let after = Uuid::parse_str(&value).map_err(|_| StatusCode::BAD_REQUEST)?;
            HostRoute::ModuleAccess(after)
        }
        "/api/v1/views/module/recovery" => {
            if *method != Method::POST {
                return Err(StatusCode::METHOD_NOT_ALLOWED);
            }
            no_query(query)?;
            HostRoute::ModuleRecovery
        }
        _ => {
            if let Some(id) = path.strip_prefix("/api/v1/modules/")
                && !id.contains('/')
            {
                if id != module_id {
                    return Err(StatusCode::NOT_FOUND);
                }
                require_get()?;
                no_query(query)?;
                HostRoute::ModuleDetail
            } else {
                return Err(StatusCode::NOT_FOUND);
            }
        }
    };
    Ok(route)
}

fn valid_asset_query(query: &str) -> bool {
    !query.is_empty()
        && query.len() <= 2048
        && !query.contains(['#', '\\'])
        && !query
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
        && !url::form_urlencoded::parse(query.as_bytes())
            .any(|(key, _)| key.starts_with("__orqella"))
}

fn parse_module_route(module_id: &str, path_and_query: &str) -> Result<ModuleEndpoint, StatusCode> {
    let (path, query) = match path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path_and_query, None),
    };
    if path.is_empty()
        || path.len() > 4096
        || !path.starts_with('/')
        || path.contains(['\\', '#'])
        || path
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
    {
        return Err(StatusCode::NOT_FOUND);
    }
    if let Some(query) = query
        && !valid_asset_query(query)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    match path {
        "/assets/theme.css" | "/assets/themes/current.css" => {
            return Ok(ModuleEndpoint::SharedAsset(SharedAsset::CurrentThemeCss));
        }
        "/assets/module.css" => {
            return Ok(ModuleEndpoint::SharedAsset(SharedAsset::ModuleCss));
        }
        "/assets/logo.png" => {
            return Ok(ModuleEndpoint::SharedAsset(SharedAsset::LogoPng));
        }
        "/assets/theme.css/extra"
        | "/assets/themes/current.css/extra"
        | "/assets/_shell/anything"
        | "/assets/themes/other.css" => return Err(StatusCode::NOT_FOUND),
        _ => {}
    }
    let prefix = format!("/m/{module_id}");
    let relative = if path == prefix {
        ""
    } else if let Some(rest) = path.strip_prefix(&format!("{prefix}/")) {
        rest
    } else {
        return Err(StatusCode::NOT_FOUND);
    };
    if relative == "ws" || relative.starts_with("ws/") {
        return Err(StatusCode::NOT_FOUND);
    }
    if relative == "settings" || relative == "overview" {
        return Err(StatusCode::NOT_FOUND);
    }
    if !valid_relative_module_path(relative) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(ModuleEndpoint::Page {
        relative_path: relative.to_owned(),
        query: query.map(str::to_owned),
    })
}

fn host_name_checked(headers: &HeaderMap, port: u16) -> Option<String> {
    let raw = headers.get(header::HOST)?.to_str().ok()?.trim();
    let (name, value) = raw.split_once(':')?;
    if value != port.to_string() {
        return None;
    }
    let name = name.to_ascii_lowercase();
    if name.is_empty()
        || name.len() > 253
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'))
    {
        return None;
    }
    Some(name)
}

fn parse_work_hostname(hostname: &str) -> Option<&str> {
    let rest = hostname.strip_suffix(".modules.orqella.localhost")?;
    let (label, token) = rest.rsplit_once(".w-")?;
    if !hex_lower(token, 32) || !label.starts_with("m-") {
        return None;
    }
    let mut pieces = label.split('-');
    let Some("m") = pieces.next() else {
        return None;
    };
    let (Some(label_hex), Some(partition), None) = (pieces.next(), pieces.next(), pieces.next())
    else {
        return None;
    };
    if !hex_lower(label_hex, 16) || !hex_lower(partition, 24) {
        return None;
    }
    Some(token)
}

fn base_asset_response(asset: &PinnedAsset, head: bool) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, asset.content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(if head {
            Body::empty()
        } else {
            Body::from(Bytes::from_static(asset.bytes))
        })
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn trusted_asset_response(asset: &PinnedAsset, head: bool) -> Response {
    let (csp, referrer) = match asset.class {
        super::assets::AssetClass::TrustedPage => (TRUSTED_CSP, true),
        super::assets::AssetClass::TrustedScript => (TRUSTED_SCRIPT_CSP, false),
        super::assets::AssetClass::TrustedTheme => (
            "default-src 'none'; style-src 'self'; frame-ancestors 'none'",
            false,
        ),
        super::assets::AssetClass::WorkBootstrap => {
            return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let mut response = base_asset_response(asset, head);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(csp),
    );
    if referrer {
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
    }
    response
}

fn work_asset_response(asset: &PinnedAsset, head: bool, trusted_origin: &str) -> Response {
    if asset.class != super::assets::AssetClass::WorkBootstrap {
        return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let Ok(csp) = HeaderValue::from_str(&work_csp(trusted_origin)) else {
        return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let mut response = base_asset_response(asset, head);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, csp);
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

fn empty_response(status: StatusCode) -> Response {
    status.into_response()
}

/// Common framing-denial wrapper for every response served on the trusted
/// host, including static assets, capability responses, errors/empty statuses
/// and OPTIONS/405 paths. Work-host responses are intentionally not wrapped:
/// work bootstrap documents use exact per-window `frame-ancestors` CSP instead.
fn with_trusted_framing(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    let already_denies_framing = headers
        .get_all(header::CONTENT_SECURITY_POLICY)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| {
            value
                .to_ascii_lowercase()
                .contains("frame-ancestors 'none'")
        });
    if !already_denies_framing {
        headers.append(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("frame-ancestors 'none'"),
        );
    }
    response
}

fn protocol_headers(headers: &HeaderMap) -> Result<Vec<String>, StatusCode> {
    let mut protocols = Vec::new();
    let mut total = 0usize;
    for value in headers.get_all(header::SEC_WEBSOCKET_PROTOCOL) {
        let value = value.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
        for protocol in value.split(',').map(str::trim) {
            if protocol.is_empty()
                || protocol.len() > 1024
                || protocol
                    .bytes()
                    .any(|byte| !byte.is_ascii_graphic() || byte == b',')
            {
                return Err(StatusCode::BAD_REQUEST);
            }
            total = total.saturating_add(protocol.len());
            if total > 4096 || protocols.len() >= 32 {
                return Err(StatusCode::BAD_REQUEST);
            }
            protocols.push(protocol.to_owned());
        }
    }
    Ok(protocols)
}

async fn handle_trusted_host(
    state: Arc<ListenerState>,
    uri: Uri,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    request: Request<Body>,
) -> Response {
    if let Some(capability) = parse_trusted_capability(&uri) {
        let Some(record) = state.windows.lookup_token(&capability.token) else {
            return empty_response(StatusCode::NOT_FOUND);
        };
        if record.phase() == WindowPhase::Disposed {
            return empty_response(StatusCode::NOT_FOUND);
        }
        return match capability.kind {
            CapabilityKind::Host => {
                if ws.is_ok() {
                    return empty_response(StatusCode::NOT_FOUND);
                }
                handle_host_capability(state, record, &capability.path_and_query, request).await
            }
            CapabilityKind::Module => match ws {
                Ok(upgrade) => {
                    handle_module_websocket(
                        state,
                        record,
                        &capability.path_and_query,
                        request,
                        upgrade,
                    )
                    .await
                }
                Err(_) => {
                    let method = request.method().clone();
                    handle_module_http(state, record, &capability.path_and_query, &method).await
                }
            },
        };
    }
    let method = request.method().clone();
    handle_trusted_static(&uri, &method)
}

async fn handle_request(
    State(state): State<Arc<ListenerState>>,
    OriginalUri(uri): OriginalUri,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    request: Request<Body>,
) -> Response {
    let Some(host) = host_name_checked(request.headers(), state.port) else {
        return empty_response(StatusCode::NOT_FOUND);
    };
    if host == super::profile_port::TRUSTED_HOST {
        let response = handle_trusted_host(state, uri, ws, request).await;
        return with_trusted_framing(response);
    }
    let Some(work_token) = parse_work_hostname(&host) else {
        return empty_response(StatusCode::NOT_FOUND);
    };
    let Some(record) = state.windows.lookup_work(work_token) else {
        return empty_response(StatusCode::NOT_FOUND);
    };
    if !record
        .descriptor
        .supports_work_host(&host, &record.work_token)
    {
        return empty_response(StatusCode::NOT_FOUND);
    }
    if ws.is_ok() {
        return empty_response(StatusCode::NOT_FOUND);
    }
    if record.phase() == WindowPhase::Disposed {
        return empty_response(StatusCode::NOT_FOUND);
    }
    let path = uri.path();
    if path == "/favicon.ico" {
        if active_module_revision(&state, &record).is_err() {
            return empty_response(StatusCode::SERVICE_UNAVAILABLE);
        }
        return empty_response(StatusCode::NO_CONTENT);
    }
    if let Some(asset) = work_route(path) {
        return handle_work_static(&state, &record, asset, request.method());
    }
    let mut path_and_query = path.to_owned();
    if let Some(query) = uri.query() {
        path_and_query.push('?');
        path_and_query.push_str(query);
    }
    let method = request.method().clone();
    handle_module_http(state, record, &path_and_query, &method).await
}

fn handle_trusted_static(uri: &Uri, method: &Method) -> Response {
    if *method != Method::GET && *method != Method::HEAD {
        return empty_response(StatusCode::METHOD_NOT_ALLOWED);
    }
    if uri.query().is_some() {
        return empty_response(StatusCode::NOT_FOUND);
    }
    if uri.path() == "/favicon.ico" {
        return empty_response(StatusCode::NO_CONTENT);
    }
    let Some(asset) = trusted_route(uri.path()) else {
        return empty_response(StatusCode::NOT_FOUND);
    };
    trusted_asset_response(asset, *method == Method::HEAD)
}

fn map_http_error(error: ScopedHttpError) -> Response {
    match error {
        ScopedHttpError::InvalidRequest(_) => empty_response(StatusCode::BAD_REQUEST),
        ScopedHttpError::ResponseTooLarge | ScopedHttpError::HeaderLimit => {
            empty_response(StatusCode::BAD_GATEWAY)
        }
        ScopedHttpError::RedirectBlocked => empty_response(StatusCode::BAD_GATEWAY),
        ScopedHttpError::Cancelled(_) => empty_response(StatusCode::SERVICE_UNAVAILABLE),
        _ => empty_response(StatusCode::BAD_GATEWAY),
    }
}

#[derive(Debug)]
enum RouteDispatch {
    ActiveHost {
        revision: String,
    },
    ActiveModule {
        revision: String,
    },
    CandidateProof {
        endpoint: CandidateProofEndpoint,
        revision: Option<String>,
    },
}

async fn authorize_and_stream(
    state: Arc<ListenerState>,
    record: &WindowRecord,
    requested: ScopedHttpRequest,
    route: RouteDispatch,
) -> Response {
    let intent = record.descriptor.window_intent;
    let use_kind = match route {
        RouteDispatch::ActiveHost { .. } | RouteDispatch::CandidateProof { .. } => LeaseUse::Host,
        RouteDispatch::ActiveModule { .. } => LeaseUse::Module,
    };
    let authorization = match state.backend.authorize_request(intent, use_kind).await {
        Ok(value) => value,
        Err(_) => return empty_response(StatusCode::SERVICE_UNAVAILABLE),
    };
    let dispatch_request = match &route {
        RouteDispatch::ActiveHost { revision } => {
            DispatchRequest::active_host(Some(revision.as_str()))
        }
        RouteDispatch::ActiveModule { revision } => {
            DispatchRequest::active_module(Some(revision.as_str()))
        }
        RouteDispatch::CandidateProof { endpoint, revision } => {
            DispatchRequest::candidate_proof(*endpoint, revision.as_deref())
        }
    };
    let permit = match state
        .backend
        .begin_dispatch(&authorization, dispatch_request)
        .await
    {
        Ok(permit) => permit,
        Err(_) => return empty_response(StatusCode::SERVICE_UNAVAILABLE),
    };
    let mut exchange = match state.backend.send_http(permit, requested).await {
        Ok(exchange) => exchange,
        Err(error) => {
            return map_http_error(error);
        }
    };
    let head: ScopedResponseHead = match state.backend.head(&mut exchange).await {
        Ok(head) => head,
        Err(error) => return map_http_error(error),
    };
    let status = StatusCode::from_u16(head.status()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut builder = Response::builder().status(status);
    let headers = builder.headers_mut().expect("response headers");
    for (name, value) in head.headers() {
        let name_lower = name.to_ascii_lowercase();
        if matches!(
            name_lower.as_str(),
            "set-cookie"
                | "clear-site-data"
                | "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
        ) {
            continue;
        }
        if let (Ok(header_name), Ok(header_value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            headers.append(header_name, header_value);
        }
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    let backend = state.backend.clone();
    let stream = futures_util::stream::unfold(Some((backend, exchange)), |state| async move {
        let (backend, mut exchange) = state?;
        match backend.next_chunk(&mut exchange).await {
            Ok(Some(chunk)) => Some((
                Ok::<Bytes, std::io::Error>(Bytes::from(chunk)),
                Some((backend, exchange)),
            )),
            Ok(None) => None,
            Err(_) => Some((
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "scoped upstream ended",
                )),
                None,
            )),
        }
    });
    builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| empty_response(StatusCode::BAD_GATEWAY))
}

async fn handle_host_capability(
    state: Arc<ListenerState>,
    record: Arc<WindowRecord>,
    path_and_query: &str,
    request: Request<Body>,
) -> Response {
    let method = request.method().clone();
    let route = match parse_host_route(&record.descriptor.module_id, &method, path_and_query) {
        Ok(route) => route,
        Err(status) => return empty_response(status),
    };
    let intent = record.descriptor.window_intent;
    let snapshot = match state.backend.window_snapshot(intent) {
        Ok(snapshot) => snapshot,
        Err(_) => return empty_response(StatusCode::SERVICE_UNAVAILABLE),
    };
    let phase = record.phase();
    // Active trusted-host routes (all read-only/proof routes in the host
    // allowlist) remain usable during Attaching/Open/Committing so Kit watches
    // and commit validation cannot deadlock. Module/work traffic is gated in
    // handle_module_http/websocket to Attaching/Open only, so Committing keeps
    // module HTTP/WS barred until exact CommitAdopt success.
    let active_route = snapshot.state == WindowState::Active
        && snapshot.candidate.is_none()
        && snapshot.active.is_some()
        && matches!(
            phase,
            WindowPhase::Attaching | WindowPhase::Open | WindowPhase::Committing
        );
    let candidate_route = snapshot.state == WindowState::Paused
        && snapshot.candidate.is_some()
        && phase == WindowPhase::Validating;
    if !active_route && !candidate_route {
        return empty_response(StatusCode::SERVICE_UNAVAILABLE);
    }
    let route_dispatch = if active_route {
        let active = snapshot.active.as_ref().expect("active checked");
        RouteDispatch::ActiveHost {
            revision: active.session_revision.clone(),
        }
    } else {
        let candidate = snapshot.candidate.as_ref().expect("candidate checked");
        let revision = candidate.session_revision.clone();
        match route {
            HostRoute::Session => RouteDispatch::CandidateProof {
                endpoint: CandidateProofEndpoint::Session,
                revision: None,
            },
            HostRoute::Info => RouteDispatch::CandidateProof {
                endpoint: CandidateProofEndpoint::Info,
                revision: Some(revision),
            },
            HostRoute::Modules => RouteDispatch::CandidateProof {
                endpoint: CandidateProofEndpoint::Modules,
                revision: Some(revision),
            },
            HostRoute::Recovery => RouteDispatch::CandidateProof {
                endpoint: CandidateProofEndpoint::Recovery,
                revision: Some(revision),
            },
            HostRoute::ModuleRecovery => RouteDispatch::CandidateProof {
                endpoint: CandidateProofEndpoint::ModuleRecovery,
                revision: Some(revision),
            },
            HostRoute::Nodes
            | HostRoute::ModuleAccess(_)
            | HostRoute::Capabilities
            | HostRoute::ModuleDetail => {
                return empty_response(StatusCode::SERVICE_UNAVAILABLE);
            }
        }
    };
    let candidate_endpoint = match &route_dispatch {
        RouteDispatch::CandidateProof { endpoint, .. } => Some(*endpoint),
        _ => None,
    };
    let (request, body) = match route {
        HostRoute::Session => (
            match candidate_endpoint {
                Some(endpoint) => ScopedHttpRequest::CandidateProof {
                    endpoint,
                    body: None,
                },
                None => ScopedHttpRequest::Host {
                    endpoint: HostEndpoint::Session,
                    body: None,
                },
            },
            None,
        ),
        HostRoute::Info => (
            match candidate_endpoint {
                Some(endpoint) => ScopedHttpRequest::CandidateProof {
                    endpoint,
                    body: None,
                },
                None => ScopedHttpRequest::Host {
                    endpoint: HostEndpoint::Info,
                    body: None,
                },
            },
            None,
        ),
        HostRoute::Modules => (
            match candidate_endpoint {
                Some(endpoint) => ScopedHttpRequest::CandidateProof {
                    endpoint,
                    body: None,
                },
                None => ScopedHttpRequest::Host {
                    endpoint: HostEndpoint::Modules,
                    body: None,
                },
            },
            None,
        ),
        HostRoute::Nodes => (
            ScopedHttpRequest::Host {
                endpoint: HostEndpoint::Nodes,
                body: None,
            },
            None,
        ),
        HostRoute::ModuleAccess(after) => (
            ScopedHttpRequest::Host {
                endpoint: HostEndpoint::ModuleAccess { after },
                body: None,
            },
            None,
        ),
        HostRoute::Capabilities => (
            ScopedHttpRequest::Host {
                endpoint: HostEndpoint::Capabilities,
                body: None,
            },
            None,
        ),
        HostRoute::Recovery => (
            match candidate_endpoint {
                Some(endpoint) => ScopedHttpRequest::CandidateProof {
                    endpoint,
                    body: None,
                },
                None => ScopedHttpRequest::Host {
                    endpoint: HostEndpoint::Recovery,
                    body: None,
                },
            },
            None,
        ),
        HostRoute::ModuleDetail => (
            ScopedHttpRequest::Host {
                endpoint: HostEndpoint::ModuleDetail,
                body: None,
            },
            None,
        ),
        HostRoute::ModuleRecovery => {
            let bytes = match axum::body::to_bytes(request.into_body(), MAX_HOST_BODY_BYTES).await {
                Ok(bytes) => bytes,
                Err(_) => return empty_response(StatusCode::PAYLOAD_TOO_LARGE),
            };
            if bytes.is_empty() {
                return empty_response(StatusCode::BAD_REQUEST);
            }
            (
                match candidate_endpoint {
                    Some(endpoint) => ScopedHttpRequest::CandidateProof {
                        endpoint,
                        body: Some(bytes.to_vec()),
                    },
                    None => ScopedHttpRequest::Host {
                        endpoint: HostEndpoint::ModuleRecovery,
                        body: Some(bytes.to_vec()),
                    },
                },
                Some(bytes),
            )
        }
    };
    let _ = body;
    authorize_and_stream(state, &record, request, route_dispatch).await
}

/// Module/work authority-plane gate shared by module HTTP, module WebSocket,
/// work bootstrap/static assets and favicon. Every work-origin route requires
/// bridge Attaching/Open plus an Active owner snapshot with no pending
/// candidate; trusted-origin host read/proof and hidden-purge static routes
/// do not use this gate.
fn active_module_revision(
    state: &ListenerState,
    record: &Arc<WindowRecord>,
) -> Result<String, StatusCode> {
    if !matches!(record.phase(), WindowPhase::Attaching | WindowPhase::Open) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let snapshot = state
        .backend
        .window_snapshot(record.descriptor.window_intent)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if snapshot.state != WindowState::Active
        || snapshot.candidate.is_some()
        || snapshot.active.is_none()
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(snapshot
        .active
        .as_ref()
        .expect("active checked")
        .session_revision
        .clone())
}

fn handle_work_static(
    state: &ListenerState,
    record: &Arc<WindowRecord>,
    asset: &PinnedAsset,
    method: &Method,
) -> Response {
    if *method != Method::GET && *method != Method::HEAD {
        return empty_response(StatusCode::METHOD_NOT_ALLOWED);
    }
    if let Err(status) = active_module_revision(state, record) {
        return empty_response(status);
    }
    work_asset_response(asset, *method == Method::HEAD, &state.trusted_origin)
}

async fn handle_module_http(
    state: Arc<ListenerState>,
    record: Arc<WindowRecord>,
    path_and_query: &str,
    method: &Method,
) -> Response {
    if method != Method::GET {
        return empty_response(StatusCode::METHOD_NOT_ALLOWED);
    }
    let active_revision = match active_module_revision(&state, &record) {
        Ok(revision) => revision,
        Err(status) => return empty_response(status),
    };
    let endpoint = match parse_module_route(&record.descriptor.module_id, path_and_query) {
        Ok(endpoint) => endpoint,
        Err(status) => return empty_response(status),
    };
    let request = ScopedHttpRequest::Module {
        endpoint,
        body: None,
    };
    authorize_and_stream(
        state,
        &record,
        request,
        RouteDispatch::ActiveModule {
            revision: active_revision,
        },
    )
    .await
}

fn map_socket_error(error: ScopedSocketError) -> Response {
    match error {
        ScopedSocketError::InvalidRequest(_) => empty_response(StatusCode::BAD_REQUEST),
        ScopedSocketError::RoleDenied => empty_response(StatusCode::FORBIDDEN),
        ScopedSocketError::HandshakeRejected(status) => StatusCode::from_u16(status)
            .unwrap_or(StatusCode::BAD_GATEWAY)
            .into_response(),
        ScopedSocketError::HandshakeFailed
        | ScopedSocketError::RedirectBlocked
        | ScopedSocketError::Transport => empty_response(StatusCode::BAD_GATEWAY),
        ScopedSocketError::Cancelled(_) | ScopedSocketError::Unavailable => {
            empty_response(StatusCode::SERVICE_UNAVAILABLE)
        }
        ScopedSocketError::Timeout => empty_response(StatusCode::GATEWAY_TIMEOUT),
        ScopedSocketError::MessageTooLarge
        | ScopedSocketError::Backpressure
        | ScopedSocketError::Protocol
        | ScopedSocketError::Closed => empty_response(StatusCode::BAD_GATEWAY),
    }
}

async fn handle_module_websocket(
    state: Arc<ListenerState>,
    record: Arc<WindowRecord>,
    path_and_query: &str,
    request: Request<Body>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let active_revision = match active_module_revision(&state, &record) {
        Ok(revision) => revision,
        Err(status) => return empty_response(status),
    };
    let intent = record.descriptor.window_intent;
    let Some(origin) = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return empty_response(StatusCode::FORBIDDEN);
    };
    if origin != state.trusted_origin {
        return empty_response(StatusCode::FORBIDDEN);
    }
    let path_only = path_and_query.split('?').next().unwrap_or_default();
    let expected_prefix = format!("/m/{}/ws/", record.descriptor.module_id);
    if !path_only.starts_with(&expected_prefix)
        || path_only.len() > 4096
        || path_and_query.len() > 6144
        || path_and_query.contains(['\\', '#'])
        || path_and_query
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
    {
        return empty_response(StatusCode::NOT_FOUND);
    }
    let protocols = match protocol_headers(request.headers()) {
        Ok(protocols) => protocols,
        Err(status) => return empty_response(status),
    };
    let socket_request = match ScopedSocketRequest::new(path_and_query, protocols) {
        Ok(request) => request,
        Err(ScopedSocketError::InvalidRequest(_)) => {
            return empty_response(StatusCode::BAD_REQUEST);
        }
        Err(_) => return empty_response(StatusCode::BAD_REQUEST),
    };
    let authorization = match state
        .backend
        .authorize_request(intent, LeaseUse::Module)
        .await
    {
        Ok(value) => value,
        Err(_) => return empty_response(StatusCode::SERVICE_UNAVAILABLE),
    };
    let dispatch_request = DispatchRequest::active_module(Some(&active_revision));
    let permit = match state
        .backend
        .begin_dispatch(&authorization, dispatch_request)
        .await
    {
        Ok(permit) => permit,
        Err(_) => return empty_response(StatusCode::SERVICE_UNAVAILABLE),
    };
    let upstream = match state.backend.open_socket(permit, socket_request).await {
        Ok(socket) => socket,
        Err(error) => return map_socket_error(error),
    };
    let selected = upstream.selected_protocol().map(str::to_owned);
    let mut upgrade = upgrade
        .max_message_size(MAX_SOCKET_MESSAGE_BYTES)
        .max_frame_size(MAX_SOCKET_FRAME_BYTES);
    if let Some(selected) = selected {
        upgrade = upgrade.protocols([selected]);
    }
    upgrade.on_upgrade(move |socket| bridge_websocket(socket, upstream))
}

enum SocketEvent {
    Browser(Option<Result<AxumMessage, axum::Error>>),
    Upstream(Result<Option<SocketMessage>, ScopedSocketError>),
}

async fn bridge_websocket(browser: WebSocket, mut upstream: ScopedSocket) {
    let (mut browser_tx, mut browser_rx) = browser.split();
    loop {
        let event = tokio::select! {
            biased;
            message = browser_rx.next() => SocketEvent::Browser(message),
            message = upstream.next_message() => SocketEvent::Upstream(message),
        };
        match event {
            SocketEvent::Browser(Some(Ok(AxumMessage::Text(text)))) => {
                if upstream.send_text(&text).await.is_err() {
                    break;
                }
            }
            SocketEvent::Browser(Some(Ok(AxumMessage::Binary(bytes)))) => {
                if upstream.send_binary(&bytes).await.is_err() {
                    break;
                }
            }
            SocketEvent::Browser(Some(Ok(AxumMessage::Ping(payload)))) => {
                if upstream.send_ping(&payload).await.is_err() {
                    break;
                }
            }
            SocketEvent::Browser(Some(Ok(AxumMessage::Pong(payload)))) => {
                if upstream.send_pong(&payload).await.is_err() {
                    break;
                }
            }
            SocketEvent::Browser(Some(Ok(AxumMessage::Close(frame)))) => {
                let (code, reason) = match frame {
                    Some(frame) => (frame.code, frame.reason.to_string()),
                    None => (1000, String::new()),
                };
                let code = if (1000..=4999).contains(&code) {
                    code
                } else {
                    1000
                };
                let reason = if reason.len() <= 123 {
                    reason.as_str()
                } else {
                    ""
                };
                let _ = upstream.close(code, reason).await;
                break;
            }
            SocketEvent::Browser(_) => break,
            SocketEvent::Upstream(Ok(Some(SocketMessage::Text(text)))) => {
                if browser_tx
                    .send(AxumMessage::Text(text.into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            SocketEvent::Upstream(Ok(Some(SocketMessage::Binary(bytes)))) => {
                if browser_tx
                    .send(AxumMessage::Binary(bytes.into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            SocketEvent::Upstream(Ok(Some(SocketMessage::Close { code, reason }))) => {
                let frame = AxumCloseFrame {
                    code: code
                        .filter(|code| (1000..=4999).contains(code))
                        .unwrap_or(1000),
                    reason: reason.into(),
                };
                let _ = browser_tx.send(AxumMessage::Close(Some(frame))).await;
                break;
            }
            SocketEvent::Upstream(Ok(None)) | SocketEvent::Upstream(Err(_)) => break,
        }
    }
    upstream.abort();
    let _ = browser_tx.close().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uri(path: &str) -> Uri {
        path.parse().unwrap()
    }

    #[test]
    fn capability_paths_require_64_hex_token_and_exact_kind_prefix() {
        let token = "a".repeat(64);
        let parsed = parse_trusted_capability(&uri(&format!(
            "/__orqella/scoped/{token}/host/__orqella/session"
        )))
        .unwrap();
        assert_eq!(parsed.token, token);
        assert_eq!(parsed.kind, CapabilityKind::Host);
        assert_eq!(parsed.path_and_query, "/__orqella/session");
        let module = parse_trusted_capability(&uri(&format!(
            "/__orqella/scoped/{token}/module/m/sample/data.txt?x=1"
        )))
        .unwrap();
        assert_eq!(module.kind, CapabilityKind::Module);
        assert_eq!(module.path_and_query, "/m/sample/data.txt?x=1");
        for bad in [
            format!(
                "/__orqella/scoped/{}/host/__orqella/session",
                "a".repeat(63)
            ),
            format!(
                "/__orqella/scoped/{}/hostile/__orqella/session",
                "a".repeat(64)
            ),
            format!("/__orqella/scoped/{}/host", "a".repeat(64)),
            format!("/__orqella/scoped/{}/other/api/v1/info", "a".repeat(64)),
            format!("/__orqella/scoped/{}!/host/api/v1/info", "a".repeat(63)),
        ] {
            assert!(parse_trusted_capability(&uri(&bad)).is_none(), "{bad}");
        }
    }

    #[test]
    fn host_routes_are_exact_methods_and_queries() {
        let uuid = Uuid::new_v4();
        assert_eq!(
            parse_host_route("sample", &Method::GET, "/__orqella/session"),
            Ok(HostRoute::Session)
        );
        assert_eq!(
            parse_host_route("sample", &Method::GET, "/api/v1/info"),
            Ok(HostRoute::Info)
        );
        assert_eq!(
            parse_host_route(
                "sample",
                &Method::GET,
                &format!("/api/v1/nodes/local/module-access?after={uuid}")
            ),
            Ok(HostRoute::ModuleAccess(uuid))
        );
        assert_eq!(
            parse_host_route("sample", &Method::POST, "/api/v1/views/module/recovery"),
            Ok(HostRoute::ModuleRecovery)
        );
        assert_eq!(
            parse_host_route("sample", &Method::GET, "/api/v1/modules/sample"),
            Ok(HostRoute::ModuleDetail)
        );
        assert_eq!(
            parse_host_route("sample", &Method::GET, "/api/v1/modules/other"),
            Err(StatusCode::NOT_FOUND)
        );
        assert_eq!(
            parse_host_route("sample", &Method::POST, "/api/v1/info"),
            Err(StatusCode::METHOD_NOT_ALLOWED)
        );
        assert_eq!(
            parse_host_route("sample", &Method::GET, "/api/v1/info?x=1"),
            Err(StatusCode::BAD_REQUEST)
        );
        assert_eq!(
            parse_host_route("sample", &Method::GET, "/__orqella/recovery"),
            Err(StatusCode::NOT_FOUND)
        );
        assert_eq!(
            parse_host_route("sample", &Method::GET, "/api/v1/nodes/local/module-access"),
            Err(StatusCode::BAD_REQUEST)
        );
        assert_eq!(
            parse_host_route(
                "sample",
                &Method::GET,
                "/api/v1/nodes/local/module-access?after=bad"
            ),
            Err(StatusCode::BAD_REQUEST)
        );
        assert_eq!(
            parse_host_route(
                "sample",
                &Method::GET,
                &format!("/api/v1/nodes/local/module-access?after={uuid}&extra=1")
            ),
            Err(StatusCode::BAD_REQUEST)
        );
        assert_eq!(
            parse_host_route("sample", &Method::GET, "/api/v1/info#fragment"),
            Err(StatusCode::NOT_FOUND)
        );
    }

    #[test]
    fn module_routes_only_allow_bound_module_and_shared_assets() {
        assert_eq!(
            parse_module_route("sample", "/m/sample/"),
            Ok(ModuleEndpoint::Page {
                relative_path: String::new(),
                query: None
            })
        );
        assert_eq!(
            parse_module_route("sample", "/m/sample/data.txt?v=1"),
            Ok(ModuleEndpoint::Page {
                relative_path: "data.txt".into(),
                query: Some("v=1".into())
            })
        );
        assert_eq!(
            parse_module_route("sample", "/assets/theme.css"),
            Ok(ModuleEndpoint::SharedAsset(SharedAsset::CurrentThemeCss))
        );
        assert_eq!(
            parse_module_route("sample", "/assets/themes/current.css?v=1"),
            Ok(ModuleEndpoint::SharedAsset(SharedAsset::CurrentThemeCss))
        );
        assert_eq!(
            parse_module_route("sample", "/assets/module.css"),
            Ok(ModuleEndpoint::SharedAsset(SharedAsset::ModuleCss))
        );
        assert_eq!(
            parse_module_route("sample", "/assets/logo.png"),
            Ok(ModuleEndpoint::SharedAsset(SharedAsset::LogoPng))
        );
        for bad in [
            "/m/other/",
            "/m/sample/../secret",
            "/m/sample/%2e%2e/secret",
            "/m/sample/ws/echo",
            "/m/sample/settings",
            "/m/sample/overview",
            "/n/peer/m/sample/",
            "/api/v1/info",
            "/__orqella/session",
            "/assets/themes/evil.css",
            "/m/sample/a//b",
            "/m/sample/.hidden",
            "/m/sample/%2fescape",
        ] {
            assert!(
                parse_module_route("sample", bad).is_err(),
                "unexpectedly allowed {bad}"
            );
        }
        assert_eq!(
            parse_module_route("sample", "/m/sample/data?__orqella_ws=token"),
            Err(StatusCode::BAD_REQUEST)
        );
    }

    #[test]
    fn hosts_require_exact_port_lowercase_shape_and_work_token() {
        let token = "0123456789abcdef0123456789abcdef";
        let host = format!(
            "m-0123456789abcdef-0123456789abcdef01234567.w-{token}.modules.orqella.localhost"
        );
        assert_eq!(parse_work_hostname(&host), Some(token));
        assert!(parse_work_hostname(&host.replace("m-0123", "M-0123")).is_none());
        assert!(
            parse_work_hostname(&host.replace(token, "A23456789abcdef0123456789abcdef0")).is_none()
        );
        assert!(parse_work_hostname("trusted.orqella.localhost").is_none());
        let mut headers = HeaderMap::new();
        headers.insert(
            header::HOST,
            "trusted.orqella.localhost:31940".parse().unwrap(),
        );
        assert_eq!(
            host_name_checked(&headers, 31940).as_deref(),
            Some("trusted.orqella.localhost")
        );
        assert!(host_name_checked(&headers, 31941).is_none());
        headers.insert(header::HOST, "trusted.orqella.localhost".parse().unwrap());
        assert!(host_name_checked(&headers, 31940).is_none());
        headers.insert(
            header::HOST,
            "evil.orqella.localhost:31940".parse().unwrap(),
        );
        assert_eq!(
            host_name_checked(&headers, 31940).as_deref(),
            Some("evil.orqella.localhost")
        );
    }

    fn assert_trusted_framing(response: &Response) {
        assert_eq!(
            response.headers().get(header::X_FRAME_OPTIONS).unwrap(),
            "DENY"
        );
        let policies: Vec<&str> = response
            .headers()
            .get_all(header::CONTENT_SECURITY_POLICY)
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect();
        assert!(
            policies
                .iter()
                .any(|policy| policy.contains("frame-ancestors 'none'")),
            "missing frame-ancestors none: {policies:?}"
        );
    }

    #[test]
    fn all_trusted_host_status_classes_get_exact_framing_denial() {
        for status in [
            StatusCode::OK,
            StatusCode::NO_CONTENT,
            StatusCode::BAD_REQUEST,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::METHOD_NOT_ALLOWED,
            StatusCode::PAYLOAD_TOO_LARGE,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            let response = with_trusted_framing(empty_response(status));
            assert_eq!(response.status(), status);
            assert_eq!(
                response.headers().get(header::X_FRAME_OPTIONS).unwrap(),
                "DENY"
            );
            let policies: Vec<&str> = response
                .headers()
                .get_all(header::CONTENT_SECURITY_POLICY)
                .iter()
                .map(|value| value.to_str().unwrap())
                .collect();
            assert_eq!(policies, vec!["frame-ancestors 'none'"], "{status}");
        }

        // OPTIONS on a trusted route is rejected with the common wrapper.
        let options = with_trusted_framing(handle_trusted_static(&uri("/"), &Method::OPTIONS));
        assert_eq!(options.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_trusted_framing(&options);
        let options_csp: Vec<&str> = options
            .headers()
            .get_all(header::CONTENT_SECURITY_POLICY)
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect();
        assert_eq!(options_csp, vec!["frame-ancestors 'none'"]);

        let missing = with_trusted_framing(handle_trusted_static(
            &uri("/__orqella/missing"),
            &Method::GET,
        ));
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_trusted_framing(&missing);

        let head = with_trusted_framing(trusted_asset_response(trusted_route("/").unwrap(), true));
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(
            head.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(),
            TRUSTED_CSP
        );
        assert_eq!(
            head.headers()
                .get_all(header::CONTENT_SECURITY_POLICY)
                .iter()
                .count(),
            1
        );
        assert_trusted_framing(&head);

        // Successful capability responses preserve upstream headers and gain
        // common framing denial even when the upstream CSP omitted it.
        let mut capability = empty_response(StatusCode::OK);
        capability.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'self'"),
        );
        capability.headers_mut().insert(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("SAMEORIGIN"),
        );
        let wrapped = with_trusted_framing(capability);
        assert_eq!(
            wrapped.headers().get(header::X_FRAME_OPTIONS).unwrap(),
            "DENY"
        );
        let policies: Vec<&str> = wrapped
            .headers()
            .get_all(header::CONTENT_SECURITY_POLICY)
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect();
        assert_eq!(
            policies,
            vec!["default-src 'self'", "frame-ancestors 'none'"]
        );
    }

    #[test]
    fn trusted_assets_keep_exact_content_csp_and_framing_denial() {
        let page = with_trusted_framing(trusted_asset_response(trusted_route("/").unwrap(), false));
        assert_eq!(
            page.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(),
            TRUSTED_CSP
        );
        assert_eq!(
            page.headers()
                .get_all(header::CONTENT_SECURITY_POLICY)
                .iter()
                .count(),
            1
        );
        assert_trusted_framing(&page);
        let script = with_trusted_framing(trusted_asset_response(
            trusted_route("/__orqella/view-assets/host.js").unwrap(),
            false,
        ));
        assert_eq!(
            script
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .unwrap(),
            TRUSTED_SCRIPT_CSP
        );
        assert_trusted_framing(&script);
        let theme = with_trusted_framing(trusted_asset_response(
            trusted_route("/assets/theme.css").unwrap(),
            false,
        ));
        assert_eq!(
            theme.headers().get(header::X_FRAME_OPTIONS).unwrap(),
            "DENY"
        );
        assert!(
            theme
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'")
        );
    }

    #[test]
    fn work_bootstrap_csp_uses_exact_trusted_origin_and_retains_runtime_sources() {
        let origin = "http://trusted.orqella.localhost:38139";
        let expected = "default-src 'self'; script-src 'self' 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; media-src 'self' blob: data:; connect-src 'self'; worker-src 'self' blob:; frame-src 'self'; base-uri 'self'; form-action 'self'; frame-ancestors http://trusted.orqella.localhost:38139";
        assert_eq!(work_csp(origin), expected);
        let other = work_csp("http://trusted.orqella.localhost:38140");
        assert_ne!(other, expected);
        assert!(other.ends_with("frame-ancestors http://trusted.orqella.localhost:38140"));
        for forbidden in [
            "frame-ancestors 'self'",
            "localhost:*",
            "127.0.0.1",
            "*.orqella",
        ] {
            assert!(!expected.contains(forbidden), "{forbidden}");
        }
        for route in [
            "/module-bootstrap.html",
            "/module-bootstrap.js",
            "/module-sw.js",
            "/module-bridge.js",
        ] {
            let response = work_asset_response(work_route(route).unwrap(), false, origin);
            assert_eq!(
                response
                    .headers()
                    .get(header::CONTENT_SECURITY_POLICY)
                    .unwrap(),
                expected,
                "{route}"
            );
            assert!(response.headers().get(header::X_FRAME_OPTIONS).is_none());
        }
    }

    #[test]
    fn protocol_headers_are_bounded_and_ordered() {
        let mut headers = HeaderMap::new();
        assert_eq!(protocol_headers(&headers).unwrap(), Vec::<String>::new());
        headers.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("one, two,three"),
        );
        assert_eq!(
            protocol_headers(&headers).unwrap(),
            vec!["one".to_owned(), "two".to_owned(), "three".to_owned()]
        );
        headers.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("bad, "),
        );
        assert_eq!(protocol_headers(&headers), Err(StatusCode::BAD_REQUEST));
    }

    #[tokio::test]
    async fn candidate_proof_routes_only_validation_endpoints_and_module_io_stays_barred() {
        use crate::approval_coordinator::WindowIntentId;
        use crate::approval_coordinator::tests::{
            FakePersistence, FakeVault, HostLeaseAuthorityFixture, StaticProbe,
        };
        use crate::scoped_host::bridge::{WindowDescriptor, WindowTable};
        use crate::scoped_host::lease::WindowBinding;
        use crate::scoped_host::owner::ScopedHostOwner;

        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let owner = Arc::new(
            ScopedHostOwner::<FakePersistence, FakeVault, StaticProbe>::new_with_new_registry(
                fixture.coordinator(),
            )
            .unwrap(),
        );
        let backend: Arc<dyn ScopedHostBackend> = owner.clone();
        let state = ListenerState::new(31940, backend, WindowTable::new());
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let revision = lease.session_revision().to_owned();
        let scope = lease.purge_scope().clone();
        let hub = lease.hub().machine.clone();
        let binding = WindowBinding::from_lease(&lease);
        owner.open_window(intent, binding).unwrap();
        let attempt = owner.prepare_candidate(intent, lease).await.unwrap();
        let record = state.register_window(
            WindowDescriptor::new(intent, hub, "notes".into(), revision, action, scope).unwrap(),
        );
        record.set_phase(WindowPhase::Validating);

        let request = axum::http::Request::builder()
            .method(Method::GET)
            .body(Body::empty())
            .unwrap();
        let response =
            handle_host_capability(state.clone(), record.clone(), "/__orqella/session", request)
                .await;
        assert_eq!(response.status(), StatusCode::OK);
        let request = axum::http::Request::builder()
            .method(Method::GET)
            .body(Body::empty())
            .unwrap();
        let response =
            handle_host_capability(state.clone(), record.clone(), "/api/v1/nodes", request).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let response = handle_module_http(
            state.clone(),
            record.clone(),
            "/m/notes/data.txt",
            &Method::GET,
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

        // Even if the bridge phase is reopened, a Paused+candidate owner
        // snapshot cannot admit module traffic or active-only host routes.
        record.set_phase(WindowPhase::Open);
        let response = handle_module_http(
            state.clone(),
            record.clone(),
            "/m/notes/data.txt",
            &Method::GET,
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let response = handle_work_static(
            &state,
            &record,
            work_route("/module-bootstrap.html").unwrap(),
            &Method::GET,
        );
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let request = axum::http::Request::builder()
            .method(Method::GET)
            .body(Body::empty())
            .unwrap();
        let response =
            handle_host_capability(state.clone(), record.clone(), "/__orqella/session", request)
                .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

        // Native activation succeeded but JS CommitAdopt is still pending:
        // explicit Committing phase allows active host proof/read routes while
        // module HTTP/WS stay barred until exact ack.
        use crate::scoped_host::lease::{HostCasConfirmation, HostCasOutcome};
        owner.mark_host_ready(intent).unwrap();
        owner
            .activate_initial(
                intent,
                HostCasConfirmation {
                    window_intent: intent,
                    attempt_generation: attempt.attempt_generation,
                    session_revision: attempt.session_revision.clone(),
                    purge_scope: attempt.purge_scope.clone(),
                    outcome: HostCasOutcome::Authorized,
                },
            )
            .await
            .unwrap();
        record.set_phase(WindowPhase::Committing);
        let request = axum::http::Request::builder()
            .method(Method::GET)
            .body(Body::empty())
            .unwrap();
        let response =
            handle_host_capability(state.clone(), record.clone(), "/__orqella/session", request)
                .await;
        assert_eq!(response.status(), StatusCode::OK);
        let response = handle_module_http(
            state.clone(),
            record.clone(),
            "/m/notes/data.txt",
            &Method::GET,
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        record.set_phase(WindowPhase::Open);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn functional_route_status_matrix_separates_trusted_host_work_and_module_boundaries() {
        use crate::approval_coordinator::WindowIntentId;
        use crate::approval_coordinator::tests::{
            FakePersistence, FakeVault, HostLeaseAuthorityFixture, StaticProbe,
        };
        use crate::scoped_host::bridge::{WindowDescriptor, WindowTable};
        use crate::scoped_host::lease::{HostCasConfirmation, HostCasOutcome, WindowBinding};
        use crate::scoped_host::owner::ScopedHostOwner;

        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let owner = Arc::new(
            ScopedHostOwner::<FakePersistence, FakeVault, StaticProbe>::new_with_new_registry(
                fixture.coordinator(),
            )
            .unwrap(),
        );
        let backend: Arc<dyn ScopedHostBackend> = owner.clone();
        let state = ListenerState::new(31940, backend, WindowTable::new());
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let revision = lease.session_revision().to_owned();
        let scope = lease.purge_scope().clone();
        let hub = lease.hub().machine.clone();
        let binding = WindowBinding::from_lease(&lease);
        owner.open_window(intent, binding).unwrap();
        let attempt = owner.prepare_candidate(intent, lease).await.unwrap();
        owner.mark_host_ready(intent).unwrap();
        owner
            .activate_initial(
                intent,
                HostCasConfirmation {
                    window_intent: intent,
                    attempt_generation: attempt.attempt_generation,
                    session_revision: attempt.session_revision.clone(),
                    purge_scope: attempt.purge_scope.clone(),
                    outcome: HostCasOutcome::Authorized,
                },
            )
            .await
            .unwrap();
        let record = state.register_window(
            WindowDescriptor::new(intent, hub, "notes".into(), revision, action, scope).unwrap(),
        );

        // Transitions follow WindowRecord sticky-phase rules while owner stays
        // Active with no candidate, isolating the listener bridge-phase matrix.
        for phase in [
            WindowPhase::Attaching,
            WindowPhase::Open,
            WindowPhase::Paused,
            WindowPhase::Validating,
            WindowPhase::Committing,
            WindowPhase::Changed,
            WindowPhase::Concealed,
        ] {
            record.set_phase(phase);
            assert_eq!(record.phase(), phase);

            // Trusted static hidden-purge/asset route is always available and
            // does not depend on a window's authority phase.
            let trusted = handle_trusted_static(&uri("/__orqella/native/purge"), &Method::GET);
            assert_eq!(trusted.status(), StatusCode::OK, "trusted static {phase:?}");

            // Trusted-host active reads/proofs stay available through
            // Attaching/Open/Committing and are barred in other phases.
            let request = axum::http::Request::builder()
                .method(Method::GET)
                .body(Body::empty())
                .unwrap();
            let host = handle_host_capability(
                state.clone(),
                record.clone(),
                "/__orqella/session",
                request,
            )
            .await;
            let expected_host = if matches!(
                phase,
                WindowPhase::Attaching | WindowPhase::Open | WindowPhase::Committing
            ) {
                StatusCode::OK
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            };
            assert_eq!(host.status(), expected_host, "host session {phase:?}");

            // All work-origin bootstrap/static assets require Attaching/Open.
            let module_open = matches!(phase, WindowPhase::Attaching | WindowPhase::Open);
            for route in [
                "/module-bootstrap.html",
                "/module-bootstrap.js",
                "/module-sw.js",
                "/module-bridge.js",
            ] {
                let response =
                    handle_work_static(&state, &record, work_route(route).unwrap(), &Method::GET);
                let expected = if module_open {
                    StatusCode::OK
                } else {
                    StatusCode::SERVICE_UNAVAILABLE
                };
                assert_eq!(response.status(), expected, "work static {route} {phase:?}");
            }

            // Module HTTP and WebSocket share active_module_revision; an
            // intentionally invalid module path proves gate admission (404
            // parse rejection) without touching backend transport.
            let gate = active_module_revision(&state, &record);
            assert_eq!(gate.is_ok(), module_open, "module route gate {phase:?}");
            if !module_open {
                assert_eq!(gate.unwrap_err(), StatusCode::SERVICE_UNAVAILABLE);
            }
            let module = handle_module_http(
                state.clone(),
                record.clone(),
                "/m/notes/../secret",
                &Method::GET,
            )
            .await;
            let expected_module = if module_open {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            };
            assert_eq!(module.status(), expected_module, "module HTTP {phase:?}");
        }
        fixture.stop().await;
    }
}
