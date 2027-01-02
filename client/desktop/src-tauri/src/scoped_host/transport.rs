//! Native-only HTTP/SSE transport for verified local scoped hub requests.
//!
//! This intentionally has no listener, browser/JS adapter or JSON/SSE proxy.
//! Every request is built from a fixed loopback coordinator target and a
//! generation-bound DispatchPermit; no caller URL or browser credential is
//! accepted. Native scoped WebSocket execution lives in `scoped_host::socket`
//! and reuses the same fixed target and owner connection fence.
//!
//! Request headers are copied only inside the one ephemeral request builder
//! callback (`with_native_headers`/`with_material`) and are never logged,
//! cached, persisted or returned. The request/response handles are dropped on
//! cancellation/failure; copied header memory is not claimed to be zeroized.
//! Accepted OS/network sends cannot be rolled back; cancellation stops further
//! sends/delivery and never replays or retargets a permit.

use super::dispatch::{
    CandidateProofEndpoint, DispatchCancelled, DispatchClass, DispatchPermit, NativeLeaseMaterial,
};
use crate::approval_coordinator::WindowIntentId;
use crate::scoped_approvals::Destination;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Semaphore, watch};
use url::{Host, Url};
use uuid::Uuid;

const SMALL_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REQUEST_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_PROOF_REQUEST_BODY_BYTES: usize = 512 * 1024;
const MAX_RESPONSE_CHUNK_BYTES: usize = 1024 * 1024;
const MAX_RESPONSE_HEADERS: usize = 128;
const MAX_RESPONSE_HEADER_BYTES: usize = 8 * 1024;
const MAX_RESPONSE_HEADER_TOTAL_BYTES: usize = 32 * 1024;
const MAX_CONCURRENT_EXCHANGES: usize = 64;

/// Owner-supplied authoritative connection fence shared with in-flight HTTP
/// exchanges. `sync_epoch` synchronously revalidates the owner connection
/// snapshot and applies its registry fence, returning the monotonic epoch;
/// `subscribe_epoch` wakes idle semaphore/header/chunk waits on explicit owner
/// connection/profile events. External snapshot changes require an owner event
/// call to wake an idle wait proactively; otherwise they are revalidated at the
/// next send/header/chunk critical point.
pub(super) trait ConnectionFence: Send + Sync {
    fn sync_epoch(&self) -> u64;
    fn subscribe_epoch(&self) -> watch::Receiver<u64>;
}

pub(super) fn sync_connection(fence: Option<&Arc<dyn ConnectionFence>>) {
    if let Some(fence) = fence {
        let _ = fence.sync_epoch();
    }
}

pub(super) fn subscribe_connection(
    fence: Option<&Arc<dyn ConnectionFence>>,
) -> Option<watch::Receiver<u64>> {
    fence.map(|fence| fence.subscribe_epoch())
}

pub(super) fn mark_connection_seen(receiver: &mut Option<watch::Receiver<u64>>) {
    if let Some(receiver) = receiver.as_mut() {
        let _ = receiver.borrow_and_update();
    }
}

pub(super) async fn wait_connection_change(receiver: &mut Option<watch::Receiver<u64>>) {
    match receiver.as_mut() {
        Some(receiver) => {
            let _ = receiver.changed().await;
        }
        None => std::future::pending::<()>().await,
    }
}

/// Fixed coordinator-verified loopback local-daemon target. Only loopback HTTP
/// origins are accepted; callers cannot supply arbitrary URLs/paths/ports from
/// JS or any remote host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedLocalHubTarget {
    origin: String,
}

impl VerifiedLocalHubTarget {
    pub(crate) fn from_coordinator_base(base: &str) -> Result<Self, ScopedHttpError> {
        let url = Url::parse(base).map_err(|_| ScopedHttpError::InvalidLocalTarget)?;
        let loopback_host = match url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
            None => false,
        };
        if url.scheme() != "http"
            || !loopback_host
            || !url.username().is_empty()
            || url.password().is_some()
            || !matches!(url.path(), "" | "/")
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(ScopedHttpError::InvalidLocalTarget);
        }
        Ok(Self {
            origin: url.origin().ascii_serialization(),
        })
    }

    pub(crate) fn origin(&self) -> &str {
        &self.origin
    }

    pub(super) fn websocket_origin(&self) -> String {
        format!(
            "ws://{}",
            self.origin
                .strip_prefix("http://")
                .expect("validated loopback HTTP origin")
        )
    }

    fn url_for(&self, path_and_query: &str) -> Result<String, ScopedHttpError> {
        if !path_and_query.starts_with('/')
            || path_and_query.starts_with("//")
            || path_and_query.contains(['\\', '#'])
            || path_and_query.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err(ScopedHttpError::InvalidRequest(
                "invalid local request path",
            ));
        }
        Ok(format!("{}{}", self.origin, path_and_query))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SharedAsset {
    ThemeCss,
    ModuleCss,
    CurrentThemeCss,
    LogoPng,
}

impl SharedAsset {
    fn path(self) -> &'static str {
        match self {
            Self::ThemeCss => "/assets/theme.css",
            Self::ModuleCss => "/assets/module.css",
            Self::CurrentThemeCss => "/assets/themes/current.css",
            Self::LogoPng => "/assets/logo.png",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HostScript {
    Page,
    Board,
    Group,
    Kit,
    Surfaces,
    Origins,
    Broker,
    Recording,
}

impl HostScript {
    fn path(self) -> &'static str {
        match self {
            Self::Page => "/page.js",
            Self::Board => "/board.js",
            Self::Group => "/group.js",
            Self::Kit => "/kit.js",
            Self::Surfaces => "/surfaces.js",
            Self::Origins => "/origins.js",
            Self::Broker => "/broker.js",
            Self::Recording => "/recording.js",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HostEndpoint {
    Document,
    Script(HostScript),
    Session,
    Info,
    Modules,
    Nodes,
    ModuleAccess { after: Uuid },
    Capabilities,
    Recovery,
    ModuleRecovery,
    ModuleDetail,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModuleEndpoint {
    Page {
        relative_path: String,
        query: Option<String>,
    },
    Rpc,
    SharedAsset(SharedAsset),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ScopedHttpRequest {
    CandidateProof {
        endpoint: CandidateProofEndpoint,
        body: Option<Vec<u8>>,
    },
    Host {
        endpoint: HostEndpoint,
        body: Option<Vec<u8>>,
    },
    Module {
        endpoint: ModuleEndpoint,
        body: Option<Vec<u8>>,
    },
}

#[derive(Debug)]
pub(crate) enum ScopedHttpError {
    InvalidLocalTarget,
    InvalidRequest(&'static str),
    ClientUnavailable,
    RequestBuild,
    Http(reqwest::Error),
    RedirectBlocked,
    ResponseTooLarge,
    HeaderLimit,
    InvalidResponse,
    Cancelled(DispatchCancelled),
}

impl fmt::Display for ScopedHttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLocalTarget => f.write_str("scoped local hub target is invalid"),
            Self::InvalidRequest(reason) => write!(f, "scoped request is invalid: {reason}"),
            Self::ClientUnavailable => f.write_str("scoped HTTP client is unavailable"),
            Self::RequestBuild => f.write_str("scoped HTTP request could not be built"),
            Self::Http(_) => f.write_str("scoped HTTP request failed"),
            Self::RedirectBlocked => f.write_str("scoped HTTP redirect was refused"),
            Self::ResponseTooLarge => f.write_str("scoped HTTP response exceeded its bound"),
            Self::HeaderLimit => f.write_str("scoped HTTP response headers exceeded bounds"),
            Self::InvalidResponse => f.write_str("scoped HTTP response was invalid"),
            Self::Cancelled(reason) => write!(f, "scoped HTTP request cancelled: {reason}"),
        }
    }
}

impl std::error::Error for ScopedHttpError {}

impl From<DispatchCancelled> for ScopedHttpError {
    fn from(reason: DispatchCancelled) -> Self {
        Self::Cancelled(reason)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScopedResponseHead {
    status: u16,
    headers: Vec<(String, String)>,
}

impl ScopedResponseHead {
    pub(crate) fn status(&self) -> u16 {
        self.status
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub(crate) fn headers(&self) -> &[(String, String)] {
        &self.headers
    }
}

fn skip_response_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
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
    )
}

fn capture_response_head(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> Result<ScopedResponseHead, ScopedHttpError> {
    let mut safe = Vec::new();
    let mut count = 0usize;
    let mut total = 0usize;
    for (name, value) in headers {
        count += 1;
        if count > MAX_RESPONSE_HEADERS {
            return Err(ScopedHttpError::HeaderLimit);
        }
        let name = name.as_str();
        let value = value
            .to_str()
            .map_err(|_| ScopedHttpError::InvalidResponse)?;
        let length = name.len().saturating_add(value.len());
        if length > MAX_RESPONSE_HEADER_BYTES {
            return Err(ScopedHttpError::HeaderLimit);
        }
        total = total.saturating_add(length);
        if total > MAX_RESPONSE_HEADER_TOTAL_BYTES {
            return Err(ScopedHttpError::HeaderLimit);
        }
        if !skip_response_header(name) {
            safe.push((name.to_ascii_lowercase(), value.to_owned()));
        }
    }
    Ok(ScopedResponseHead {
        status: status.as_u16(),
        headers: safe,
    })
}

pub(super) fn valid_module_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id != "local"
        && id
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphanumeric())
        && id.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
}

pub(super) fn valid_relative_module_path(path: &str) -> bool {
    if path.len() > 2048
        || path.starts_with('/')
        || path.contains(['\\', '?', '#'])
        || path
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
    {
        return false;
    }
    for segment in path.split('/') {
        if segment.is_empty() && path.is_empty() {
            continue;
        }
        if segment.is_empty() || segment == "." || segment == ".." || segment.starts_with('.') {
            return false;
        }
        let lower = segment.to_ascii_lowercase();
        if lower.contains("%2e")
            || lower.contains("%2f")
            || lower.contains("%5c")
            || lower.contains("%00")
        {
            return false;
        }
        let mut bytes = segment.bytes();
        while let Some(byte) = bytes.next() {
            if byte == b'%'
                && !matches!(
                    (bytes.next(), bytes.next()),
                    (Some(a), Some(b)) if a.is_ascii_hexdigit() && b.is_ascii_hexdigit()
                )
            {
                return false;
            }
        }
    }
    true
}

fn valid_query(query: &str) -> bool {
    !query.is_empty()
        && query.len() <= 2048
        && !query.contains(['#', '\\'])
        && !query
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
}

struct PreparedRequest {
    method: reqwest::Method,
    path_and_query: String,
    require_revision: bool,
    body: Option<Vec<u8>>,
    small_timeout: bool,
}

pub(super) struct ScopedHttpTransport {
    target: VerifiedLocalHubTarget,
    small_client: reqwest::Client,
    stream_client: reqwest::Client,
    concurrency: Arc<Semaphore>,
}

impl ScopedHttpTransport {
    pub(crate) fn new(target: VerifiedLocalHubTarget) -> Result<Self, ScopedHttpError> {
        fn client(timeout: Option<Duration>) -> Result<reqwest::Client, ScopedHttpError> {
            let mut builder = reqwest::Client::builder()
                .tls_certs_only([])
                .connect_timeout(CONNECT_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .pool_max_idle_per_host(8);
            if let Some(timeout) = timeout {
                builder = builder.timeout(timeout);
            }
            builder
                .build()
                .map_err(|_| ScopedHttpError::ClientUnavailable)
        }
        Ok(Self {
            target,
            small_client: client(Some(SMALL_REQUEST_TIMEOUT))?,
            // No total timeout on streaming responses: valid SSE may remain
            // open indefinitely. Memory is bounded per chunk at delivery.
            stream_client: client(None)?,
            concurrency: Arc::new(Semaphore::new(MAX_CONCURRENT_EXCHANGES)),
        })
    }

    pub(crate) fn target(&self) -> &VerifiedLocalHubTarget {
        &self.target
    }

    fn destination_module(permit: &mut DispatchPermit) -> Result<String, ScopedHttpError> {
        let module = permit
            .with_material(|material| match material.destination() {
                Destination::Module { id } => id.clone(),
            })
            .map_err(ScopedHttpError::Cancelled)?;
        if !valid_module_id(&module) {
            return Err(ScopedHttpError::InvalidRequest(
                "invalid destination module",
            ));
        }
        Ok(module)
    }

    fn prepared_request(
        permit: &mut DispatchPermit,
        request: ScopedHttpRequest,
    ) -> Result<PreparedRequest, ScopedHttpError> {
        let class = permit.class();
        let (method, path, require_revision, body, small_timeout) = match (class, request) {
            (
                DispatchClass::CandidateProof(permit_endpoint),
                ScopedHttpRequest::CandidateProof { endpoint, body },
            ) => {
                if permit_endpoint != endpoint {
                    return Err(ScopedHttpError::InvalidRequest(
                        "candidate endpoint mismatch",
                    ));
                }
                let method = reqwest::Method::from_bytes(endpoint.method().as_bytes())
                    .map_err(|_| ScopedHttpError::RequestBuild)?;
                let body = match endpoint {
                    CandidateProofEndpoint::ModuleRecovery => {
                        let body = body.ok_or(ScopedHttpError::InvalidRequest(
                            "proof module recovery body required",
                        ))?;
                        if body.is_empty() || body.len() > MAX_PROOF_REQUEST_BODY_BYTES {
                            return Err(ScopedHttpError::InvalidRequest(
                                "proof module recovery body bound",
                            ));
                        }
                        Some(body)
                    }
                    _ if body.is_some() => {
                        return Err(ScopedHttpError::InvalidRequest("proof body not allowed"));
                    }
                    _ => None,
                };
                (
                    method,
                    endpoint.path().to_owned(),
                    !matches!(endpoint, CandidateProofEndpoint::Session),
                    body,
                    true,
                )
            }
            (DispatchClass::ActiveHost, ScopedHttpRequest::Host { endpoint, body }) => {
                let module = match endpoint {
                    HostEndpoint::ModuleDetail => Some(Self::destination_module(permit)?),
                    _ => None,
                };
                let (method, path, require_revision, require_body, small) = match endpoint {
                    HostEndpoint::Document => {
                        (reqwest::Method::GET, "/".into(), false, false, false)
                    }
                    HostEndpoint::Script(script) => (
                        reqwest::Method::GET,
                        script.path().into(),
                        false,
                        false,
                        false,
                    ),
                    HostEndpoint::Session => (
                        reqwest::Method::GET,
                        "/__orqella/session".into(),
                        false,
                        false,
                        true,
                    ),
                    HostEndpoint::Info => (
                        reqwest::Method::GET,
                        "/api/v1/info".into(),
                        true,
                        false,
                        true,
                    ),
                    HostEndpoint::Modules => (
                        reqwest::Method::GET,
                        "/api/v1/nodes/local/modules".into(),
                        true,
                        false,
                        true,
                    ),
                    HostEndpoint::Nodes => (
                        reqwest::Method::GET,
                        "/api/v1/nodes".into(),
                        true,
                        false,
                        true,
                    ),
                    HostEndpoint::ModuleAccess { after } => (
                        reqwest::Method::GET,
                        format!("/api/v1/nodes/local/module-access?after={after}"),
                        true,
                        false,
                        true,
                    ),
                    HostEndpoint::Capabilities => (
                        reqwest::Method::GET,
                        "/api/v1/nodes/local/capabilities".into(),
                        true,
                        false,
                        true,
                    ),
                    HostEndpoint::Recovery => (
                        reqwest::Method::GET,
                        "/api/v1/views/recovery".into(),
                        true,
                        false,
                        true,
                    ),
                    HostEndpoint::ModuleRecovery => (
                        reqwest::Method::POST,
                        "/api/v1/views/module/recovery".into(),
                        true,
                        true,
                        true,
                    ),
                    HostEndpoint::ModuleDetail => (
                        reqwest::Method::GET,
                        format!("/api/v1/modules/{}", module.expect("module detail id")),
                        true,
                        false,
                        true,
                    ),
                };
                let body = if require_body {
                    let body = body.ok_or(ScopedHttpError::InvalidRequest(
                        "host module recovery body required",
                    ))?;
                    if body.is_empty() || body.len() > MAX_PROOF_REQUEST_BODY_BYTES {
                        return Err(ScopedHttpError::InvalidRequest("host request body bound"));
                    }
                    Some(body)
                } else if body.is_some() {
                    return Err(ScopedHttpError::InvalidRequest("host body not allowed"));
                } else {
                    None
                };
                (method, path, require_revision, body, small)
            }
            (DispatchClass::ActiveModule, ScopedHttpRequest::Module { endpoint, body }) => {
                let module = Self::destination_module(permit)?;
                match endpoint {
                    ModuleEndpoint::Page {
                        relative_path,
                        query,
                    } => {
                        if body.is_some()
                            || !valid_relative_module_path(&relative_path)
                            || matches!(relative_path.as_str(), "settings" | "overview")
                            || relative_path == "ws"
                            || relative_path.starts_with("ws/")
                        {
                            return Err(ScopedHttpError::InvalidRequest("module page path/body"));
                        }
                        let suffix = if relative_path.is_empty() {
                            String::new()
                        } else {
                            relative_path
                        };
                        let mut path = format!("/m/{module}/{suffix}");
                        if let Some(query) = query {
                            if !valid_query(&query) {
                                return Err(ScopedHttpError::InvalidRequest("module page query"));
                            }
                            path.push('?');
                            path.push_str(&query);
                        }
                        (reqwest::Method::GET, path, false, None, false)
                    }
                    ModuleEndpoint::Rpc => {
                        let body = body
                            .ok_or(ScopedHttpError::InvalidRequest("module rpc body required"))?;
                        if body.is_empty() || body.len() > MAX_REQUEST_BODY_BYTES {
                            return Err(ScopedHttpError::InvalidRequest("module rpc body bound"));
                        }
                        (
                            reqwest::Method::POST,
                            format!("/api/v1/nodes/local/modules/{module}/rpc"),
                            true,
                            Some(body),
                            false,
                        )
                    }
                    ModuleEndpoint::SharedAsset(asset) => {
                        if body.is_some() {
                            return Err(ScopedHttpError::InvalidRequest("shared asset body"));
                        }
                        (
                            reqwest::Method::GET,
                            asset.path().to_owned(),
                            false,
                            None,
                            false,
                        )
                    }
                }
            }
            _ => {
                return Err(ScopedHttpError::InvalidRequest(
                    "request class does not match permit",
                ));
            }
        };
        if !small_timeout && method == reqwest::Method::POST && body.is_none() {
            return Err(ScopedHttpError::InvalidRequest("missing request body"));
        }
        Ok(PreparedRequest {
            method,
            path_and_query: path,
            require_revision,
            body,
            small_timeout,
        })
    }

    pub(crate) async fn send(
        &self,
        permit: DispatchPermit,
        request: ScopedHttpRequest,
    ) -> Result<ScopedHttpExchange, ScopedHttpError> {
        self.send_with_fence(permit, request, None).await
    }

    pub(super) async fn send_with_fence(
        &self,
        mut permit: DispatchPermit,
        request: ScopedHttpRequest,
        connection_fence: Option<Arc<dyn ConnectionFence>>,
    ) -> Result<ScopedHttpExchange, ScopedHttpError> {
        let prepared = Self::prepared_request(&mut permit, request)?;
        let mut connection_rx = subscribe_connection(connection_fence.as_ref());
        let acquired = loop {
            mark_connection_seen(&mut connection_rx);
            sync_connection(connection_fence.as_ref());
            if let Err(reason) = permit.check_alive() {
                return Err(ScopedHttpError::Cancelled(reason));
            }
            let semaphore = self.concurrency.clone();
            tokio::select! {
                biased;
                reason = permit.wait_cancelled() => {
                    return Err(ScopedHttpError::Cancelled(reason));
                }
                _ = wait_connection_change(&mut connection_rx) => {
                    sync_connection(connection_fence.as_ref());
                    continue;
                }
                permit_sem = semaphore.acquire_owned() => {
                    break permit_sem.map_err(|_| ScopedHttpError::ClientUnavailable)?;
                }
            }
        };
        // Revalidate after the semaphore await before any native send.
        sync_connection(connection_fence.as_ref());
        if let Err(reason) = permit.check_alive() {
            return Err(ScopedHttpError::Cancelled(reason));
        }
        let url = self.target.url_for(&prepared.path_and_query)?;
        let client = if prepared.small_timeout {
            &self.small_client
        } else {
            &self.stream_client
        };
        let mut builder = permit
            .with_material(|material: &NativeLeaseMaterial| {
                material.with_native_headers(|page_host, cookie_pair| {
                    let mut builder = client
                        .request(prepared.method.clone(), url.clone())
                        .header("x-orqella", "1")
                        .header("x-orqella-page-host", page_host)
                        .header("cookie", cookie_pair);
                    if prepared.require_revision {
                        builder = builder
                            .header("x-orqella-session-revision", material.session_revision());
                    }
                    builder
                })
            })
            .map_err(ScopedHttpError::Cancelled)?;
        if prepared.body.is_some() {
            builder = builder.header("content-type", "application/json");
        }
        if let Some(body) = prepared.body {
            builder = builder.body(body);
        }
        let request = builder.build().map_err(|_| ScopedHttpError::RequestBuild)?;
        sync_connection(connection_fence.as_ref());
        permit
            .before_native_send()
            .map_err(ScopedHttpError::Cancelled)?;
        let send = client.execute(request);
        tokio::pin!(send);
        let response = loop {
            mark_connection_seen(&mut connection_rx);
            sync_connection(connection_fence.as_ref());
            if let Err(reason) = permit.check_alive() {
                return Err(ScopedHttpError::Cancelled(reason));
            }
            tokio::select! {
                biased;
                reason = permit.wait_cancelled() => {
                    return Err(ScopedHttpError::Cancelled(reason));
                }
                _ = wait_connection_change(&mut connection_rx) => {
                    sync_connection(connection_fence.as_ref());
                    continue;
                }
                response = &mut send => break response.map_err(ScopedHttpError::Http)?,
            }
        };
        // Revalidate after the header await before delivering any response.
        sync_connection(connection_fence.as_ref());
        if let Err(reason) = permit.before_response_delivery() {
            drop(response);
            return Err(ScopedHttpError::Cancelled(reason));
        }
        if response.status().is_redirection() {
            return Err(ScopedHttpError::RedirectBlocked);
        }
        let head = capture_response_head(response.status(), response.headers())?;
        sync_connection(connection_fence.as_ref());
        if let Err(reason) = permit.before_response_delivery() {
            drop(response);
            return Err(ScopedHttpError::Cancelled(reason));
        }
        Ok(ScopedHttpExchange {
            permit,
            response: Some(response),
            head,
            connection_fence,
            _concurrency: acquired,
        })
    }
}

pub(crate) struct ScopedHttpExchange {
    permit: DispatchPermit,
    response: Option<reqwest::Response>,
    head: ScopedResponseHead,
    connection_fence: Option<Arc<dyn ConnectionFence>>,
    _concurrency: tokio::sync::OwnedSemaphorePermit,
}

impl fmt::Debug for ScopedHttpExchange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopedHttpExchange")
            .field("permit", &self.permit)
            .field("head", &self.head)
            .finish()
    }
}

impl ScopedHttpExchange {
    fn sync_connection_fence(&self) {
        sync_connection(self.connection_fence.as_ref());
    }

    pub(super) fn head(&mut self) -> Result<&ScopedResponseHead, ScopedHttpError> {
        self.sync_connection_fence();
        if let Err(reason) = self.permit.before_response_delivery() {
            self.response.take();
            return Err(ScopedHttpError::Cancelled(reason));
        }
        Ok(&self.head)
    }

    pub(super) fn window_intent(&self) -> WindowIntentId {
        self.permit.window_intent()
    }

    pub(super) async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, ScopedHttpError> {
        self.sync_connection_fence();
        if let Err(reason) = self.permit.before_response_delivery() {
            self.response.take();
            return Err(ScopedHttpError::Cancelled(reason));
        }
        let Self {
            permit,
            response,
            connection_fence,
            ..
        } = self;
        let result = {
            let Some(response) = response.as_mut() else {
                return Ok(None);
            };
            let mut connection_rx = subscribe_connection(connection_fence.as_ref());
            let chunk = response.chunk();
            tokio::pin!(chunk);
            loop {
                mark_connection_seen(&mut connection_rx);
                sync_connection(connection_fence.as_ref());
                if let Err(reason) = permit.check_alive() {
                    break Err(ScopedHttpError::Cancelled(reason));
                }
                tokio::select! {
                    biased;
                    reason = permit.wait_cancelled() => {
                        break Err(ScopedHttpError::Cancelled(reason));
                    }
                    _ = wait_connection_change(&mut connection_rx) => {
                        sync_connection(connection_fence.as_ref());
                        continue;
                    }
                    chunk = &mut chunk => {
                        break chunk.map_err(ScopedHttpError::Http);
                    }
                }
            }
        };
        let bytes = match result {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                response.take();
                return Ok(None);
            }
            Err(error) => {
                response.take();
                return Err(error);
            }
        };
        // Revalidate after the body await before delivering the chunk.
        sync_connection(connection_fence.as_ref());
        if bytes.len() > MAX_RESPONSE_CHUNK_BYTES {
            response.take();
            return Err(ScopedHttpError::ResponseTooLarge);
        }
        if let Err(reason) = permit.before_response_delivery() {
            response.take();
            return Err(ScopedHttpError::Cancelled(reason));
        }
        Ok(Some(bytes.to_vec()))
    }

    pub(super) async fn collect_bounded(
        mut self,
        max_bytes: usize,
    ) -> Result<(ScopedResponseHead, Vec<u8>), ScopedHttpError> {
        let head = self.head()?.clone();
        let mut body = Vec::new();
        while let Some(chunk) = self.next_chunk().await? {
            if body.len().saturating_add(chunk.len()) > max_bytes {
                return Err(ScopedHttpError::ResponseTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok((head, body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval_coordinator::WindowIntentId;
    use crate::approval_coordinator::tests::HostLeaseAuthorityFixture;
    use crate::scoped_host::dispatch::DispatchRequest;
    use crate::scoped_host::{
        HostCasConfirmation, HostCasOutcome, LeaseUse, ScopedHostRegistry, WindowBinding,
    };
    use axum::Router;
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
    use axum::response::{IntoResponse, Response};
    use futures_util::stream;
    use std::sync::Mutex as StdMutex;
    use std::time::Instant;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc as tokio_mpsc;
    use tokio::task::JoinHandle;

    #[derive(Clone, Debug)]
    struct RecordedCall {
        method: String,
        path_and_query: String,
        cookie: Option<String>,
        page_host: Option<String>,
        marker: Option<String>,
        revision: Option<String>,
        authorization: Option<String>,
        bootstrap: Option<String>,
        content_type: Option<String>,
        body: Vec<u8>,
    }

    type StreamSender = tokio_mpsc::Sender<Result<Vec<u8>, std::io::Error>>;

    #[derive(Default)]
    struct TestState {
        calls: StdMutex<Vec<RecordedCall>>,
        stream_sender: StdMutex<Option<StreamSender>>,
    }

    struct LoopbackServer {
        base: String,
        state: Arc<TestState>,
        handle: Option<JoinHandle<()>>,
    }

    impl LoopbackServer {
        async fn start() -> Self {
            let state = Arc::new(TestState::default());
            let app = Router::new().fallback(handler).with_state(state.clone());
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let handle = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            Self {
                base: format!("http://{address}"),
                state,
                handle: Some(handle),
            }
        }

        fn calls(&self) -> Vec<RecordedCall> {
            self.state.calls.lock().unwrap().clone()
        }

        fn stream_sender(&self) -> Option<StreamSender> {
            self.state.stream_sender.lock().unwrap().clone()
        }

        async fn stop(mut self) {
            if let Some(handle) = self.handle.take() {
                handle.abort();
                let _ = handle.await;
            }
        }
    }

    async fn handler(State(state): State<Arc<TestState>>, request: Request<Body>) -> Response {
        let method = request.method().as_str().to_owned();
        let path_and_query = request
            .uri()
            .path_and_query()
            .map(|value| value.as_str().to_owned())
            .unwrap_or_else(|| "/".into());
        let headers = request.headers().clone();
        let body = axum::body::to_bytes(request.into_body(), 16 * 1024)
            .await
            .unwrap_or_default()
            .to_vec();
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        state.calls.lock().unwrap().push(RecordedCall {
            method: method.clone(),
            path_and_query: path_and_query.clone(),
            cookie: header("cookie"),
            page_host: header("x-orqella-page-host"),
            marker: header("x-orqella"),
            revision: header("x-orqella-session-revision"),
            authorization: header("authorization"),
            bootstrap: header("x-orqella-bootstrap"),
            content_type: header("content-type"),
            body,
        });
        match path_and_query.as_str() {
            "/m/notes/" | "/m/notes/?x=1" => (StatusCode::OK, "<p>module</p>").into_response(),
            "/api/v1/info" => (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                "{\"config\":{\"machine_id\":\"studio\"}}",
            )
                .into_response(),
            "/api/v1/views/module/recovery" if method == "POST" => (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                "{\"owner\":\"verified\"}",
            )
                .into_response(),
            path if path.starts_with("/api/v1/nodes/local/module-access?after=") => (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                "{\"revision\":\"22222222-2222-4222-8222-222222222222\"}",
            )
                .into_response(),
            "/m/notes/redirect" => {
                let mut response = StatusCode::FOUND.into_response();
                response.headers_mut().insert(
                    header::LOCATION,
                    HeaderValue::from_static("http://127.0.0.1:9/other"),
                );
                response
            }
            "/m/notes/headers" => Response::builder()
                .status(200)
                .header("set-cookie", "orqella_app_access=leaked; Path=/")
                .header("clear-site-data", "\"cache\"")
                .header("x-safe-test", "visible")
                .body(Body::from("ok"))
                .unwrap(),
            "/m/notes/large" => Body::from(vec![b'x'; 2048]).into_response(),
            "/m/notes/stream" => {
                let (tx, rx) = tokio_mpsc::channel::<Result<Vec<u8>, std::io::Error>>(4);
                if tx.send(Ok(b"event: one\n\n".to_vec())).await.is_err() {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                *state.stream_sender.lock().unwrap() = Some(tx);
                let body = Body::from_stream(stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|item| (item, rx))
                }));
                Response::builder()
                    .status(200)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(body)
                    .unwrap()
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }

    fn transport_for(server: &LoopbackServer) -> ScopedHttpTransport {
        let target = VerifiedLocalHubTarget::from_coordinator_base(&server.base).unwrap();
        ScopedHttpTransport::new(target).unwrap()
    }

    fn confirmation(attempt: &crate::scoped_host::CandidateAttempt) -> HostCasConfirmation {
        HostCasConfirmation {
            window_intent: attempt.window_intent,
            attempt_generation: attempt.attempt_generation,
            session_revision: attempt.session_revision.clone(),
            purge_scope: attempt.purge_scope.clone(),
            outcome: HostCasOutcome::Authorized,
        }
    }

    struct ExpectedMaterial {
        page_host: String,
        cookie: String,
        revision: String,
    }

    async fn activate_window(
        fixture: &Arc<HostLeaseAuthorityFixture>,
        registry: &ScopedHostRegistry,
        action: Uuid,
        intent: WindowIntentId,
    ) -> ExpectedMaterial {
        let lease = fixture.lease_for(action, intent).await;
        let expected = ExpectedMaterial {
            page_host: lease.page_host().to_owned(),
            cookie: lease.native_page_cookie().to_owned(),
            revision: lease.session_revision().to_owned(),
        };
        let binding = WindowBinding::from_lease(&lease);
        registry.open_window(intent, binding).unwrap();
        let attempt = registry
            .prepare_candidate(fixture.as_ref(), intent, lease)
            .await
            .unwrap();
        registry.mark_host_ready(intent).unwrap();
        registry
            .activate_initial(fixture.as_ref(), intent, confirmation(&attempt))
            .await
            .unwrap();
        expected
    }

    async fn module_permit(
        fixture: &Arc<HostLeaseAuthorityFixture>,
        registry: &ScopedHostRegistry,
        intent: WindowIntentId,
        revision: Option<&str>,
    ) -> DispatchPermit {
        let auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
            .await
            .unwrap();
        registry
            .begin_dispatch(
                fixture.as_ref(),
                &auth,
                DispatchRequest::active_module(revision),
            )
            .await
            .unwrap()
    }

    async fn host_permit(
        fixture: &Arc<HostLeaseAuthorityFixture>,
        registry: &ScopedHostRegistry,
        intent: WindowIntentId,
    ) -> DispatchPermit {
        let auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Host)
            .await
            .unwrap();
        registry
            .begin_dispatch(fixture.as_ref(), &auth, DispatchRequest::active_host(None))
            .await
            .unwrap()
    }

    fn assert_material_matches(
        call: &RecordedCall,
        expected: &ExpectedMaterial,
        expect_revision: bool,
    ) {
        assert_eq!(call.marker.as_deref(), Some("1"));
        assert_eq!(call.page_host.as_deref(), Some(expected.page_host.as_str()));
        assert_eq!(call.cookie.as_deref(), Some(expected.cookie.as_str()));
        assert_eq!(
            call.revision.as_deref(),
            expect_revision.then_some(expected.revision.as_str())
        );
        assert!(call.authorization.is_none());
        assert!(call.bootstrap.is_none());
        assert!(
            !call
                .cookie
                .as_deref()
                .unwrap_or_default()
                .contains("orqella_session")
        );
    }

    #[test]
    fn fixed_local_target_accepts_only_loopback_http_origins() {
        assert_eq!(
            VerifiedLocalHubTarget::from_coordinator_base("http://127.0.0.1:9477")
                .unwrap()
                .origin(),
            "http://127.0.0.1:9477"
        );
        assert_eq!(
            VerifiedLocalHubTarget::from_coordinator_base("http://[::1]:9477/")
                .unwrap()
                .origin(),
            "http://[::1]:9477"
        );
        for bad in [
            "https://127.0.0.1:9477",
            "http://example.com:9477",
            "http://localhost.evil.test:9477",
            "http://user:pass@127.0.0.1:9477",
            "http://127.0.0.1:9477/prefix",
            "http://127.0.0.1:9477?x=1",
            "http://127.0.0.1:9477#fragment",
            "not-a-url",
        ] {
            assert!(matches!(
                VerifiedLocalHubTarget::from_coordinator_base(bad),
                Err(ScopedHttpError::InvalidLocalTarget)
            ));
        }
        let target =
            VerifiedLocalHubTarget::from_coordinator_base("http://127.0.0.1:9477").unwrap();
        for bad in ["", "relative", "//evil.test/x", "/x\\y", "/x#frag", "/x\n"] {
            assert!(matches!(
                target.url_for(bad),
                Err(ScopedHttpError::InvalidRequest(_))
            ));
        }
    }

    #[tokio::test]
    async fn active_module_request_uses_only_sealed_material_and_verified_path_mapping() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let registry = ScopedHostRegistry::new();
        let expected = activate_window(&fixture, &registry, action, intent).await;
        let server = LoopbackServer::start().await;
        let transport = transport_for(&server);

        let permit = module_permit(&fixture, &registry, intent, None).await;
        let exchange = transport
            .send(
                permit,
                ScopedHttpRequest::Module {
                    endpoint: ModuleEndpoint::Page {
                        relative_path: String::new(),
                        query: Some("x=1".into()),
                    },
                    body: None,
                },
            )
            .await
            .unwrap();
        let (head, body) = exchange.collect_bounded(4096).await.unwrap();
        assert_eq!(head.status(), 200);
        assert_eq!(body, b"<p>module</p>");
        let calls = server.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].method, "GET");
        assert_eq!(calls[0].path_and_query, "/m/notes/?x=1");
        assert!(calls[0].content_type.is_none());
        assert_material_matches(&calls[0], &expected, false);

        // Path/body allowlist rejects traversal, settings/overview and
        // mismatched request classes before any network request.
        for (relative_path, query) in [
            ("settings", None),
            ("overview", None),
            ("../secret", None),
            ("%2e%2e/secret", None),
            ("dir//file", None),
            ("a b", None),
            ("ws/socket", None),
        ] {
            let permit = module_permit(&fixture, &registry, intent, None).await;
            assert!(matches!(
                transport
                    .send(
                        permit,
                        ScopedHttpRequest::Module {
                            endpoint: ModuleEndpoint::Page {
                                relative_path: relative_path.into(),
                                query: query.map(str::to_owned),
                            },
                            body: None,
                        }
                    )
                    .await,
                Err(ScopedHttpError::InvalidRequest(_))
            ));
        }
        let permit = module_permit(&fixture, &registry, intent, None).await;
        assert!(matches!(
            transport
                .send(
                    permit,
                    ScopedHttpRequest::Module {
                        endpoint: ModuleEndpoint::Page {
                            relative_path: String::new(),
                            query: None,
                        },
                        body: Some(b"{}".to_vec()),
                    }
                )
                .await,
            Err(ScopedHttpError::InvalidRequest(_))
        ));
        assert_eq!(server.calls().len(), 1);
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn candidate_proof_transport_enforces_endpoint_revision_and_body_allowlist() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let expected = ExpectedMaterial {
            page_host: lease.page_host().to_owned(),
            cookie: lease.native_page_cookie().to_owned(),
            revision: lease.session_revision().to_owned(),
        };
        let binding = WindowBinding::from_lease(&lease);
        let registry = ScopedHostRegistry::new();
        registry.open_window(intent, binding.clone()).unwrap();
        registry
            .prepare_candidate(fixture.as_ref(), intent, lease)
            .await
            .unwrap();
        let server = LoopbackServer::start().await;
        let transport = transport_for(&server);
        let candidate_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Host)
            .await
            .unwrap();

        let permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &candidate_auth,
                DispatchRequest::candidate_proof(
                    CandidateProofEndpoint::Info,
                    Some(expected.revision.as_str()),
                ),
            )
            .await
            .unwrap();
        let exchange = transport
            .send(
                permit,
                ScopedHttpRequest::CandidateProof {
                    endpoint: CandidateProofEndpoint::Info,
                    body: None,
                },
            )
            .await
            .unwrap();
        let (head, body) = exchange.collect_bounded(4096).await.unwrap();
        assert_eq!(head.status(), 200);
        assert_eq!(body, b"{\"config\":{\"machine_id\":\"studio\"}}");
        let calls = server.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].path_and_query, "/api/v1/info");
        assert_material_matches(&calls[0], &expected, true);

        // Endpoint mismatches, wrong classes, bodies on GET proof endpoints,
        // and oversized proof POST bodies fail before any request.
        let permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &candidate_auth,
                DispatchRequest::candidate_proof(
                    CandidateProofEndpoint::Info,
                    Some(expected.revision.as_str()),
                ),
            )
            .await
            .unwrap();
        assert!(matches!(
            transport
                .send(
                    permit,
                    ScopedHttpRequest::CandidateProof {
                        endpoint: CandidateProofEndpoint::Session,
                        body: None,
                    }
                )
                .await,
            Err(ScopedHttpError::InvalidRequest(_))
        ));
        let permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &candidate_auth,
                DispatchRequest::candidate_proof(
                    CandidateProofEndpoint::Info,
                    Some(expected.revision.as_str()),
                ),
            )
            .await
            .unwrap();
        assert!(matches!(
            transport
                .send(
                    permit,
                    ScopedHttpRequest::Module {
                        endpoint: ModuleEndpoint::SharedAsset(SharedAsset::ThemeCss),
                        body: None,
                    }
                )
                .await,
            Err(ScopedHttpError::InvalidRequest(_))
        ));
        let permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &candidate_auth,
                DispatchRequest::candidate_proof(
                    CandidateProofEndpoint::ModuleRecovery,
                    Some(expected.revision.as_str()),
                ),
            )
            .await
            .unwrap();
        assert!(matches!(
            transport
                .send(
                    permit,
                    ScopedHttpRequest::CandidateProof {
                        endpoint: CandidateProofEndpoint::ModuleRecovery,
                        body: None,
                    }
                )
                .await,
            Err(ScopedHttpError::InvalidRequest(_))
        ));
        let permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &candidate_auth,
                DispatchRequest::candidate_proof(
                    CandidateProofEndpoint::ModuleRecovery,
                    Some(expected.revision.as_str()),
                ),
            )
            .await
            .unwrap();
        assert!(matches!(
            transport
                .send(
                    permit,
                    ScopedHttpRequest::CandidateProof {
                        endpoint: CandidateProofEndpoint::ModuleRecovery,
                        body: Some(vec![b'x'; MAX_PROOF_REQUEST_BODY_BYTES + 1]),
                    }
                )
                .await,
            Err(ScopedHttpError::InvalidRequest(_))
        ));
        assert_eq!(server.calls().len(), 1);

        let permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &candidate_auth,
                DispatchRequest::candidate_proof(
                    CandidateProofEndpoint::ModuleRecovery,
                    Some(expected.revision.as_str()),
                ),
            )
            .await
            .unwrap();
        let exchange = transport
            .send(
                permit,
                ScopedHttpRequest::CandidateProof {
                    endpoint: CandidateProofEndpoint::ModuleRecovery,
                    body: Some(b"{}".to_vec()),
                },
            )
            .await
            .unwrap();
        let (head, body) = exchange.collect_bounded(4096).await.unwrap();
        assert_eq!(head.status(), 200);
        assert_eq!(body, b"{\"owner\":\"verified\"}");
        let calls = server.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].method, "POST");
        assert_eq!(calls[1].path_and_query, "/api/v1/views/module/recovery");
        assert_eq!(calls[1].content_type.as_deref(), Some("application/json"));
        assert_eq!(calls[1].body, b"{}");
        assert_material_matches(&calls[1], &expected, true);
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn redirect_headers_unknown_credentials_and_response_limits_are_refused() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let registry = ScopedHostRegistry::new();
        let expected = activate_window(&fixture, &registry, action, intent).await;
        let server = LoopbackServer::start().await;
        let transport = transport_for(&server);

        // Redirect is refused without following to Location or retrying.
        let permit = module_permit(&fixture, &registry, intent, None).await;
        let result = transport
            .send(
                permit,
                ScopedHttpRequest::Module {
                    endpoint: ModuleEndpoint::Page {
                        relative_path: "redirect".into(),
                        query: None,
                    },
                    body: None,
                },
            )
            .await;
        assert!(matches!(result, Err(ScopedHttpError::RedirectBlocked)));
        assert!(result.unwrap_err().to_string().contains("redirect"));
        let calls = server.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].path_and_query, "/m/notes/redirect");
        assert_material_matches(&calls[0], &expected, false);

        // Daemon Set-Cookie/Clear-Site-Data are stripped from delivered heads.
        let permit = module_permit(&fixture, &registry, intent, None).await;
        let mut exchange = transport
            .send(
                permit,
                ScopedHttpRequest::Module {
                    endpoint: ModuleEndpoint::Page {
                        relative_path: "headers".into(),
                        query: None,
                    },
                    body: None,
                },
            )
            .await
            .unwrap();
        let head = exchange.head().unwrap();
        assert_eq!(head.status(), 200);
        assert_eq!(head.header("x-safe-test"), Some("visible"));
        assert!(head.header("set-cookie").is_none());
        assert!(head.header("clear-site-data").is_none());
        assert!(
            head.headers()
                .iter()
                .all(|(name, _)| name != "set-cookie" && name != "clear-site-data")
        );
        let (_, body) = exchange.collect_bounded(16).await.unwrap();
        assert_eq!(body, b"ok");

        // Response total bound is enforced while reading chunks.
        let permit = module_permit(&fixture, &registry, intent, None).await;
        let exchange = transport
            .send(
                permit,
                ScopedHttpRequest::Module {
                    endpoint: ModuleEndpoint::Page {
                        relative_path: "large".into(),
                        query: None,
                    },
                    body: None,
                },
            )
            .await
            .unwrap();
        let result = exchange.collect_bounded(32).await;
        assert!(matches!(result, Err(ScopedHttpError::ResponseTooLarge)));

        // Response head capture enforces header count and byte bounds.
        let mut many = HeaderMap::new();
        for index in 0..=MAX_RESPONSE_HEADERS {
            many.insert(
                format!("x-test-{index}")
                    .parse::<reqwest::header::HeaderName>()
                    .unwrap(),
                HeaderValue::from_static("v"),
            );
        }
        assert!(matches!(
            capture_response_head(StatusCode::OK, &many),
            Err(ScopedHttpError::HeaderLimit)
        ));
        let mut huge = HeaderMap::new();
        huge.insert(
            reqwest::header::HeaderName::from_static("x-huge"),
            HeaderValue::from_str(&"v".repeat(MAX_RESPONSE_HEADER_BYTES + 1)).unwrap(),
        );
        assert!(matches!(
            capture_response_head(StatusCode::OK, &huge),
            Err(ScopedHttpError::HeaderLimit)
        ));
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn module_access_endpoint_requires_after_uuid_and_sends_exact_query_and_revision() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let registry = ScopedHostRegistry::new();
        let expected = activate_window(&fixture, &registry, action, intent).await;
        let server = LoopbackServer::start().await;
        let transport = transport_for(&server);
        let after = Uuid::new_v4();
        let permit = host_permit(&fixture, &registry, intent).await;
        let exchange = transport
            .send(
                permit,
                ScopedHttpRequest::Host {
                    endpoint: HostEndpoint::ModuleAccess { after },
                    body: None,
                },
            )
            .await
            .unwrap();
        let (head, body) = exchange.collect_bounded(4096).await.unwrap();
        assert_eq!(head.status(), 200);
        assert!(body.windows(8).any(|window| window == b"revision"));
        let calls = server.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].path_and_query,
            format!("/api/v1/nodes/local/module-access?after={after}")
        );
        assert_material_matches(&calls[0], &expected, true);
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn pre_send_fence_prevents_http_dispatch_and_no_retry_happens() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let registry = ScopedHostRegistry::new();
        let _ = activate_window(&fixture, &registry, action, intent).await;
        let server = LoopbackServer::start().await;
        let transport = transport_for(&server);
        let permit = host_permit(&fixture, &registry, intent).await;
        registry.fence_forget_action(action);
        let result = transport
            .send(
                permit,
                ScopedHttpRequest::Host {
                    endpoint: HostEndpoint::Session,
                    body: None,
                },
            )
            .await;
        assert!(matches!(
            result,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Fenced))
        ));
        assert!(server.calls().is_empty());
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn midstream_fence_cancels_delivery_and_drops_response_without_replay() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let registry = ScopedHostRegistry::new();
        let _ = activate_window(&fixture, &registry, action, intent).await;
        let server = LoopbackServer::start().await;
        let transport = transport_for(&server);
        let permit = module_permit(&fixture, &registry, intent, None).await;
        let mut exchange = transport
            .send(
                permit,
                ScopedHttpRequest::Module {
                    endpoint: ModuleEndpoint::Page {
                        relative_path: "stream".into(),
                        query: None,
                    },
                    body: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(exchange.head().unwrap().status(), 200);
        assert_eq!(
            exchange.next_chunk().await.unwrap().as_deref(),
            Some(b"event: one\n\n".as_slice())
        );
        let stream_sender = server.stream_sender().expect("stream sender");
        registry.suspend_window(intent).unwrap();
        assert!(matches!(
            exchange.next_chunk().await,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Fenced))
        ));
        // The response was dropped on cancellation. Even if the server has a
        // queued late chunk, it cannot be delivered, buffered, or replayed.
        assert!(exchange.response.is_none());
        let _ = stream_sender.send(Ok(b"event: late\n\n".to_vec())).await;
        assert!(matches!(
            exchange.next_chunk().await,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Fenced))
        ));
        assert_eq!(server.calls().len(), 1);
        drop(exchange);
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn expiry_cancels_stream_delivery_without_snapshot_and_cleans_up() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let clock = Arc::new(StdMutex::new(Instant::now()));
        let clock_for_registry = clock.clone();
        let registry = Arc::new(ScopedHostRegistry::with_clock(move || {
            *clock_for_registry.lock().unwrap()
        }));
        let _ = activate_window(&fixture, &registry, action, intent).await;
        let expires_at = registry
            .window_snapshot(intent)
            .unwrap()
            .active
            .unwrap()
            .lease_expires_at;
        let server = LoopbackServer::start().await;
        let transport = transport_for(&server);
        let permit = module_permit(&fixture, &registry, intent, None).await;
        let mut exchange = transport
            .send(
                permit,
                ScopedHttpRequest::Module {
                    endpoint: ModuleEndpoint::Page {
                        relative_path: "stream".into(),
                        query: None,
                    },
                    body: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            exchange.next_chunk().await.unwrap().as_deref(),
            Some(b"event: one\n\n".as_slice())
        );
        let stream_sender = server.stream_sender().expect("stream sender");
        *clock.lock().unwrap() = expires_at + Duration::from_secs(1);
        assert!(matches!(
            exchange.next_chunk().await,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Expired))
        ));
        assert!(exchange.response.is_none());
        let _ = stream_sender.send(Ok(b"event: late\n\n".to_vec())).await;
        assert!(matches!(
            exchange.next_chunk().await,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Expired))
        ));
        drop(exchange);
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        assert_eq!(
            registry.window_snapshot(intent).unwrap().state,
            crate::scoped_host::WindowState::Paused
        );
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn candidate_barrier_cancels_active_stream_and_candidate_cannot_issue_module_io() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let registry = ScopedHostRegistry::new();
        let _ = activate_window(&fixture, &registry, action, intent).await;
        let server = LoopbackServer::start().await;
        let transport = transport_for(&server);
        let permit = module_permit(&fixture, &registry, intent, None).await;
        let mut exchange = transport
            .send(
                permit,
                ScopedHttpRequest::Module {
                    endpoint: ModuleEndpoint::Page {
                        relative_path: "stream".into(),
                        query: None,
                    },
                    body: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            exchange.next_chunk().await.unwrap().as_deref(),
            Some(b"event: one\n\n".as_slice())
        );
        let renewal = fixture.lease_for(action, intent).await;
        let candidate = registry
            .prepare_candidate(fixture.as_ref(), intent, renewal)
            .await
            .unwrap();
        assert!(matches!(
            exchange.next_chunk().await,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Fenced))
        ));
        let stream_sender = server.stream_sender().expect("stream sender");
        assert!(exchange.response.is_none());
        let _ = stream_sender.send(Ok(b"event: late\n\n".to_vec())).await;
        assert!(matches!(
            exchange.next_chunk().await,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Fenced))
        ));
        drop(exchange);
        let candidate_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Host)
            .await
            .unwrap();
        let permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &candidate_auth,
                DispatchRequest::candidate_proof(
                    CandidateProofEndpoint::Info,
                    Some(candidate.session_revision.as_str()),
                ),
            )
            .await
            .unwrap();
        assert!(matches!(
            transport
                .send(
                    permit,
                    ScopedHttpRequest::Module {
                        endpoint: ModuleEndpoint::SharedAsset(SharedAsset::ThemeCss),
                        body: None,
                    }
                )
                .await,
            Err(ScopedHttpError::InvalidRequest(_))
        ));
        assert_eq!(server.calls().len(), 1);
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;
    }
}
