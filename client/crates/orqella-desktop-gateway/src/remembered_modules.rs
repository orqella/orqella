//! Distinct native remembered-module management contract.
//!
//! This endpoint is available only on the trusted shell listener with the
//! per-run native token, current Home session ownership/revision, and the
//! injected Desktop handler. It never forwards app-view or remembered-module
//! work to the forwarded-app `openApp`/`focusApp` machinery.
use super::*;
use axum::extract::rejection::JsonRejection;
use axum::http::header::ACCEPT_ENCODING;
use serde::Serialize;
use std::future::Future;
use std::pin::Pin;

pub(super) const MAX_REQUEST_BYTES: usize = 16 * 1024;
const MAX_HOME_CONTEXT_BYTES: usize = 1024;
const MAX_GUARD_RESPONSE_BYTES: usize = 16 * 1024;
const HOME_GUARD_TIMEOUT: Duration = Duration::from_secs(4);

/// Opaque comparison context supplied by the trusted shell adapter after
/// reading the authenticated Home session and machine info. It contains no
/// cookie, credential, receipt or URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RememberedHomeContext {
    pub machine: String,
    pub session_revision: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RememberedModuleCommand {
    Availability,
    List,
    Status {
        action: Uuid,
    },
    Review {
        module: String,
        label: Option<String>,
    },
    Confirm {
        action: Uuid,
    },
    Reconcile {
        action: Uuid,
    },
    Cancel {
        action: Uuid,
    },
    Open {
        action: Option<Uuid>,
        module: String,
        duplicate: bool,
    },
    Forget {
        action: Uuid,
    },
    RetryForget {
        action: Uuid,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RememberedModuleRequest {
    pub home: RememberedHomeContext,
    pub command: RememberedModuleCommand,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RememberedModuleAvailability {
    pub available: bool,
    pub reason: RememberedModuleAvailabilityReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RememberedModuleAvailabilityReason {
    Ready,
    Remote,
    Unsupported,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RememberedModuleSummaryPhase {
    Preparing,
    Unconfirmed,
    Uncertain,
    Remembered,
    PendingForget,
    PendingForgetCommit,
    PendingForgetRevoke,
    LocalOnly,
    Forgotten,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RememberedModuleSummary {
    pub action: Uuid,
    pub module: String,
    pub label: String,
    pub phase: RememberedModuleSummaryPhase,
    pub local_purge_complete: bool,
    pub hub_revoke_complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RememberedModuleReview {
    pub action: Uuid,
    pub module: String,
    pub resource_name: String,
    pub permissions: Vec<String>,
    pub expires_in_secs: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RememberedModuleConfirmPhase {
    Remembered,
    PendingForget,
    Uncertain,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RememberedModuleConfirm {
    pub action: Uuid,
    pub phase: RememberedModuleConfirmPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RememberedModuleReconcilePhase {
    Remembered,
    NotRemembered,
    Revoked,
    Pending,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RememberedModuleReconcile {
    pub action: Uuid,
    pub phase: RememberedModuleReconcilePhase,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RememberedModuleCancel {
    pub action: Uuid,
    pub canceled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RememberedModuleOpenState {
    Focused,
    Opened,
    NotRemembered,
    Ambiguous,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RememberedModuleOpen {
    pub state: RememberedModuleOpenState,
    pub action: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RememberedModuleForgetPhase {
    Pending,
    Forgotten,
    LocalOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RememberedModuleForgetState {
    pub action: Uuid,
    pub phase: RememberedModuleForgetPhase,
    pub local_purge_complete: bool,
    pub hub_revoke_complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RememberedModuleErrorCode {
    KeychainUnavailable,
    CleanupPending,
    ReviewExpired,
    ReviewChanged,
    UncertainCommit,
    NotRemembered,
    Ambiguous,
    ForgetPending,
    Unsupported,
    Unavailable,
    InvalidInput,
    StorageUnavailable,
    StorageCorrupt,
    InvalidState,
    NotFound,
    ConnectionChanged,
    IdentityMismatch,
    Denied,
    HiddenPurgeUnavailable,
    WindowUnavailable,
    ProfileUnavailable,
    ListenerUnavailable,
    NotPendingReview,
    Unauthorized,
    Internal,
}

impl RememberedModuleErrorCode {
    fn status(self) -> StatusCode {
        match self {
            Self::InvalidInput => StatusCode::BAD_REQUEST,
            Self::Unauthorized | Self::Denied => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::Unsupported => StatusCode::NOT_IMPLEMENTED,
            Self::ReviewExpired
            | Self::ReviewChanged
            | Self::UncertainCommit
            | Self::NotRemembered
            | Self::Ambiguous
            | Self::ForgetPending
            | Self::CleanupPending
            | Self::ConnectionChanged
            | Self::IdentityMismatch
            | Self::InvalidState
            | Self::NotPendingReview => StatusCode::CONFLICT,
            Self::KeychainUnavailable
            | Self::Unavailable
            | Self::StorageUnavailable
            | Self::StorageCorrupt
            | Self::HiddenPurgeUnavailable
            | Self::WindowUnavailable
            | Self::ProfileUnavailable
            | Self::ListenerUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RememberedModuleError {
    pub code: RememberedModuleErrorCode,
    pub message: String,
}

impl RememberedModuleError {
    pub fn new(code: RememberedModuleErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn invalid_input() -> Self {
        Self::new(
            RememberedModuleErrorCode::InvalidInput,
            "The remembered module request is invalid.",
        )
    }

    pub fn unsupported() -> Self {
        Self::new(
            RememberedModuleErrorCode::Unsupported,
            "Remembered native module views are unavailable on this connection.",
        )
    }

    pub fn unavailable() -> Self {
        Self::new(
            RememberedModuleErrorCode::Unavailable,
            "Remembered module access is temporarily unavailable.",
        )
    }

    pub fn connection_changed() -> Self {
        Self::new(
            RememberedModuleErrorCode::ConnectionChanged,
            "The dashboard or local connection changed; retry explicitly.",
        )
    }

    pub fn unauthorized() -> Self {
        Self::new(
            RememberedModuleErrorCode::Unauthorized,
            "This dashboard session cannot manage remembered modules.",
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum RememberedModuleResponse {
    Availability(RememberedModuleAvailability),
    List(Vec<RememberedModuleSummary>),
    Status(RememberedModuleSummary),
    Review(RememberedModuleReview),
    Confirm(RememberedModuleConfirm),
    Reconcile(RememberedModuleReconcile),
    Cancel(RememberedModuleCancel),
    Open(RememberedModuleOpen),
    Forget(RememberedModuleForgetState),
    RetryForget(RememberedModuleForgetState),
}

pub type RememberedModuleFuture =
    Pin<Box<dyn Future<Output = Result<RememberedModuleResponse, RememberedModuleError>> + Send>>;
pub type RememberedModuleGuardFuture =
    Pin<Box<dyn Future<Output = Result<(), RememberedModuleError>> + Send>>;
/// Async authority revalidation callback backed by the actual current Home
/// session/revision/machine source. Handlers call it at decision points; the
/// gateway also calls it before returning any pending response.
pub type RememberedModuleGuard =
    Arc<dyn Fn() -> RememberedModuleGuardFuture + Send + Sync + 'static>;
pub type RememberedModuleHandler = Arc<
    dyn Fn(RememberedModuleRequest, RememberedModuleGuard) -> RememberedModuleFuture
        + Send
        + Sync
        + 'static,
>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WireRequest {
    home: String,
    command: String,
    action: Option<Uuid>,
    module: Option<String>,
    label: Option<String>,
    duplicate: Option<bool>,
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

fn valid_module_id(value: &str) -> bool {
    valid_identifier(value) && value != "local"
}

fn valid_revision(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_label(value: &str) -> bool {
    value.len() <= 200 && !value.chars().any(char::is_control)
}

fn parse_home_key(key: &str) -> Option<RememberedHomeContext> {
    if key.len() > MAX_HOME_CONTEXT_BYTES {
        return None;
    }
    let [version, machine, revision]: [String; 3] = serde_json::from_str(key).ok()?;
    if version != "remembered-v1" || !valid_identifier(&machine) || !valid_revision(&revision) {
        return None;
    }
    let canonical = serde_json::to_string(&["remembered-v1", &machine, &revision]).ok()?;
    (canonical == key).then_some(RememberedHomeContext {
        machine,
        session_revision: revision,
    })
}

impl WireRequest {
    fn into_request(self) -> Result<RememberedModuleRequest, RememberedModuleError> {
        let home = parse_home_key(&self.home).ok_or_else(RememberedModuleError::invalid_input)?;
        let no_extra = self.action.is_none()
            && self.module.is_none()
            && self.label.is_none()
            && self.duplicate.is_none();
        let action_only = |action: Option<Uuid>| -> Result<Uuid, RememberedModuleError> {
            let action = action
                .filter(|action| !action.is_nil())
                .ok_or_else(RememberedModuleError::invalid_input)?;
            if self.module.is_some() || self.label.is_some() || self.duplicate.is_some() {
                return Err(RememberedModuleError::invalid_input());
            }
            Ok(action)
        };
        let command = match self.command.as_str() {
            "availability" if no_extra => RememberedModuleCommand::Availability,
            "list" if no_extra => RememberedModuleCommand::List,
            "status" => RememberedModuleCommand::Status {
                action: action_only(self.action)?,
            },
            "confirm" => RememberedModuleCommand::Confirm {
                action: action_only(self.action)?,
            },
            "reconcile" => RememberedModuleCommand::Reconcile {
                action: action_only(self.action)?,
            },
            "cancel" => RememberedModuleCommand::Cancel {
                action: action_only(self.action)?,
            },
            "forget" => RememberedModuleCommand::Forget {
                action: action_only(self.action)?,
            },
            "retryForget" => RememberedModuleCommand::RetryForget {
                action: action_only(self.action)?,
            },
            "review" => {
                if self.action.is_some() || self.duplicate.is_some() {
                    return Err(RememberedModuleError::invalid_input());
                }
                let module = self
                    .module
                    .filter(|module| valid_module_id(module))
                    .ok_or_else(RememberedModuleError::invalid_input)?;
                if self
                    .label
                    .as_deref()
                    .is_some_and(|label| !valid_label(label))
                {
                    return Err(RememberedModuleError::invalid_input());
                }
                RememberedModuleCommand::Review {
                    module,
                    label: self.label,
                }
            }
            "open" => {
                if self.label.is_some() {
                    return Err(RememberedModuleError::invalid_input());
                }
                let module = self
                    .module
                    .filter(|module| valid_module_id(module))
                    .ok_or_else(RememberedModuleError::invalid_input)?;
                if self.action.is_some_and(|action| action.is_nil()) {
                    return Err(RememberedModuleError::invalid_input());
                }
                RememberedModuleCommand::Open {
                    action: self.action,
                    module,
                    duplicate: self.duplicate.unwrap_or(false),
                }
            }
            _ => return Err(RememberedModuleError::invalid_input()),
        };
        Ok(RememberedModuleRequest { home, command })
    }
}

fn error_response(error: RememberedModuleError) -> Response {
    let status = error.code.status();
    (
        status,
        [(CACHE_CONTROL, "no-store")],
        axum::Json(serde_json::json!({ "error": error })),
    )
        .into_response()
}

fn response_from(result: Result<RememberedModuleResponse, RememberedModuleError>) -> Response {
    match result {
        Ok(response) => (
            StatusCode::OK,
            [(CACHE_CONTROL, "no-store")],
            axum::Json(response),
        )
            .into_response(),
        Err(error) => error_response(error),
    }
}

#[derive(Deserialize)]
struct HomeSessionReply {
    #[serde(default)]
    authenticated: bool,
    privileged: bool,
    #[serde(default = "true_value")]
    dashboard: bool,
    #[serde(default)]
    reconnect_required: bool,
    session_revision: Option<String>,
}

fn true_value() -> bool {
    true
}

#[derive(Deserialize)]
struct HomeInfoReply {
    config: HomeInfoConfig,
}

#[derive(Deserialize)]
struct HomeInfoConfig {
    machine_id: String,
}

async fn bounded_upstream_json<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
) -> Result<T, RememberedModuleError> {
    let request = request.timeout(HOME_GUARD_TIMEOUT);
    let response = tokio::time::timeout(HOME_GUARD_TIMEOUT, request.send())
        .await
        .map_err(|_| RememberedModuleError::unavailable())?
        .map_err(|_| RememberedModuleError::unavailable())?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(if response.status().is_client_error() {
            RememberedModuleError::unauthorized()
        } else {
            RememberedModuleError::unavailable()
        });
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_GUARD_RESPONSE_BYTES as u64)
    {
        return Err(RememberedModuleError::unavailable());
    }
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    tokio::time::timeout(HOME_GUARD_TIMEOUT, async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| RememberedModuleError::unavailable())?;
            if bytes.len().saturating_add(chunk.len()) > MAX_GUARD_RESPONSE_BYTES {
                return Err(RememberedModuleError::unavailable());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok::<(), RememberedModuleError>(())
    })
    .await
    .map_err(|_| RememberedModuleError::unavailable())??;
    serde_json::from_slice(&bytes).map_err(|_| RememberedModuleError::unavailable())
}

async fn current_home_guard(
    state: &ProxyState,
    headers: &HeaderMap,
) -> Result<RememberedHomeContext, RememberedModuleError> {
    let mut forwarded = headers.clone();
    if let Some(prefix) = &state.session_prefix {
        forward_shell_session(&mut forwarded, prefix);
    }
    let cookie = forwarded
        .get(COOKIE)
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.starts_with("orqella_session=") && value.len() > 17)
        .map(str::to_owned)
        .ok_or_else(RememberedModuleError::unauthorized)?;
    let base = state.upstream.http_base();
    let session: HomeSessionReply = bounded_upstream_json(
        state
            .client
            .get(format!("{base}/__orqella/session"))
            .header("x-orqella", "1")
            .header(COOKIE, &cookie)
            .header(ACCEPT_ENCODING, "identity")
            .header(CONTENT_TYPE, "application/json"),
    )
    .await?;
    let revision = session
        .session_revision
        .filter(|revision| valid_revision(revision))
        .ok_or_else(RememberedModuleError::unauthorized)?;
    if !session.authenticated
        || !session.privileged
        || !session.dashboard
        || session.reconnect_required
    {
        return Err(RememberedModuleError::unauthorized());
    }
    let info: HomeInfoReply = bounded_upstream_json(
        state
            .client
            .get(format!("{base}/api/v1/info"))
            .header("x-orqella", "1")
            .header("x-orqella-session-revision", &revision)
            .header(COOKIE, &cookie)
            .header(ACCEPT_ENCODING, "identity"),
    )
    .await?;
    if !valid_identifier(&info.config.machine_id) {
        return Err(RememberedModuleError::unavailable());
    }
    Ok(RememberedHomeContext {
        machine: info.config.machine_id,
        session_revision: revision,
    })
}

async fn guarded_call(
    state: &Arc<ProxyState>,
    headers: &HeaderMap,
    handler: RememberedModuleHandler,
    request: RememberedModuleRequest,
) -> Result<RememberedModuleResponse, RememberedModuleError> {
    let before = current_home_guard(state, headers).await?;
    if before != request.home {
        return Err(RememberedModuleError::connection_changed());
    }
    let guard_state = state.clone();
    let guard_headers = headers.clone();
    let expected = request.home.clone();
    let guard: RememberedModuleGuard = Arc::new(move || {
        let state = guard_state.clone();
        let headers = guard_headers.clone();
        let expected = expected.clone();
        Box::pin(async move {
            let current = current_home_guard(&state, &headers).await?;
            if current != expected {
                return Err(RememberedModuleError::connection_changed());
            }
            Ok(())
        })
    });
    let result = handler(request, guard.clone()).await;
    guard().await?;
    result
}

pub(super) async fn native_remembered_modules(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    body: Result<axum::Json<WireRequest>, JsonRejection>,
) -> Response {
    if !state.shell || !request_host_allowed(&state, &headers) || !native_token_ok(&state, &headers)
    {
        return error_response(RememberedModuleError::unauthorized());
    }
    let Some(handler) = state
        .manager
        .remembered_modules
        .read()
        .expect("remembered module handler")
        .clone()
    else {
        return error_response(RememberedModuleError::unsupported());
    };
    let Ok(axum::Json(wire)) = body else {
        return error_response(RememberedModuleError::invalid_input());
    };
    let request = match wire.into_request() {
        Ok(request) => request,
        Err(error) => return error_response(error),
    };
    let result = guarded_call(&state, &headers, handler, request).await;
    response_from(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::oneshot;

    const ACTION: &str = "11111111-1111-4111-8111-111111111111";
    const REVISION_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const REVISION_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    struct TestHub {
        revision: Arc<Mutex<String>>,
        cookie_checks: Arc<AtomicUsize>,
        task: JoinHandle<()>,
    }

    impl Drop for TestHub {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn start_hub() -> (TestHub, u16) {
        let revision = Arc::new(Mutex::new(REVISION_A.to_owned()));
        let cookie_checks = Arc::new(AtomicUsize::new(0));
        let session_revision = revision.clone();
        let session_checks = cookie_checks.clone();
        let info_revision = revision.clone();
        let info_checks = cookie_checks.clone();
        let app = Router::new()
            .route(
                "/",
                get(|| async {
                    (
                        [(SET_COOKIE, "orqella_session=home-token; HttpOnly")],
                        "dashboard",
                    )
                }),
            )
            .route(
                "/__orqella/session",
                get(move |headers: HeaderMap| {
                    let revision = session_revision.clone();
                    let checks = session_checks.clone();
                    async move {
                        if headers.get(COOKIE).and_then(|value| value.to_str().ok())
                            != Some("orqella_session=home-token")
                        {
                            return StatusCode::UNAUTHORIZED.into_response();
                        }
                        checks.fetch_add(1, Ordering::SeqCst);
                        axum::Json(serde_json::json!({
                            "authenticated": true,
                            "privileged": true,
                            "dashboard": true,
                            "reconnect_required": false,
                            "session_revision": revision.lock().unwrap().clone(),
                        }))
                        .into_response()
                    }
                }),
            )
            .route(
                "/api/v1/info",
                get(move |headers: HeaderMap| {
                    let revision = info_revision.clone();
                    let checks = info_checks.clone();
                    async move {
                        let current = revision.lock().unwrap().clone();
                        if headers.get(COOKIE).and_then(|value| value.to_str().ok())
                            != Some("orqella_session=home-token")
                            || headers
                                .get("x-orqella-session-revision")
                                .and_then(|value| value.to_str().ok())
                                != Some(current.as_str())
                        {
                            return StatusCode::UNAUTHORIZED.into_response();
                        }
                        checks.fetch_add(1, Ordering::SeqCst);
                        axum::Json(serde_json::json!({
                            "config": { "machine_id": "studio" },
                        }))
                        .into_response()
                    }
                }),
            )
            .fallback(any(|| async { (StatusCode::OK, "upstream-proxy") }));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (
            TestHub {
                revision,
                cookie_checks,
                task,
            },
            port,
        )
    }

    async fn shell_cookie(client: &reqwest::Client, gateway: &Gateway) -> String {
        let response = client.get(gateway.base_url.clone()).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find(|value| value.starts_with("orqella_session="))
            .expect("shell session cookie");
        cookie.split(';').next().unwrap().to_owned()
    }

    fn home_key(machine: &str, revision: &str) -> String {
        serde_json::to_string(&["remembered-v1", machine, revision]).unwrap()
    }

    fn native_post(
        client: &reqwest::Client,
        gateway: &Gateway,
        cookie: &str,
        body: serde_json::Value,
    ) -> reqwest::RequestBuilder {
        client
            .post(format!(
                "{}__orqella/native/remembered-modules",
                gateway.base_url
            ))
            .header("X-Orqella-Native", gateway.manager.native_token.as_str())
            .header(COOKIE, cookie)
            .header(ORIGIN, gateway.base_url.trim_end_matches('/'))
            .json(&body)
    }

    async fn error_code(response: reqwest::Response) -> RememberedModuleErrorCode {
        let value: serde_json::Value = response.json().await.unwrap();
        serde_json::from_value(value["error"]["code"].clone()).unwrap()
    }

    fn list_response() -> RememberedModuleResponse {
        RememberedModuleResponse::List(vec![RememberedModuleSummary {
            action: Uuid::parse_str(ACTION).unwrap(),
            module: "sample".into(),
            label: "Sample".into(),
            phase: RememberedModuleSummaryPhase::Remembered,
            local_purge_complete: false,
            hub_revoke_complete: false,
        }])
    }

    #[tokio::test]
    async fn native_remembered_modules_requires_shell_token_host_and_home_authority() {
        let (hub, hub_port) = start_hub().await;
        let config = GatewayConfig {
            bind: IpAddr::from([127, 0, 0, 1]),
            port: 0,
            shell_host: "orqella.localhost".into(),
            upstream: Upstream::http("orqella.localhost", "127.0.0.1", hub_port),
            app_origins: vec![AppOriginConfig::local(
                IpAddr::from([127, 0, 0, 2]),
                "sample",
                "sample.orqella.localhost",
            )],
            origin_namespace: 9,
        };
        let gateway = Gateway::start(config).await.unwrap();
        let seen = Arc::new(AtomicUsize::new(0));
        let seen_handler = seen.clone();
        gateway.set_remembered_module_handler(Arc::new(move |_request, _guard| {
            seen_handler.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(list_response()) })
        }));
        let client = reqwest::Client::new();
        let cookie = shell_cookie(&client, &gateway).await;
        let body = serde_json::json!({
            "command": "list",
            "home": home_key("studio", REVISION_A),
        });

        let no_token = client
            .post(format!(
                "{}__orqella/native/remembered-modules",
                gateway.base_url
            ))
            .header(COOKIE, &cookie)
            .header(ORIGIN, gateway.base_url.trim_end_matches('/'))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(no_token.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            error_code(no_token).await,
            RememberedModuleErrorCode::Unauthorized
        );
        assert_eq!(seen.load(Ordering::SeqCst), 0);

        let cross_site = native_post(&client, &gateway, &cookie, body.clone())
            .header("Sec-Fetch-Site", "cross-site")
            .send()
            .await
            .unwrap();
        assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);

        let wrong_host = native_post(&client, &gateway, &cookie, body.clone())
            .header(HOST, "evil.orqella.localhost")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_host.status(), StatusCode::FORBIDDEN);

        let no_cookie = client
            .post(format!(
                "{}__orqella/native/remembered-modules",
                gateway.base_url
            ))
            .header("X-Orqella-Native", gateway.manager.native_token.as_str())
            .header(ORIGIN, gateway.base_url.trim_end_matches('/'))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(no_cookie.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            error_code(no_cookie).await,
            RememberedModuleErrorCode::Unauthorized
        );
        assert_eq!(seen.load(Ordering::SeqCst), 0);

        assert_eq!(hub.cookie_checks.load(Ordering::SeqCst), 0);
        let first = native_post(&client, &gateway, &cookie, body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(seen.load(Ordering::SeqCst), 1);
        assert_eq!(hub.cookie_checks.load(Ordering::SeqCst), 4);

        // A stale Home revision/machine context is rejected even after a
        // successful proof-revision rotation.
        *hub.revision.lock().unwrap() = REVISION_B.to_owned();
        let stale_context = native_post(&client, &gateway, &cookie, body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(stale_context.status(), StatusCode::CONFLICT);
        assert_eq!(
            error_code(stale_context).await,
            RememberedModuleErrorCode::ConnectionChanged
        );
        let stale_machine = native_post(
            &client,
            &gateway,
            &cookie,
            serde_json::json!({
                "command": "list",
                "home": home_key("other", REVISION_B),
            }),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(stale_machine.status(), StatusCode::CONFLICT);
        assert_eq!(seen.load(Ordering::SeqCst), 1);

        // The isolated app/work origin listener has no native management
        // route and proxies to the upstream instead of invoking the handler.
        let port = gateway.local_addr.port();
        let app_response = client
            .post(format!(
                "http://127.0.0.2:{port}/__orqella/native/remembered-modules"
            ))
            .header("X-Orqella-Native", gateway.manager.native_token.as_str())
            .header(COOKIE, &cookie)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(app_response.status(), StatusCode::OK);
        assert_eq!(app_response.text().await.unwrap(), "upstream-proxy");
        assert_eq!(seen.load(Ordering::SeqCst), 1);
        gateway.stop().await;
    }

    #[tokio::test]
    async fn native_remembered_modules_absent_handler_is_typed_unsupported_and_shim_flag_matches() {
        let (hub, hub_port) = start_hub().await;
        let gateway = Gateway::start(GatewayConfig {
            bind: IpAddr::from([127, 0, 0, 1]),
            port: 0,
            shell_host: "orqella.localhost".into(),
            upstream: Upstream::http("orqella.localhost", "127.0.0.1", hub_port),
            app_origins: Vec::new(),
            origin_namespace: 0,
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let shim = client
            .get(format!(
                "{}{}",
                gateway.base_url.trim_end_matches('/'),
                gateway.shim_path()
            ))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            shim.contains("\"no\" === \"yes\""),
            "placeholder must default off"
        );
        let cookie = shell_cookie(&client, &gateway).await;
        let response = native_post(
            &client,
            &gateway,
            &cookie,
            serde_json::json!({
                "command": "list",
                "home": home_key("studio", REVISION_A),
            }),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
        assert_eq!(
            error_code(response).await,
            RememberedModuleErrorCode::Unsupported
        );

        gateway.set_remembered_module_handler(Arc::new(|_request, _guard| {
            Box::pin(async { Ok(list_response()) })
        }));
        let shim = client
            .get(format!(
                "{}{}",
                gateway.base_url.trim_end_matches('/'),
                gateway.shim_path()
            ))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            shim.contains("\"yes\" === \"yes\""),
            "installed handler must enable adapter capability"
        );
        assert_eq!(hub.cookie_checks.load(Ordering::SeqCst), 0);
        gateway.stop().await;
    }

    #[tokio::test]
    async fn native_remembered_modules_streams_guard_response_with_hard_cap() {
        let app = Router::new()
            .route(
                "/",
                get(|| async {
                    (
                        [(SET_COOKIE, "orqella_session=home-token; HttpOnly")],
                        "dashboard",
                    )
                }),
            )
            .route(
                "/__orqella/session",
                get(|| async {
                    let chunks = (0..4)
                        .map(|_| Ok::<_, std::io::Error>(vec![b'x'; 8 * 1024]))
                        .collect::<Vec<_>>();
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(CONTENT_TYPE, "application/json")
                        .body(Body::from_stream(futures_util::stream::iter(chunks)))
                        .unwrap()
                }),
            );
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let gateway = Gateway::start(GatewayConfig {
            bind: IpAddr::from([127, 0, 0, 1]),
            port: 0,
            shell_host: "orqella.localhost".into(),
            upstream: Upstream::http("orqella.localhost", "127.0.0.1", port),
            app_origins: Vec::new(),
            origin_namespace: 0,
        })
        .await
        .unwrap();
        let seen = Arc::new(AtomicUsize::new(0));
        let seen_handler = seen.clone();
        gateway.set_remembered_module_handler(Arc::new(move |_request, _guard| {
            seen_handler.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(list_response()) })
        }));
        let client = reqwest::Client::new();
        let cookie = shell_cookie(&client, &gateway).await;
        let response = native_post(
            &client,
            &gateway,
            &cookie,
            serde_json::json!({
                "command": "list",
                "home": home_key("studio", REVISION_A),
            }),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            error_code(response).await,
            RememberedModuleErrorCode::Unavailable
        );
        assert_eq!(seen.load(Ordering::SeqCst), 0);
        gateway.stop().await;
        task.abort();
    }

    #[tokio::test]
    async fn native_remembered_modules_bounds_shape_and_rejects_stale_pending_responses() {
        let (hub, hub_port) = start_hub().await;
        let gateway = Gateway::start(GatewayConfig {
            bind: IpAddr::from([127, 0, 0, 1]),
            port: 0,
            shell_host: "orqella.localhost".into(),
            upstream: Upstream::http("orqella.localhost", "127.0.0.1", hub_port),
            app_origins: Vec::new(),
            origin_namespace: 0,
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let cookie = shell_cookie(&client, &gateway).await;
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let entered_tx = Mutex::new(Some(entered_tx));
        let release_rx = Mutex::new(Some(release_rx));
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_handler = calls.clone();
        gateway.set_remembered_module_handler(Arc::new(move |request, _guard| {
            calls_handler.fetch_add(1, Ordering::SeqCst);
            let gate = matches!(request.command, RememberedModuleCommand::List).then(|| {
                (
                    entered_tx.lock().unwrap().take(),
                    release_rx.lock().unwrap().take(),
                )
            });
            Box::pin(async move {
                if let Some((entered, release)) = gate {
                    if let Some(entered) = entered {
                        let _ = entered.send(());
                    }
                    if let Some(release) = release {
                        let _ = release.await;
                    }
                }
                match request.command {
                    RememberedModuleCommand::Review { .. } => Err(RememberedModuleError::new(
                        RememberedModuleErrorCode::KeychainUnavailable,
                        "Remembered access is unavailable because the keychain is locked.",
                    )),
                    _ => Ok(list_response()),
                }
            })
        }));

        // Unknown fields, URLs/credentials/receipts and invalid module IDs are
        // rejected by typed deserialization before the handler.
        for bad in [
            serde_json::json!({"command":"review","home":home_key("studio", REVISION_A),"module":"sample","url":"http://evil.invalid"}),
            serde_json::json!({"command":"review","home":home_key("studio", REVISION_A),"module":"sample","credential":"secret"}),
            serde_json::json!({"command":"review","home":home_key("studio", REVISION_A),"module":"sample","receipt":"forged"}),
            serde_json::json!({"command":"review","home":home_key("studio", REVISION_A),"module":"../escape"}),
            serde_json::json!({"command":"open","home":home_key("studio", REVISION_A),"module":"sample","duplicate":"yes"}),
            serde_json::json!({"command":"list","home":"not-json"}),
            serde_json::json!({"command":"status","home":home_key("studio", REVISION_A),"action":"not-a-uuid"}),
        ] {
            let response = native_post(&client, &gateway, &cookie, bad)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(
                error_code(response).await,
                RememberedModuleErrorCode::InvalidInput
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let oversized = native_post(
            &client,
            &gateway,
            &cookie,
            serde_json::json!({
                "command": "review",
                "home": home_key("studio", REVISION_A),
                "module": "sample",
                "label": "x".repeat(20 * 1024),
            }),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(oversized.status(), StatusCode::BAD_REQUEST);
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let error = native_post(
            &client,
            &gateway,
            &cookie,
            serde_json::json!({
                "command": "review",
                "home": home_key("studio", REVISION_A),
                "module": "sample",
            }),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
        let value: serde_json::Value = error.json().await.unwrap();
        assert_eq!(value["error"]["code"], "keychain_unavailable");
        assert_eq!(
            value["error"]["message"],
            "Remembered access is unavailable because the keychain is locked."
        );

        // A pending handler response must not return success after the Home
        // session revision rotates while it is in flight.
        let list_body = serde_json::json!({
            "command": "list",
            "home": home_key("studio", REVISION_A),
        });
        let pending = {
            let client = client.clone();
            let gateway_base = gateway.base_url.clone();
            let cookie = cookie.clone();
            let token = gateway.manager.native_token.as_str().to_owned();
            tokio::spawn(async move {
                client
                    .post(format!("{gateway_base}__orqella/native/remembered-modules"))
                    .header("X-Orqella-Native", token)
                    .header(COOKIE, cookie)
                    .header(ORIGIN, gateway_base.trim_end_matches('/'))
                    .json(&list_body)
                    .send()
                    .await
                    .unwrap()
            })
        };
        tokio::time::timeout(Duration::from_secs(2), entered_rx)
            .await
            .expect("handler entered")
            .unwrap();
        *hub.revision.lock().unwrap() = REVISION_B.to_owned();
        let _ = release_tx.send(());
        let response = tokio::time::timeout(Duration::from_secs(2), pending)
            .await
            .expect("pending response completes")
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            error_code(response).await,
            RememberedModuleErrorCode::ConnectionChanged
        );
        gateway.stop().await;
    }
}
