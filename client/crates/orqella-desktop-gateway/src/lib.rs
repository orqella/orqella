//! Loopback origin gateway for the Orqella desktop client.
//!
//! The gateway presents a stable local origin to the desktop WebView and
//! forwards HTTP, WebSocket, and SSE traffic to the active Orqella hub. It is
//! deliberately not a general-purpose proxy: the caller supplies the only
//! upstream host that may be reached.

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::body::Body;
use axum::extract::ws::{CloseFrame, Message as ClientMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Path, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONNECTION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, COOKIE, HOST, LOCATION,
    ORIGIN, REFERER, SEC_WEBSOCKET_PROTOCOL, SET_COOKIE, TRANSFER_ENCODING, UPGRADE,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::collections::HashMap;
#[cfg(target_os = "macos")]
use std::net::ToSocketAddrs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as UpstreamMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tracing::{debug, warn};
use uuid::Uuid;

mod app_view;
#[cfg(all(test, target_os = "linux"))]
mod tls_tests;
use app_view::native_app_view;
pub use app_view::{AppView, AppViewOpener};

pub trait Stream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Stream for T {}

/// Opens one already authenticated stream to the configured hub. A failed
/// request is never submitted to a replacement stream.
pub trait StreamDial: Send + Sync + std::fmt::Debug {
    fn open(&self) -> futures_util::future::BoxFuture<'_, Result<Box<dyn Stream>>>;
}

async fn stream_request(
    dial: &dyn StreamDial,
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response> {
    let mut request: axum::http::Request<reqwest::Body> = request.build()?.try_into()?;
    *request.uri_mut() = request
        .uri()
        .path_and_query()
        .context("missing path")?
        .as_str()
        .parse()?;
    let io = hyper_util::rt::TokioIo::new(dial.open().await?);
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io).await?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let response = sender.send_request(request).await?;
    Ok(response.map(reqwest::Body::wrap).into())
}

/// The hub endpoint the gateway forwards to.
#[derive(Debug, Clone)]
pub struct Upstream {
    /// The address actually connected to, usually loopback or a local tunnel.
    pub host: String,
    pub port: u16,
    /// Value used for the upstream `Host` header.
    pub canonical_host: String,
    /// Port used in canonical Host/Origin values. Defaults to `port`.
    pub canonical_port: u16,
    /// Whether the upstream is reached over TLS.
    pub tls: bool,
    dial: Option<Arc<dyn StreamDial>>,
    #[cfg(all(test, target_os = "linux"))]
    test_trust: Option<tls_tests::Trust>,
}

impl Upstream {
    pub fn http(canonical_host: impl Into<String>, host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            canonical_host: canonical_host.into(),
            canonical_port: port,
            tls: false,
            dial: None,
            #[cfg(all(test, target_os = "linux"))]
            test_trust: None,
        }
    }

    /// Talk to a hub over TLS. The host is both the TCP address and the
    /// canonical Host/Origin value; Tailscale MagicDNS resolves it.
    pub fn https(host: impl Into<String>, port: u16) -> Self {
        let host = host.into();
        Self {
            host: host.clone(),
            port,
            canonical_host: host,
            canonical_port: port,
            tls: true,
            dial: None,
            #[cfg(all(test, target_os = "linux"))]
            test_trust: None,
        }
    }

    /// Set the canonical port separately from the local tunnel port.
    pub fn with_canonical_port(mut self, port: u16) -> Self {
        self.canonical_port = port;
        self
    }

    pub fn authenticated(host: String, port: u16, dial: Arc<dyn StreamDial>) -> Self {
        let mut target = Self::http(host, "private.invalid", port);
        target.dial = Some(dial);
        target
    }

    // Cookies are shared across ports. Keep private browser profiles out of
    // Desktop's .2 app pool even if their numeric namespaces coincide.
    fn app_octet(&self) -> u8 {
        if self.dial.is_some() { 4 } else { 2 }
    }

    fn scheme(&self) -> &'static str {
        if self.tls { "https" } else { "http" }
    }

    fn ws_scheme(&self) -> &'static str {
        if self.tls { "wss" } else { "ws" }
    }

    fn authority(&self) -> String {
        format!("{}:{}", self.canonical_host, self.canonical_port)
    }

    fn origin(&self) -> String {
        format!("{}://{}", self.scheme(), self.authority())
    }

    fn tcp_authority(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    fn http_base(&self) -> String {
        format!("{}://{}", self.scheme(), self.tcp_authority())
    }

    fn ws_base(&self) -> String {
        format!("{}://{}", self.ws_scheme(), self.tcp_authority())
    }

    // Only unit tests can add a private root, scoped to one fixture hub.
    fn ws_connector(&self) -> Option<tokio_tungstenite::Connector> {
        #[cfg(all(test, target_os = "linux"))]
        if let Some(trust) = &self.test_trust {
            return Some(tokio_tungstenite::Connector::Rustls(trust.ws.clone()));
        }
        None
    }
}

/// A local app origin mapped to a canonical upstream host.
#[derive(Debug, Clone)]
pub struct AppOriginConfig {
    pub ip: IpAddr,
    pub mount: String,
    pub node: String,
    pub canonical_host: String,
    /// Optional per-hub label inserted into the macOS browser host. This keeps
    /// app cookies separated when the same app is opened through two hubs.
    pub browser_label: Option<String>,
    /// Preferred local port for platforms that need one (macOS). The caller
    /// persists the chosen port so the app origin survives restarts.
    pub preferred_port: Option<u16>,
}

impl AppOriginConfig {
    pub fn local(ip: IpAddr, mount: impl Into<String>, canonical_host: impl Into<String>) -> Self {
        Self {
            ip,
            mount: mount.into(),
            node: "local".into(),
            canonical_host: canonical_host.into(),
            browser_label: None,
            preferred_port: None,
        }
    }
}

/// Request to allocate a loopback origin for a full app mount.
#[derive(Debug, Clone, Deserialize)]
pub struct AppOriginRequest {
    pub node: String,
    pub mount: String,
    #[serde(default)]
    pub canonical_host: String,
}

/// Callback used by the desktop shell to show its settings page.
pub type SettingsOpener = Arc<dyn Fn() + Send + Sync>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FocusShortcut {
    pub hub: String,
    pub node: String,
    pub module: String,
    pub label: String,
    pub launcher: bool,
}

pub type ShortcutCreator = Arc<dyn Fn(FocusShortcut) -> Result<bool> + Send + Sync>;

/// Callback used by the desktop shell to show a native notification.
pub type NotificationSender = Arc<dyn Fn(String, String) + Send + Sync>;

/// Callback used by the desktop shell to enter or leave native fullscreen.
pub type FullscreenSetter = Arc<dyn Fn(bool) + Send + Sync>;

/// Reserve an address before binding; on macOS also remember the bound port.
type Reservation = std::pin::Pin<Box<dyn Future<Output = Result<(u8, Option<u16>)>> + Send>>;
pub type OriginStore = Arc<dyn Fn(String, Option<u16>) -> Reservation + Send + Sync>;

/// Fetch a new single-use code from the original verified pairing. The
/// gateway only invokes this for the daemon's explicit Reconnect exchange.
type Proof = std::pin::Pin<Box<dyn Future<Output = Result<String>> + Send>>;
pub type NativeProof = Arc<dyn Fn() -> Proof + Send + Sync>;
type Saved = std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send>>;
pub type ConfirmationStore = Arc<dyn Fn(bool) -> Saved + Send + Sync>;

#[derive(Clone)]
pub struct RemoteSession {
    pub probe_cookie: String,
    pub paired_proof: Option<NativeProof>,
    pub confirmation: ConfirmationStore,
}

/// Read-only view for synchronous WebView navigation callbacks. Includes
/// leases issued after the first document was loaded.
#[derive(Default)]
pub struct AppOrigins(Arc<RwLock<HashMap<String, String>>>);

impl AppOrigins {
    pub fn contains(&self, origin: &str) -> bool {
        self.0.read().is_ok_and(|map| {
            map.values()
                .any(|value| value.trim_end_matches('/') == origin)
        })
    }
}

/// Payload accepted by the native notification endpoint.
#[derive(Debug, Clone, Deserialize)]
pub struct NotificationRequest {
    pub title: String,
    #[serde(default)]
    pub body: String,
}

/// Payload accepted by the native fullscreen endpoint.
#[derive(Debug, Clone, Deserialize)]
pub struct FullscreenRequest {
    pub enabled: bool,
}

/// Configuration for one gateway listener.
#[derive(Debug, Clone)]
pub struct GatewayConfig {
    pub bind: IpAddr,
    pub port: u16,
    /// Canonical host expected by the hub for the shell.
    pub shell_host: String,
    pub upstream: Upstream,
    /// Full app surfaces to expose on isolated loopback origins.
    pub app_origins: Vec<AppOriginConfig>,
    /// Second loopback octet for dynamic apps. Zero belongs to the local hub.
    /// Keep dynamic hosts distinct from both static app address pools.
    pub origin_namespace: u8,
}

impl GatewayConfig {
    pub fn local(port: u16) -> Self {
        Self {
            bind: IpAddr::from([127, 0, 0, 1]),
            port,
            shell_host: "orqella.localhost".into(),
            upstream: Upstream::http("orqella.localhost", "127.0.0.1", 9477),
            app_origins: Vec::new(),
            origin_namespace: 0,
        }
    }
}

#[derive(Clone)]
struct ProxyState {
    client: reqwest::Client,
    upstream: Upstream,
    /// Host header value sent to the upstream.
    upstream_host: String,
    /// Origin and Referer value sent to the upstream.
    upstream_origin: String,
    /// Whether this listener serves the hub shell rather than an isolated app.
    shell: bool,
    /// Loopback ports share a cookie jar. Scope the WebView's session to
    /// this gateway so it cannot be forwarded to the next hub.
    session_prefix: Option<String>,
    /// Address this listener is bound to. A request must address this exact
    /// loopback address (or, for app listeners, the app's canonical host).
    bind: IpAddr,
    /// Canonical host expected by the upstream for this listener.
    canonical_host: String,
    /// Upstream canonical host used for Host/Origin/Location rewriting.
    upstream_canonical_host: String,
    /// Loopback origin of the shell, used to constrain app framing.
    shell_origin: String,
    /// Local origin map injected into the shell for app surfaces.
    app_origins: Arc<RwLock<HashMap<String, String>>>,
    /// `frame-src` sources covering every app origin this gateway can allocate.
    /// The shell document must be able to frame an origin leased after the
    /// document was served, so this is the allocation namespace rather than a
    /// snapshot of the current leases.
    csp_app_sources: Arc<RwLock<Vec<String>>>,
    /// Per-run bearer token for native-only gateway endpoints.
    native_token: Arc<String>,
    /// Per-run unguessable path for the shell shim. Modules and apps must not
    /// be able to fetch the token from a fixed URL.
    shim_path: String,
    /// Optional settings-window opener supplied by the Tauri shell.
    settings_opener: Arc<RwLock<Option<SettingsOpener>>>,
    /// Optional native notification sender supplied by the Tauri shell.
    notification_sender: Arc<RwLock<Option<NotificationSender>>>,
    /// Optional native fullscreen setter supplied by the Tauri shell.
    fullscreen_setter: Arc<RwLock<Option<FullscreenSetter>>>,
    /// Shared dynamic origin allocator.
    manager: Arc<AppOriginManager>,
}

fn _assert_proxy_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ProxyState>();
    assert_send_sync::<AppOriginManager>();
}

/// A running gateway listener.
pub struct Gateway {
    pub local_addr: SocketAddr,
    pub base_url: String,
    shim_path: String,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    manager: Arc<AppOriginManager>,
}

/// Check the session issued by the installation Desktop authenticated, even
/// when another daemon is answering /healthz at exactly the same Serve URL.
#[derive(Clone)]
pub struct SessionWatch {
    client: reqwest::Client,
    url: String,
    current: Arc<tokio::sync::Mutex<WatchedSession>>,
    paired_proof: Option<NativeProof>,
    confirmation: ConfirmationStore,
}

struct WatchedSession {
    cookie: String,
    signed_out: bool,
    persisted: bool,
}

#[derive(Deserialize)]
struct SessionStatus {
    privileged: bool,
    tailnet: bool,
    reconnect_required: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SessionHealth {
    Active,
    ReconnectRequired,
    Lost,
    Unreachable,
}

impl SessionWatch {
    async fn observe_exchange(&self, headers: &HeaderMap) {
        if let Some(cookie) = headers
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|v| v.split(';').next())
            .find(|s| {
                s.strip_prefix("orqella_session=")
                    .is_some_and(|v| !v.is_empty())
            })
        {
            let mut current = self.current.lock().await;
            current.cookie = cookie.to_owned();
            current.signed_out = false;
            self.persist(&mut current).await;
        }
    }

    // Serialize profile changes with cookie rotation. A delayed status for
    // the signed-out document must never pause the replacement session.
    async fn persist(&self, current: &mut WatchedSession) {
        if current.persisted != current.signed_out {
            match (self.confirmation)(current.signed_out).await {
                Ok(()) => current.persisted = current.signed_out,
                Err(error) => tracing::warn!(%error, "cannot save Desktop sign-in preference"),
            }
        }
    }

    pub async fn requires_confirmation(&self) -> bool {
        self.current.lock().await.signed_out
    }

    pub async fn check(&self) -> SessionHealth {
        let cookie = self.current.lock().await.cookie.clone();
        let response = self
            .client
            .get(&self.url)
            .header(COOKIE, &cookie)
            .timeout(Duration::from_secs(4))
            .send()
            .await;
        let result = match response {
            Ok(response) if response.status() == StatusCode::OK => {
                match response.json::<SessionStatus>().await {
                    Ok(status) if status.reconnect_required => SessionHealth::ReconnectRequired,
                    Ok(status) if status.privileged && status.tailnet => SessionHealth::Active,
                    _ => SessionHealth::Lost,
                }
            }
            Ok(response) if response.status().is_client_error() => SessionHealth::Lost,
            _ => SessionHealth::Unreachable,
        };
        self.observe_status(&cookie, result).await
    }

    async fn observe_status(&self, cookie: &str, result: SessionHealth) -> SessionHealth {
        let mut current = self.current.lock().await;
        if current.cookie != cookie {
            // A later exchange won the race. Don't withdraw its session.
            return SessionHealth::Unreachable;
        }
        if result == SessionHealth::ReconnectRequired {
            current.signed_out = true;
        }
        self.persist(&mut current).await;
        result
    }
}

struct AppListener {
    origin: String,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    #[cfg(target_os = "macos")]
    mdns: Option<std::process::Child>,
}

impl Drop for AppListener {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        #[cfg(target_os = "macos")]
        if let Some(mut child) = self.mdns.take() {
            stop_mdns(&mut child);
        }
    }
}

struct AppOriginManager {
    shell_bind: IpAddr,
    views: app_view::Views,
    store: Option<OriginStore>,
    allocating: tokio::sync::Mutex<()>,
    live: tokio::sync::watch::Receiver<()>,
    lifetime: std::sync::Mutex<Option<tokio::sync::watch::Sender<()>>>,
    remote: Option<SessionWatch>,
    client: reqwest::Client,
    upstream: Upstream,
    shell_host: String,
    port: AtomicU16,
    native_token: Arc<String>,
    shim_path: String,
    origin_namespace: u8,
    app_origins: Arc<RwLock<HashMap<String, String>>>,
    csp_app_sources: Arc<RwLock<Vec<String>>>,
    shortcut_creator: RwLock<Option<ShortcutCreator>>,
    settings_opener: Arc<RwLock<Option<SettingsOpener>>>,
    notification_sender: Arc<RwLock<Option<NotificationSender>>>,
    fullscreen_setter: Arc<RwLock<Option<FullscreenSetter>>>,
    listeners: tokio::sync::Mutex<HashMap<IpAddr, AppListener>>,
}

#[cfg(any(target_os = "macos", test))]
fn macos_browser_host(canonical_host: &str) -> String {
    canonical_host
        .strip_suffix(".orqella.localhost")
        .map(|prefix| format!("{prefix}.orqella.local"))
        .unwrap_or_else(|| canonical_host.to_string())
}

#[cfg(any(target_os = "macos", test))]
fn app_browser_host(ip: IpAddr, canonical: &str, label: Option<&str>, namespace: u8) -> String {
    // New assignments must not alias a canonical name used before ownership
    // was recorded. The private slot identifies the app even if names overlap.
    if let IpAddr::V4(ip) = ip {
        match ip.octets() {
            [127, 0, 1, slot] => return format!("app-{slot}.orqella-app.local"),
            [127, hub, slot @ 2..=254, 2] => return format!("peer-{hub}-{slot}.orqella-app.local"),
            _ => {}
        }
    }
    let host = macos_browser_host(canonical);
    let label = label
        .map(str::to_owned)
        .or_else(|| (namespace != 0).then(|| format!("hub-{namespace:02x}")));
    if let Some(label) = label
        && let Some(prefix) = host.strip_suffix(".orqella.local")
    {
        return format!("{prefix}.{label}.orqella.local");
    }
    host
}

/// `frame-src` sources that cover every app origin this gateway can allocate.
///
/// A shell document is served once and its CSP is fixed for the lifetime of
/// that document, but app origins are leased lazily. Enumerating the allocation
/// namespace keeps a later lease framable without reloading the shell. Only the
/// gateway's own app listeners exist in that namespace.
fn app_origin_frame_sources(port: u16, origin_namespace: u8, octet: u8) -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        let _ = (port, origin_namespace, octet);
        // Legacy static leases are added individually by rewrite_shell_csp.
        vec!["http://*.orqella-app.local:*".to_string()]
    }
    #[cfg(not(target_os = "macos"))]
    {
        (2u8..=254)
            .map(|last| format!("http://127.{origin_namespace}.{last}.{octet}:{port}"))
            .collect()
    }
}

#[cfg(target_os = "macos")]
fn register_mdns(host: &str, port: u16) -> Result<std::process::Child> {
    // dns-sd does not exit when its stdin closes and has no parent-death
    // signal. Keep a tiny supervisor that stops the registrar when the client
    // exits, including an unclean exit.
    let script = r#"
host="$1"
port="$2"
instance="orqella-$(printf '%s' "$host" | tr '.' '-')-$port"
trap 'kill "$child" 2>/dev/null; exit 0' TERM INT HUP
/usr/bin/dns-sd -P "$instance" _orqella._tcp local "$port" "$host" 127.0.0.1 &
child=$!
while kill -0 "$PPID" 2>/dev/null; do sleep 1; done
kill "$child" 2>/dev/null
"#;
    Command::new("/bin/sh")
        .args(["-c", script, "orqella-mdns", host, &port.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("start dns-sd supervisor")
}

#[cfg(target_os = "macos")]
fn stop_mdns(child: &mut std::process::Child) {
    let _ = Command::new("/bin/kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let _ = child.wait();
}

#[cfg(target_os = "macos")]
async fn wait_for_mdns(host: String, port: u16) -> bool {
    tokio::task::spawn_blocking(move || {
        for _ in 0..30 {
            if (host.as_str(), port)
                .to_socket_addrs()
                .is_ok_and(|mut addresses| addresses.any(|address| address.ip().is_loopback()))
            {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        false
    })
    .await
    .unwrap_or(false)
}

fn origin_owner(node: &str, mount: &str, host: &str) -> String {
    format!("{node}|{mount}|{}", host.to_ascii_lowercase())
}

impl AppOriginManager {
    fn local_desktop(&self) -> bool {
        self.store.is_some()
            && self.remote.is_none()
            && !self.upstream.tls
            && self.upstream.dial.is_none()
    }

    // Retire all upstream traffic together, including existing streams and
    // app views. The shell listener still owns its port and serves Settings.
    fn retire(&self) {
        self.lifetime.lock().expect("gateway lifetime").take();
    }

    fn canonical_allowed(&self, host: &str) -> bool {
        !host.is_empty()
            && (host.eq_ignore_ascii_case(&self.shell_host)
                || host.ends_with(&format!(".{}", self.shell_host)))
    }

    fn mount_host_allowed(&self, node: &str, mount: &str, canonical_host: &str) -> bool {
        let valid_label = |value: &str| {
            !value.is_empty()
                && value.len() <= 63
                && !value.starts_with('-')
                && !value.ends_with('-')
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        };
        if !valid_label(mount) || !(node == "local" || valid_label(node)) {
            return false;
        }
        if !self.canonical_allowed(canonical_host) || !canonical_host.split('.').all(valid_label) {
            return false;
        }

        // The canonical host must be rooted at the mount it claims to serve:
        // `mount.<shell>` for a local app or `mount.<node>.<shell>` for a peer.
        let local_host = format!("{mount}.{}", self.shell_host);
        let peer_suffix = format!(".{}", self.shell_host);
        canonical_host.eq_ignore_ascii_case(&local_host)
            || (canonical_host.ends_with(&peer_suffix)
                && canonical_host.starts_with(&format!("{mount}.")))
    }

    fn app_state(
        self: &Arc<Self>,
        bind: IpAddr,
        upstream_canonical_host: &str,
        browser_host: &str,
    ) -> Arc<ProxyState> {
        Arc::new(ProxyState {
            client: self.client.clone(),
            upstream: self.upstream.clone(),
            upstream_host: format!(
                "{}:{}",
                upstream_canonical_host, self.upstream.canonical_port
            ),
            upstream_origin: format!(
                "{}://{}:{}",
                self.upstream.scheme(),
                upstream_canonical_host,
                self.upstream.canonical_port
            ),
            shell: false,
            session_prefix: None,
            bind,
            canonical_host: browser_host.into(),
            upstream_canonical_host: upstream_canonical_host.into(),
            shell_origin: format!(
                "http://{}",
                SocketAddr::new(self.shell_bind, self.port.load(Ordering::SeqCst))
            ),
            app_origins: self.app_origins.clone(),
            csp_app_sources: self.csp_app_sources.clone(),
            native_token: self.native_token.clone(),
            shim_path: self.shim_path.clone(),
            settings_opener: self.settings_opener.clone(),
            notification_sender: self.notification_sender.clone(),
            fullscreen_setter: self.fullscreen_setter.clone(),
            manager: self.clone(),
        })
    }

    async fn origin_for_ip(&self, ip: IpAddr) -> Option<String> {
        self.listeners
            .lock()
            .await
            .get(&ip)
            .map(|listener| listener.origin.clone())
    }

    async fn start_origin_listener(
        self: &Arc<Self>,
        ip: IpAddr,
        canonical_host: &str,
        browser_label: Option<&str>,
        preferred_port: Option<u16>,
    ) -> Result<String> {
        // macOS only has 127.0.0.1 on lo0. Use a per-app `.local`
        // hostname registered over mDNS plus a unique loopback port; this
        // avoids /etc/hosts, preserves host-scoped cookies, and needs no sudo.
        #[cfg(target_os = "macos")]
        let (bind, port, browser_host) = (
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            preferred_port.unwrap_or(0),
            app_browser_host(ip, canonical_host, browser_label, self.origin_namespace),
        );
        #[cfg(not(target_os = "macos"))]
        let (bind, port, browser_host) = (
            ip,
            self.port.load(Ordering::SeqCst),
            canonical_host.to_string(),
        );
        let _ = preferred_port;
        let _ = browser_label;
        let state = self.app_state(bind, canonical_host, &browser_host);
        let (local_addr, shutdown, task) = spawn_app_listener(bind, port, state).await?;
        #[cfg(target_os = "macos")]
        let mdns = match register_mdns(&browser_host, local_addr.port()) {
            Ok(child) => {
                if wait_for_mdns(browser_host.clone(), local_addr.port()).await {
                    Some(child)
                } else {
                    let mut child = child;
                    stop_mdns(&mut child);
                    warn!(host = %browser_host, "mDNS app host did not resolve");
                    None
                }
            }
            Err(error) => {
                warn!(%error, host = %browser_host, "could not register mDNS app host");
                None
            }
        };
        #[cfg(target_os = "macos")]
        let origin = format!("http://{browser_host}:{}/", local_addr.port());
        #[cfg(not(target_os = "macos"))]
        let origin = format!("http://{local_addr}/");
        self.listeners.lock().await.insert(
            ip,
            AppListener {
                origin: origin.clone(),
                shutdown: Some(shutdown),
                task: Some(task),
                #[cfg(target_os = "macos")]
                mdns,
            },
        );
        Ok(origin)
    }

    async fn lease(
        self: &Arc<Self>,
        node: &str,
        mount: &str,
        canonical_host: &str,
    ) -> Result<String> {
        if mount.trim().is_empty() {
            bail!("app mount is empty");
        }
        if !self.mount_host_allowed(node, mount, canonical_host) {
            bail!("app origin request is outside the hub namespace");
        }
        let _guard = self.allocating.lock().await;
        let key = origin_owner(node, mount, canonical_host);
        if let Some(origin) = self
            .app_origins
            .read()
            .expect("app origin map")
            .get(&key)
            .cloned()
        {
            return Ok(origin);
        }

        // Never reuse the old unsaved hash pool (127.<hub>.<slot>.1).
        let address = |slot| {
            IpAddr::V4(Ipv4Addr::new(
                127,
                self.origin_namespace,
                slot,
                self.upstream.app_octet(),
            ))
        };
        let (slot, preferred) = if let Some(store) = &self.store {
            store(key.clone(), None).await?
        } else {
            // Standalone test gateways have no persistent browser profile.
            let listeners = self.listeners.lock().await;
            let slot = (2..=254)
                .find(|s| !listeners.contains_key(&address(*s)))
                .context("app origin pool is exhausted")?;
            (slot, None)
        };
        let ip = address(slot);
        if !(2..=254).contains(&slot) || self.origin_for_ip(ip).await.is_some() {
            bail!("conflicting app origin reservation");
        }
        let origin = self
            .start_origin_listener(ip, canonical_host, None, preferred)
            .await?;
        #[cfg(target_os = "macos")]
        if let Some(store) = &self.store {
            let port = url::Url::parse(&origin)?.port();
            if preferred != port
                && let Err(error) = store(key.clone(), port).await
            {
                self.listeners.lock().await.remove(&ip);
                return Err(error);
            }
        }
        self.app_origins
            .write()
            .expect("app origin map")
            .insert(key, origin.clone());
        Ok(origin)
    }

    async fn lease_at(
        self: &Arc<Self>,
        ip: IpAddr,
        node: &str,
        mount: &str,
        canonical_host: &str,
        browser_label: Option<&str>,
        preferred_port: Option<u16>,
    ) -> Result<String> {
        if !ip.is_loopback() {
            bail!("app origin address must be a loopback address");
        }
        if !self.canonical_allowed(canonical_host) {
            bail!("app canonical host is outside the hub namespace");
        }
        let _guard = self.allocating.lock().await;
        let key = origin_owner(node, mount, canonical_host);
        if let Some(origin) = self.origin_for_ip(ip).await {
            if self.app_origins.read().expect("app origin map").get(&key) == Some(&origin) {
                return Ok(origin);
            }
            bail!("app origin already belongs to another application");
        }
        let origin = match self
            .start_origin_listener(ip, canonical_host, browser_label, preferred_port)
            .await
        {
            Ok(origin) => origin,
            Err(error) if preferred_port.is_some() => {
                warn!(
                    %error,
                    host = %canonical_host,
                    "preferred app origin port was unavailable; using an ephemeral port"
                );
                self.start_origin_listener(ip, canonical_host, browser_label, None)
                    .await?
            }
            Err(error) => return Err(error),
        };
        self.app_origins
            .write()
            .expect("app origin map")
            .insert(key, origin.clone());
        Ok(origin)
    }

    async fn stop(&self) {
        let listeners = self
            .listeners
            .lock()
            .await
            .drain()
            .filter_map(|(_, mut listener)| {
                if let Some(shutdown) = listener.shutdown.take() {
                    let _ = shutdown.send(());
                }
                listener.task.take()
            })
            .collect::<Vec<_>>();
        for task in listeners {
            let mut task = task;
            match tokio::time::timeout(Duration::from_secs(3), &mut task).await {
                Ok(result) => {
                    let _ = result;
                }
                Err(_) => {
                    warn!("app origin listener did not stop in time; aborting");
                    task.abort();
                }
            }
        }
    }

    fn abort(&self) {
        let Ok(mut listeners) = self.listeners.try_lock() else {
            return;
        };
        for (_, mut listener) in listeners.drain() {
            if let Some(shutdown) = listener.shutdown.take() {
                let _ = shutdown.send(());
            }
            if let Some(task) = listener.task.take() {
                task.abort();
            }
        }
    }
}

impl Gateway {
    /// Start the shell gateway.
    pub async fn start(config: GatewayConfig) -> Result<Self> {
        Self::start_inner(config, None, None).await
    }

    /// Keep the authenticated probe private until the WebView exchanges
    /// its own proof. Neither cookie is injected into browser requests.
    pub async fn start_desktop(
        config: GatewayConfig,
        probe: Option<RemoteSession>,
        store: OriginStore,
    ) -> Result<Self> {
        Self::start_inner(config, probe, Some(store)).await
    }

    pub fn session_watch(&self) -> Option<SessionWatch> {
        self.manager.remote.clone()
    }

    pub fn retired(&self) -> bool {
        self.manager.live.has_changed().is_err()
    }

    pub fn app_origins(&self) -> AppOrigins {
        AppOrigins(self.manager.app_origins.clone())
    }

    async fn start_inner(
        config: GatewayConfig,
        probe: Option<RemoteSession>,
        store: Option<OriginStore>,
    ) -> Result<Self> {
        if !config.bind.is_loopback() {
            bail!("the gateway must bind to a loopback address");
        }
        if let Some(app) = config.app_origins.iter().find(|app| !app.ip.is_loopback()) {
            bail!("app origin {} is not a loopback address", app.ip);
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();
        let client = if config.upstream.tls {
            client
        } else {
            // A local daemon is usable even without a platform CA store.
            client.tls_certs_only([])
        };
        #[cfg(all(test, target_os = "linux"))]
        let client = match &config.upstream.test_trust {
            Some(trust) => client.tls_certs_only([trust.http.clone()]),
            None => client,
        };
        let client = client.build().context("build gateway HTTP client")?;
        let app_origins = Arc::new(RwLock::new(HashMap::new()));
        let csp_app_sources = Arc::new(RwLock::new(Vec::new()));
        let native_token = Arc::new(Uuid::new_v4().to_string());
        let shim_path = format!("/__orqella/native/shim/{native_token}");
        let settings_opener = Arc::new(RwLock::new(None));
        let notification_sender = Arc::new(RwLock::new(None));
        let fullscreen_setter = Arc::new(RwLock::new(None));
        let (live, receiver) = tokio::sync::watch::channel(());
        let manager = Arc::new(AppOriginManager {
            shell_bind: config.bind,
            views: Default::default(),
            store,
            allocating: tokio::sync::Mutex::new(()),
            live: receiver,
            lifetime: std::sync::Mutex::new(Some(live)),
            remote: probe.map(|remote| SessionWatch {
                client: client.clone(),
                url: format!("{}/__orqella/session", config.upstream.http_base()),
                current: Arc::new(tokio::sync::Mutex::new(WatchedSession {
                    cookie: remote.probe_cookie,
                    signed_out: false,
                    persisted: false,
                })),
                paired_proof: remote.paired_proof,
                confirmation: remote.confirmation,
            }),
            client: client.clone(),
            upstream: config.upstream.clone(),
            shell_host: config.shell_host.clone(),
            port: AtomicU16::new(0),
            native_token: native_token.clone(),
            shim_path: shim_path.clone(),
            origin_namespace: config.origin_namespace,
            app_origins: app_origins.clone(),
            csp_app_sources: csp_app_sources.clone(),
            shortcut_creator: RwLock::new(None),
            settings_opener: settings_opener.clone(),
            notification_sender: notification_sender.clone(),
            fullscreen_setter: fullscreen_setter.clone(),
            listeners: tokio::sync::Mutex::new(HashMap::new()),
        });
        let state = Arc::new(ProxyState {
            client,
            upstream_host: config.upstream.authority(),
            upstream_origin: config.upstream.origin(),
            upstream: config.upstream.clone(),
            shell: true,
            session_prefix: Some(format!("orqella_session={}.", Uuid::new_v4())),
            bind: config.bind,
            canonical_host: config.shell_host.clone(),
            upstream_canonical_host: config.shell_host.clone(),
            shell_origin: String::new(),
            app_origins: app_origins.clone(),
            csp_app_sources: csp_app_sources.clone(),
            native_token,
            shim_path: shim_path.clone(),
            settings_opener,
            notification_sender,
            fullscreen_setter,
            manager: manager.clone(),
        });
        let (local_addr, shutdown, task) =
            spawn_shell_listener(config.bind, config.port, state.clone()).await?;
        manager.port.store(local_addr.port(), Ordering::SeqCst);
        *csp_app_sources.write().expect("csp app sources") = app_origin_frame_sources(
            local_addr.port(),
            config.origin_namespace,
            config.upstream.app_octet(),
        );
        let gateway = Self {
            base_url: format!("http://{local_addr}/"),
            local_addr,
            shim_path,
            shutdown: Some(shutdown),
            task: Some(task),
            manager,
        };
        for app in config.app_origins {
            if let Err(error) = gateway
                .manager
                .lease_at(
                    app.ip,
                    &app.node,
                    &app.mount,
                    &app.canonical_host,
                    app.browser_label.as_deref(),
                    app.preferred_port,
                )
                .await
            {
                warn!(%error, host = %app.canonical_host, "could not start app origin");
            }
        }
        Ok(gateway)
    }

    /// Per-run path of the shell shim script.
    pub fn shim_path(&self) -> &str {
        &self.shim_path
    }

    /// Allocate or reuse an isolated app origin at `ip`.
    pub async fn add_app_origin(
        &mut self,
        ip: IpAddr,
        canonical_host: impl Into<String>,
    ) -> Result<String> {
        let canonical_host = canonical_host.into();
        self.manager
            .lease_at(ip, "local", "app", &canonical_host, None, None)
            .await
    }

    /// Allocate or reuse an isolated app origin for a node/mount pair.
    pub async fn lease_app_origin(
        &self,
        node: &str,
        mount: &str,
        canonical_host: &str,
    ) -> Result<String> {
        self.manager.lease(node, mount, canonical_host).await
    }

    pub fn set_settings_opener(&self, opener: SettingsOpener) {
        *self
            .manager
            .settings_opener
            .write()
            .expect("settings opener lock") = Some(opener);
    }

    pub fn set_app_view_opener(&self, opener: AppViewOpener) {
        self.manager.views.install(opener);
    }

    pub fn set_shortcut_creator(&self, creator: ShortcutCreator) {
        *self
            .manager
            .shortcut_creator
            .write()
            .expect("shortcut lock") = Some(creator);
    }

    pub fn set_notification_sender(&self, sender: NotificationSender) {
        *self
            .manager
            .notification_sender
            .write()
            .expect("notification sender lock") = Some(sender);
    }

    pub fn set_fullscreen_setter(&self, setter: FullscreenSetter) {
        *self
            .manager
            .fullscreen_setter
            .write()
            .expect("fullscreen setter lock") = Some(setter);
    }

    pub async fn app_origin(&self, ip: IpAddr) -> Option<String> {
        self.manager.origin_for_ip(ip).await
    }

    /// Stop all listeners. Safe to call more than once.
    pub async fn stop(mut self) {
        self.manager.retire();
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(task) = self.task.take() {
            let mut task = task;
            if tokio::time::timeout(Duration::from_secs(3), &mut task)
                .await
                .is_err()
            {
                warn!("gateway shell listener did not stop in time; aborting");
                task.abort();
            }
        }
        self.manager.stop().await;
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.manager.retire();
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.manager.abort();
    }
}

async fn spawn_shell_listener(
    bind: IpAddr,
    port: u16,
    state: Arc<ProxyState>,
) -> Result<(SocketAddr, oneshot::Sender<()>, JoinHandle<()>)> {
    #[allow(unused_mut)]
    let mut app = Router::new()
        .route("/__orqella/native/shim/{token}", get(native_shim))
        .route("/__orqella/native/health", any(native_health))
        .route("/__orqella/native/app-origin", post(native_app_origin))
        .route("/__orqella/native/app-view", post(native_app_view))
        .route("/__orqella/native/notify", post(native_notify))
        .route("/__orqella/native/settings", post(native_settings))
        .route("/__orqella/native/shortcut", post(native_shortcut))
        .route("/__orqella/native/fullscreen", post(native_fullscreen));
    #[cfg(debug_assertions)]
    {
        app = app.route("/__orqella/native/test-download", any(test_download));
    }
    let app = app.fallback(any(proxy)).with_state(state);
    #[cfg(target_os = "android")]
    let app = app.layer(axum::middleware::from_fn_with_state(
        android_cookies().0.clone(),
        android_guard,
    ));
    serve_listener(bind, port, app).await
}

async fn spawn_app_listener(
    bind: IpAddr,
    port: u16,
    state: Arc<ProxyState>,
) -> Result<(SocketAddr, oneshot::Sender<()>, JoinHandle<()>)> {
    let app = Router::new().fallback(any(proxy)).with_state(state);
    #[cfg(target_os = "android")]
    let app = app.layer(axum::middleware::from_fn_with_state(
        android_cookies().1.clone(),
        android_guard,
    ));
    serve_listener(bind, port, app).await
}

// Android shares loopback across UIDs. This lab runs exactly one gateway
// with one app origin per process. Never publish these values to JavaScript.
#[cfg(target_os = "android")]
pub fn android_cookies() -> &'static (String, String) {
    static LOCAL: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();
    LOCAL.get_or_init(|| {
        let token = || format!("oq_local={}", Uuid::new_v4().simple());
        (token(), token())
    })
}

#[cfg(target_os = "android")]
async fn android_guard(
    State(expected): State<String>,
    mut request: Request,
    next: axum::middleware::Next,
) -> Response {
    if !take_local_cookie(request.headers_mut(), &expected) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

#[cfg(any(target_os = "android", test))]
fn take_local_cookie(headers: &mut HeaderMap, expected: &str) -> bool {
    let mut keep = Vec::new();
    let mut found = false;
    for value in headers.get_all(COOKIE) {
        let Ok(value) = value.to_str() else {
            return false;
        };
        for cookie in value.split(';').map(str::trim) {
            if cookie.starts_with("oq_local=") {
                if found || cookie != expected {
                    return false;
                }
                found = true;
            } else {
                keep.push(cookie);
            }
        }
    }
    let upstream = keep.join("; ");
    headers.remove(COOKIE);
    if !upstream.is_empty() {
        let Ok(value) = HeaderValue::from_str(&upstream) else {
            return false;
        };
        headers.insert(COOKIE, value);
    }
    found
}

#[test]
fn local_webview_gate_denies_missing_duplicate_and_foreign_cookies() {
    for cookie in ["", "oq_local=other", "oq_local=one; oq_local=one"] {
        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, HeaderValue::from_static(cookie));
        assert!(!take_local_cookie(&mut headers, "oq_local=one"));
    }
    let mut headers = HeaderMap::new();
    headers.append(COOKIE, HeaderValue::from_static("session=a; oq_local=one"));
    headers.append(COOKIE, HeaderValue::from_static("other=b"));
    assert!(take_local_cookie(&mut headers, "oq_local=one"));
    assert_eq!(headers[COOKIE], "session=a; other=b");
}

async fn serve_listener(
    bind: IpAddr,
    port: u16,
    app: Router,
) -> Result<(SocketAddr, oneshot::Sender<()>, JoinHandle<()>)> {
    let listener = TcpListener::bind((bind, port))
        .await
        .with_context(|| format!("bind gateway to {bind}:{port}"))?;
    let local_addr = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        let server = axum::serve(listener, app).with_graceful_shutdown(async move {
            let _ = shutdown_rx.await;
        });
        if let Err(error) = server.await {
            warn!(%error, "gateway listener stopped");
        }
    });
    Ok((local_addr, shutdown_tx, task))
}

fn host_without_port(value: &str) -> &str {
    if let Some(rest) = value.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    value.split(':').next().unwrap_or(value)
}

/// True only for IP literals in the loopback range or the name `localhost`.
///
/// Do not replace this with a string prefix check: names such as
/// `127.0.0.1.attacker.example` are valid DNS names and enable DNS rebinding.
pub fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

fn host_header_port(headers: &HeaderMap) -> Option<u16> {
    host_value_port(headers.get(HOST)?.to_str().ok()?)
}

/// Native endpoints are called by the shell document. A browser sends `Origin`
/// for POSTs; it must match the shell origin, not merely any loopback host.
/// This blocks DNS-rebinding pages and cross-site module/app requests even when
/// they somehow obtain the native token.
fn native_origin_allowed(state: &ProxyState, headers: &HeaderMap) -> bool {
    if let Some(site) = headers
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        && (site.eq_ignore_ascii_case("cross-site") || site.eq_ignore_ascii_case("same-site"))
    {
        return false;
    }
    let Some(origin) = headers.get(ORIGIN).and_then(|value| value.to_str().ok()) else {
        return true;
    };
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    if url.scheme() != "http" {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let trusted = host.eq_ignore_ascii_case("127.0.0.1")
        || host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip == state.bind)
        || host.eq_ignore_ascii_case(&state.canonical_host);
    let Some(origin_port) = url.port_or_known_default() else {
        return false;
    };
    trusted && Some(origin_port) == host_header_port(headers)
}

fn listener_host_allowed(host: &str, bind: IpAddr, shell: bool, canonical_host: &str) -> bool {
    let host = host_without_port(host);
    if let Ok(address) = host.parse::<IpAddr>() {
        // Each listener answers only for the address it is bound to. This
        // stops the shell listener from serving other loopback app origins or
        // arbitrary `*.orqella.localhost` names.
        // macOS app listeners share the shell's IP, but never its cookie host.
        return address == bind && (shell || bind != IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    if host.eq_ignore_ascii_case("localhost") {
        // The shell may also be reached as `localhost`; app listeners only
        // answer for their own address or browser host.
        return shell && bind.is_loopback();
    }
    // App listeners additionally accept the app's browser host (for example
    // `opencode.orqella.local` on macOS). The shell listener has no such alias.
    !shell && host.eq_ignore_ascii_case(canonical_host)
}

fn request_host_allowed(state: &ProxyState, headers: &HeaderMap) -> bool {
    let Some(host) = headers.get(HOST).and_then(|value| value.to_str().ok()) else {
        return false;
    };
    listener_host_allowed(host, state.bind, state.shell, &state.canonical_host)
}

fn native_token_ok(state: &ProxyState, headers: &HeaderMap) -> bool {
    state.manager.live.has_changed().is_ok() && native_identity_ok(state, headers)
}

fn native_identity_ok(state: &ProxyState, headers: &HeaderMap) -> bool {
    headers
        .get("x-orqella-native")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == state.native_token.as_str())
        && native_origin_allowed(state, headers)
}

#[cfg(debug_assertions)]
async fn test_download() -> Response {
    let body = "orqella desktop download test\n".repeat(16 * 1024);
    (
        [
            (CONTENT_TYPE, "text/plain; charset=utf-8"),
            (
                axum::http::header::CONTENT_DISPOSITION,
                "attachment; filename=orqella-download-test.txt",
            ),
        ],
        body,
    )
        .into_response()
}

async fn native_health(State(state): State<Arc<ProxyState>>, headers: HeaderMap) -> Response {
    if !native_token_ok(&state, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    (StatusCode::OK, "ok").into_response()
}

async fn native_app_origin(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    axum::Json(request): axum::Json<AppOriginRequest>,
) -> Response {
    if !native_token_ok(&state, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let canonical_host = if request.canonical_host.trim().is_empty() {
        if request.node == "local" {
            format!("{}.{}", request.mount, state.canonical_host)
        } else {
            format!(
                "{}.{}.{}",
                request.mount, request.node, state.canonical_host
            )
        }
    } else {
        request.canonical_host.trim().to_string()
    };
    match state
        .manager
        .lease(&request.node, &request.mount, &canonical_host)
        .await
    {
        Ok(origin) => axum::Json(serde_json::json!({ "origin": origin })).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            format!("could not allocate app origin: {error:#}"),
        )
            .into_response(),
    }
}

async fn native_notify(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    axum::Json(request): axum::Json<NotificationRequest>,
) -> Response {
    if !native_token_ok(&state, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    send_notification(&state.notification_sender, &request.title, &request.body)
}

fn send_notification(
    sender: &RwLock<Option<NotificationSender>>,
    title: &str,
    body: &str,
) -> Response {
    let title = title.trim();
    let body = body.trim();
    if title.is_empty() || title.chars().count() > 120 || body.chars().count() > 500 {
        return (StatusCode::BAD_REQUEST, "invalid notification payload").into_response();
    }
    let sender = sender.read().expect("notification sender lock").clone();
    let Some(sender) = sender else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    sender(title.to_string(), body.to_string());
    StatusCode::OK.into_response()
}

async fn native_fullscreen(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    axum::Json(request): axum::Json<FullscreenRequest>,
) -> Response {
    if !native_token_ok(&state, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let setter = state
        .fullscreen_setter
        .read()
        .expect("fullscreen setter lock")
        .clone();
    let Some(setter) = setter else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    setter(request.enabled);
    StatusCode::ACCEPTED.into_response()
}

async fn native_shortcut(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    axum::Json(request): axum::Json<FocusShortcut>,
) -> StatusCode {
    if !native_token_ok(&state, &headers) || !headers.contains_key(ORIGIN) {
        return StatusCode::FORBIDDEN;
    }
    let creator = state
        .manager
        .shortcut_creator
        .read()
        .expect("shortcut lock")
        .clone();
    let Some(creator) = creator else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    match tokio::task::spawn_blocking(move || creator(request)).await {
        Ok(Ok(true)) => StatusCode::CREATED,
        Ok(Ok(false)) => StatusCode::NO_CONTENT,
        _ => StatusCode::BAD_REQUEST,
    }
}

async fn native_settings(State(state): State<Arc<ProxyState>>, headers: HeaderMap) -> Response {
    if !native_identity_ok(&state, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let opener = state
        .settings_opener
        .read()
        .expect("settings opener lock")
        .clone();
    let Some(opener) = opener else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    opener();
    StatusCode::ACCEPTED.into_response()
}

async fn native_shim(
    Path(token): Path<String>,
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
) -> Response {
    if token != state.native_token.as_str() || !native_origin_allowed(&state, &headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let script = include_str!("adapter.js")
        .replace(
            "__PRIVATE_BROWSER__",
            if state.upstream.dial.is_some() {
                "yes"
            } else {
                "no"
            },
        )
        .replace("__NATIVE_TOKEN__", &state.native_token)
        .replace(
            "__SHORTCUT__",
            if state
                .manager
                .shortcut_creator
                .read()
                .expect("shortcut lock")
                .is_some()
            {
                if cfg!(target_os = "linux") {
                    "linux"
                } else {
                    "desktop"
                }
            } else {
                ""
            },
        )
        .replace(
            "__LOCAL_SERVICE__",
            if state.manager.local_desktop() {
                "yes"
            } else {
                "no"
            },
        )
        .replace(
            "__APP_VIEW__",
            if state.manager.views.enabled() {
                "yes"
            } else {
                "no"
            },
        );
    (
        [
            (CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (CACHE_CONTROL, "no-store"),
        ],
        script,
    )
        .into_response()
}

/// Path-only app surfaces share the shell cookie jar and are never served
/// through the desktop shell listener. Full apps must use a leased app origin.
fn is_same_origin_app_path(path: &str) -> bool {
    if path == "/p" || path.starts_with("/p/") {
        return true;
    }
    let Some(rest) = path.strip_prefix("/n/") else {
        return false;
    };
    let mut parts = rest.split('/');
    let _node = parts.next();
    parts.next() == Some("p")
}

fn shell_document(path: &str) -> bool {
    matches!(path, "/" | "/index.html" | "/__orqella/recovery")
        || path
            .strip_prefix("/__orqella/ui/")
            .is_some_and(|key| !key.is_empty() && !key.contains('/'))
}

fn unavailable(state: &ProxyState, document: bool) -> Response {
    if state.manager.local_desktop() && document {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [
                (CACHE_CONTROL, "no-store"),
                (CONTENT_TYPE, "text/html; charset=utf-8"),
                (CONTENT_SECURITY_POLICY, "default-src 'none'; script-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'"),
            ],
            format!(
                r#"<!doctype html><html lang="en"><title>Orqella Desktop</title><script src="{}" data-offline></script><body><h1>Local service disconnected</h1></body></html>"#,
                state.shim_path
            ),
        )
            .into_response();
    }
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

async fn proxy(State(state): State<Arc<ProxyState>>, mut request: Request) -> Response {
    if state.shell && is_same_origin_app_path(request.uri().path()) {
        return (
            StatusCode::FORBIDDEN,
            "full applications must use an isolated app origin",
        )
            .into_response();
    }
    if !request_host_allowed(&state, request.headers()) {
        return (StatusCode::MISDIRECTED_REQUEST, "unrecognized gateway Host").into_response();
    }
    if matches!(request.method(), &Method::CONNECT | &Method::TRACE) {
        return (StatusCode::METHOD_NOT_ALLOWED, "method is not proxied").into_response();
    }
    if let Some(prefix) = &state.session_prefix {
        forward_shell_session(request.headers_mut(), prefix);
    }
    let is_websocket = request
        .headers()
        .get(UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    if is_websocket {
        let (mut parts, body) = request.into_parts();
        let ws = match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
            Ok(ws) => ws,
            Err(_) => {
                return (StatusCode::BAD_REQUEST, "invalid WebSocket upgrade").into_response();
            }
        };
        request = Request::from_parts(parts, body);
        return proxy_websocket(state, ws, request).await;
    }
    let mut live = state.manager.live.clone();
    let document =
        state.shell && request.method() == Method::GET && shell_document(request.uri().path());
    tokio::select! {
        biased;
        _ = live.changed() => unavailable(&state, document),
        response = proxy_http(state.clone(), request) => response,
    }
}

async fn proxy_http(state: Arc<ProxyState>, request: Request) -> Response {
    let request_host = request
        .headers()
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let local_origin = request_host.as_ref().map(|value| format!("http://{value}"));
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    let view = (!state.shell)
        .then(|| {
            state
                .manager
                .views
                .request(local_origin.as_deref()?, &parts.uri, &parts.headers)
        })
        .flatten();
    let is_shell_document = shell_document(path);
    let exchange = state.shell
        && parts.method == Method::POST
        && matches!(
            path,
            "/__orqella/native-session" | "/__orqella/tailnet-session"
        );
    let mut native_reconnect = None;
    if state.shell
        && let Some(watch) = &state.manager.remote
    {
        // A paired session must not silently fall back to browser identity.
        let paired_exchange =
            exchange && watch.paired_proof.is_some() && path == "/__orqella/tailnet-session";
        if paired_exchange && !parts.headers.contains_key("x-orqella-reconnect") {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        if is_shell_document || exchange {
            let allowed = match watch.check().await {
                SessionHealth::Active => !paired_exchange,
                SessionHealth::ReconnectRequired => {
                    let matches = {
                        let current = watch.current.lock().await;
                        parts
                            .headers
                            .get(COOKIE)
                            .is_some_and(|v| v == current.cookie.as_str())
                    };
                    if matches
                        && paired_exchange
                        && let Some(proof) = &watch.paired_proof
                    {
                        if !native_origin_allowed(&state, &parts.headers)
                            || !parts.headers.get("x-orqella").is_some_and(|v| v == "1")
                        {
                            return StatusCode::FORBIDDEN.into_response();
                        }
                        let Ok(code) = proof().await else {
                            return StatusCode::FORBIDDEN.into_response();
                        };
                        native_reconnect = Some(code);
                    }
                    matches
                        && (!exchange
                            || (path == "/__orqella/tailnet-session"
                                && parts.headers.contains_key("x-orqella-reconnect")))
                }
                _ => false,
            };
            if !allowed {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(CACHE_CONTROL, "no-store")],
                    "Desktop is verifying the saved hub. Open connection settings to switch hubs.",
                )
                    .into_response();
            }
        }
    }
    let path = if native_reconnect.is_some() {
        "/__orqella/native-session"
    } else {
        parts
            .uri
            .path_and_query()
            .map(|value| value.as_str())
            .unwrap_or("/")
    };
    let url = format!("{}{}", state.upstream.http_base(), path);
    let method = parts.method.clone();
    let status_cookie = if state.shell
        && state.manager.remote.is_some()
        && matches!(
            (&method, parts.uri.path()),
            (&Method::GET, "/__orqella/session") | (&Method::POST, "/api/v1/shell/products")
        ) {
        parts.headers.get(COOKIE).cloned()
    } else {
        None
    };

    let mut headers = parts.headers;
    clean_request_headers(&mut headers);
    if status_cookie.is_some() {
        headers.insert(
            axum::http::header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
    }
    if native_reconnect.is_some() {
        headers.remove(axum::http::header::CONTENT_LENGTH);
        headers.remove(CONTENT_TYPE);
        headers.remove(axum::http::header::CONTENT_ENCODING);
    }
    let host = HeaderValue::from_str(&state.upstream_host)
        .unwrap_or_else(|_| HeaderValue::from_static("invalid.localhost"));
    headers.insert(HOST, host);
    if !state.shell {
        rewrite_app_origin_headers(
            &mut headers,
            &state.upstream_origin,
            request_host.as_deref(),
        );
    }

    let mut upstream = state.client.request(method.clone(), url).headers(headers);
    if let Some(code) = native_reconnect {
        upstream = upstream.json(&serde_json::json!({ "code": code }));
    } else if !matches!(method, Method::GET | Method::HEAD) {
        let stream = body.into_data_stream();
        upstream = upstream.body(reqwest::Body::wrap_stream(stream));
    }

    let response = match if let Some(dial) = &state.upstream.dial {
        stream_request(dial.as_ref(), upstream).await
    } else {
        upstream.send().await.map_err(Into::into)
    } {
        Ok(response) => response,
        Err(error) => {
            // The failed URL may contain a launch code or a login handoff.
            debug!("gateway upstream request failed");
            // A refused local TCP connection means the listener is gone.
            // Do not forward the old document's requests to its successor.
            // HTTP failures and timeouts are not evidence of a restart.
            if state.manager.local_desktop() && connection_refused(error.as_ref()) {
                state.manager.retire();
                return unavailable(
                    &state,
                    state.shell && is_shell_document && method == Method::GET,
                );
            }
            return (
                StatusCode::BAD_GATEWAY,
                "orqella gateway could not reach the hub",
            )
                .into_response();
        }
    };

    let status = response.status();
    let mut headers = response.headers().clone();
    if exchange
        && status.is_success()
        && let Some(watch) = &state.manager.remote
    {
        watch.observe_exchange(&headers).await;
    }
    clean_response_headers(&mut headers);
    if !state.shell {
        if let Some(view) = view {
            state.manager.views.rewrite(view, &mut headers);
        }
        rewrite_app_response_headers(
            &mut headers,
            local_origin.as_deref(),
            state.upstream.scheme(),
            &state.upstream_canonical_host,
            state.upstream.canonical_port,
            &state.shell_origin,
        );
    } else {
        rewrite_location_header(
            &mut headers,
            local_origin.as_deref(),
            state.upstream.scheme(),
            &state.upstream_canonical_host,
            state.upstream.canonical_port,
        );
        rewrite_cookie_headers(&mut headers, state.session_prefix.as_deref());
    }

    // Either a session read or a publisher change can report sign-out. Save
    // it before the WebView sees the reply, even with chunked Serve framing.
    // Larger registry replies continue streaming without buffering the tree.
    if let Some(watch) = &state.manager.remote
        && let Some(cookie) = status_cookie.as_ref().and_then(|c| c.to_str().ok())
        && status == StatusCode::OK
        && response.content_length().is_none_or(|len| len <= 16384)
    {
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let Ok(chunk) = chunk else {
                return StatusCode::BAD_GATEWAY.into_response();
            };
            if bytes.len() + chunk.len() > 16384 {
                let mut live = state.manager.live.clone();
                let prefix = futures_util::stream::iter([Ok(bytes::Bytes::from(bytes)), Ok(chunk)]);
                let body = Body::from_stream(prefix.chain(stream).take_until(async move {
                    let _ = live.changed().await;
                }));
                return (status, headers, body).into_response();
            }
            bytes.extend_from_slice(&chunk);
        }
        if serde_json::from_slice::<serde_json::Value>(&bytes).is_ok_and(|s| {
            s["reconnect_required"] == true && (method == Method::GET || s["signed_out"] == true)
        }) {
            watch
                .observe_status(cookie, SessionHealth::ReconnectRequired)
                .await;
        }
        return (status, headers, bytes).into_response();
    }

    if state.shell && is_shell_document {
        let is_html = headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().starts_with("text/html"));
        if is_html {
            let bytes = match response.bytes().await {
                Ok(bytes) => bytes,
                Err(_) => {
                    return (
                        StatusCode::BAD_GATEWAY,
                        "orqella gateway could not read the shell",
                    )
                        .into_response();
                }
            };
            let mut html = String::from_utf8_lossy(&bytes).to_string();
            let shim = format!("<script src=\"{}\"></script>", state.shim_path);
            // Preserve standards mode without depending on a particular
            // entry script, quote style, body element or framework.
            let offset = if html
                .trim_start()
                .get(..9)
                .is_some_and(|s| s.eq_ignore_ascii_case("<!doctype"))
            {
                html.find('>').map_or(0, |i| i + 1)
            } else {
                0
            };
            html.insert_str(offset, &shim);
            rewrite_shell_csp(&mut headers, &state);
            headers.remove("content-length");
            let mut output = Response::new(Body::from(html));
            *output.status_mut() = status;
            *output.headers_mut() = headers;
            return output;
        }
    }

    let mut live = state.manager.live.clone();
    let body = Body::from_stream(response.bytes_stream().take_until(async move {
        let _ = live.changed().await;
    }));
    let mut output = Response::new(body);
    *output.status_mut() = status;
    *output.headers_mut() = headers;
    output
}

fn connection_refused(mut error: &(dyn std::error::Error + 'static)) -> bool {
    loop {
        if let Some(io) = error.downcast_ref::<std::io::Error>() {
            return io.kind() == std::io::ErrorKind::ConnectionRefused;
        }
        let Some(source) = error.source() else {
            return false;
        };
        error = source;
    }
}

async fn proxy_websocket(
    state: Arc<ProxyState>,
    ws: WebSocketUpgrade,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let request_host = parts
        .headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let path = parts
        .uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or("/")
        .to_string();
    let mut headers = parts.headers;
    clean_request_headers(&mut headers);
    let host = HeaderValue::from_str(&state.upstream_host)
        .unwrap_or_else(|_| HeaderValue::from_static("invalid.localhost"));
    headers.insert(HOST, host);
    if !state.shell {
        rewrite_app_origin_headers(
            &mut headers,
            &state.upstream_origin,
            request_host.as_deref(),
        );
    }
    let Ok(mut upstream_request) =
        format!("{}{}", state.upstream.ws_base(), path).into_client_request()
    else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    upstream_request.headers_mut().extend(headers);
    if let Some(dial) = &state.upstream.dial {
        let mut live = state.manager.live.clone();
        let connect = async {
            let io = dial.open().await?;
            Ok::<_, anyhow::Error>(tokio_tungstenite::client_async(upstream_request, io).await?)
        };
        return tokio::select! {
            biased;
            _ = live.changed() => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            result = tokio::time::timeout(Duration::from_secs(15), connect) => match result {
                Ok(Ok((upstream, response))) => upgrade(ws, live, upstream, response),
                Ok(Err(error)) => {
                    if let Some(tokio_tungstenite::tungstenite::Error::Http(response))=error.downcast_ref::<tokio_tungstenite::tungstenite::Error>() {
                        debug!(status=%response.status(),"private WebSocket rejected by hub");
                    } else {
                        debug!("private WebSocket could not establish a stream");
                    }
                    StatusCode::BAD_GATEWAY.into_response()
                },
                Err(_) => StatusCode::GATEWAY_TIMEOUT.into_response(),
            }
        };
    }
    // The hub may reject a module grant or wait for a peer application.
    // Never announce Open to the WebView before its response arrives.
    let mut live = state.manager.live.clone();
    let (upstream, response) = tokio::select! {
        biased;
        _ = live.changed() => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        result = tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async_tls_with_config(
                upstream_request, None, false, state.upstream.ws_connector(),
            ),
        ) => match result {
            Ok(Ok(pair)) => pair,
            Ok(Err(error)) => {
                if state.manager.local_desktop() && connection_refused(&error) {
                    state.manager.retire();
                }
                return StatusCode::BAD_GATEWAY.into_response();
            },
            Err(_) => return StatusCode::GATEWAY_TIMEOUT.into_response(),
        },
    };
    upgrade(ws, live, upstream, response)
}

fn upgrade<S: Stream + 'static>(
    mut ws: WebSocketUpgrade,
    mut live: tokio::sync::watch::Receiver<()>,
    upstream: tokio_tungstenite::WebSocketStream<S>,
    response: tokio_tungstenite::tungstenite::handshake::client::Response,
) -> Response {
    let mut selected = response.headers().get_all(SEC_WEBSOCKET_PROTOCOL).iter();
    if let Some(protocol) = selected.next() {
        if selected.next().is_some() || !ws.requested_protocols().any(|offer| offer == protocol) {
            return StatusCode::BAD_GATEWAY.into_response();
        }
        ws.set_selected_protocol(protocol.clone());
    }
    // Upgraded sockets outlive the listener unless explicitly cancelled.
    ws.on_upgrade(move |client| async move {
        tokio::select! {
            biased;
            _ = live.changed() => {},
            result = bridge_websocket(client, upstream) => {
                if result.is_err() {
                    debug!("gateway WebSocket bridge ended");
                }
            }
        }
    })
}

async fn bridge_websocket<S: Stream>(
    mut client: WebSocket,
    mut upstream: tokio_tungstenite::WebSocketStream<S>,
) -> Result<()> {
    loop {
        tokio::select! {
            message = client.next() => {
                let Some(message) = message else { break; };
                let message = message.context("read client WebSocket message")?;
                let outbound = to_upstream_message(message);
                if outbound.is_close() {
                    finish_close(client.flush(), upstream, outbound, UpstreamMessage::is_close).await;
                    break;
                }
                upstream.send(outbound).await.context("write upstream WebSocket message")?;
            }
            message = upstream.next() => {
                let Some(message) = message else { break; };
                let message = message.context("read upstream WebSocket message")?;
                let outbound = to_client_message(message);
                if matches!(outbound, ClientMessage::Close(_)) {
                    finish_close(upstream.flush(), client, outbound, |m| matches!(m, ClientMessage::Close(_))).await;
                    break;
                }
                client.send(outbound).await.context("write client WebSocket message")?;
            }
        }
    }
    Ok(())
}

// The initiating socket has queued a reply. Flush it even if the other
// end stalls, and keep the other socket alive for its Close response only.
// Gateway withdrawal cancels this wait immediately.
async fn finish_close<M, E>(
    acknowledge: impl Future,
    mut peer: impl futures_util::Sink<M> + futures_util::Stream<Item = Result<M, E>> + Unpin,
    close: M,
    is_close: impl Fn(&M) -> bool,
) {
    let handshake = async {
        if peer.send(close).await.is_ok() {
            while let Some(Ok(message)) = peer.next().await {
                if is_close(&message) {
                    break;
                }
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(acknowledge, handshake)
    })
    .await;
}

fn to_upstream_message(message: ClientMessage) -> UpstreamMessage {
    match message {
        ClientMessage::Text(value) => UpstreamMessage::Text(value.as_str().into()),
        ClientMessage::Binary(value) => UpstreamMessage::Binary(value),
        ClientMessage::Ping(value) => UpstreamMessage::Ping(value),
        ClientMessage::Pong(value) => UpstreamMessage::Pong(value),
        ClientMessage::Close(frame) => UpstreamMessage::Close(frame.map(|frame| {
            tokio_tungstenite::tungstenite::protocol::CloseFrame {
                code: frame.code.into(),
                reason: frame.reason.as_str().into(),
            }
        })),
    }
}

fn to_client_message(message: UpstreamMessage) -> ClientMessage {
    match message {
        UpstreamMessage::Text(value) => ClientMessage::Text(value.as_str().into()),
        UpstreamMessage::Binary(value) => ClientMessage::Binary(value),
        UpstreamMessage::Ping(value) => ClientMessage::Ping(value),
        UpstreamMessage::Pong(value) => ClientMessage::Pong(value),
        UpstreamMessage::Close(frame) => ClientMessage::Close(frame.map(|frame| CloseFrame {
            code: frame.code.into(),
            reason: frame.reason.as_str().into(),
        })),
        UpstreamMessage::Frame(_) => ClientMessage::Close(None),
    }
}

fn rewrite_location_header(
    headers: &mut HeaderMap,
    local_origin: Option<&str>,
    upstream_scheme: &str,
    canonical_host: &str,
    upstream_port: u16,
) {
    let Some(local_origin) = local_origin else {
        return;
    };
    let Some(value) = headers.get(LOCATION).cloned() else {
        return;
    };
    let Ok(location) = value.to_str() else {
        return;
    };
    let canonical = format!("{upstream_scheme}://{canonical_host}:{upstream_port}");
    let canonical_bare = format!("{upstream_scheme}://{canonical_host}");
    if let Some(path) = location
        .strip_prefix(&canonical)
        .or_else(|| location.strip_prefix(&canonical_bare))
        && (path.is_empty() || path.starts_with(['/', '?', '#']))
    {
        let next = format!("{}{}", local_origin.trim_end_matches('/'), path);
        if let Ok(next) = HeaderValue::from_str(&next) {
            headers.insert(LOCATION, next);
        }
    }
}

/// Only the current gateway's shell cookie belongs on this upstream. Apply
/// before the HTTP/WebSocket split, leaving isolated app cookies alone.
fn forward_shell_session(headers: &mut HeaderMap, prefix: &str) {
    let session = headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(prefix))
        .filter(|token| !token.is_empty())
        .and_then(|token| HeaderValue::from_str(&format!("orqella_session={token}")).ok());
    headers.remove(COOKIE);
    if let Some(session) = session {
        headers.insert(COOKIE, session);
    }
}

/// Cookies from an HTTPS hub carry `Secure`, which a loopback HTTP WebView
/// will not store. Strip `Domain` and `Secure` while preserving `HttpOnly`
/// and `SameSite`.
fn rewrite_cookie_headers(headers: &mut HeaderMap, session_prefix: Option<&str>) {
    let cookies = headers
        .get_all(SET_COOKIE)
        .iter()
        .cloned()
        .collect::<Vec<_>>();
    if cookies.is_empty() {
        return;
    }
    headers.remove(SET_COOKIE);
    for value in cookies {
        let Ok(text) = value.to_str() else {
            continue;
        };
        // A cross-site app grant is partitioned by the embedding dashboard.
        // Removing Secure would make the entire cookie invalid on loopback.
        let partitioned = text
            .split(';')
            .any(|part| part.trim().eq_ignore_ascii_case("partitioned"));
        let mut rebuilt = text
            .split(';')
            .filter(|part| {
                let name = part.trim().to_ascii_lowercase();
                !name.starts_with("domain=") && (partitioned || name != "secure")
            })
            .collect::<Vec<_>>()
            .join(";");
        if let Some(prefix) = session_prefix {
            let Some(rest) = rebuilt.trim_start().strip_prefix("orqella_session=") else {
                continue;
            };
            rebuilt = format!("{prefix}{rest}");
        }
        if let Ok(value) = HeaderValue::from_str(&rebuilt) {
            headers.append(SET_COOKIE, value);
        }
    }
}

fn rewrite_app_response_headers(
    headers: &mut HeaderMap,
    local_origin: Option<&str>,
    upstream_scheme: &str,
    canonical_host: &str,
    upstream_port: u16,
    shell_origin: &str,
) {
    rewrite_location_header(
        headers,
        local_origin,
        upstream_scheme,
        canonical_host,
        upstream_port,
    );
    // Upstream cookies belong to the upstream host. The desktop app origin is
    // a loopback alias, so an explicit Domain or Secure attribute would be
    // rejected by the WebView.
    rewrite_cookie_headers(headers, None);
    constrain_app_frame_ancestors(headers, shell_origin);
    // Keep origins origin-keyed so `document.domain` cannot relax two apps on
    // the same registrable domain (notably `*.orqella.local` on macOS) into
    // one browsing context.
    headers.insert("origin-agent-cluster", HeaderValue::from_static("?1"));
}

/// Only the desktop shell may frame a proxied app. This blocks external sites
/// from framing an app origin that carries the user's app cookies.
fn constrain_app_frame_ancestors(headers: &mut HeaderMap, shell_origin: &str) {
    if shell_origin.is_empty() {
        return;
    }
    let existing = headers
        .get(CONTENT_SECURITY_POLICY)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let mut parts = existing
        .as_deref()
        .map(|value| {
            value
                .split(';')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut found = false;
    for part in &mut parts {
        if part
            .split_whitespace()
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("frame-ancestors"))
        {
            *part = format!("frame-ancestors {shell_origin}");
            found = true;
            break;
        }
    }
    if !found {
        parts.push(format!("frame-ancestors {shell_origin}"));
    }
    if let Ok(value) = HeaderValue::from_str(&parts.join("; ")) {
        headers.insert(CONTENT_SECURITY_POLICY, value);
    }
}

fn rewrite_shell_csp(headers: &mut HeaderMap, state: &ProxyState) {
    let origins = state.app_origins.read().expect("app origin map");
    let mut sources = state
        .csp_app_sources
        .read()
        .expect("csp app sources")
        .clone();
    for origin in origins.values() {
        if let Ok(url) = url::Url::parse(origin) {
            sources.push(format!("http://{}", url.authority()));
        }
    }
    if sources.is_empty() {
        return;
    }
    sources.sort();
    sources.dedup();
    let Some(value) = headers
        .get(CONTENT_SECURITY_POLICY)
        .and_then(|value| value.to_str().ok())
    else {
        return;
    };
    let directive = "frame-src";
    let mut parts = value
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut found = false;
    for part in &mut parts {
        if part.split_whitespace().next() == Some(directive) {
            if part.split_whitespace().any(|source| source == "'none'") {
                *part = directive.to_string();
            }
            for source in &sources {
                if !part.split_whitespace().any(|existing| existing == source) {
                    part.push(' ');
                    part.push_str(source);
                }
            }
            found = true;
            break;
        }
    }
    if !found {
        let mut frame = format!("{directive} 'self'");
        for source in &sources {
            frame.push(' ');
            frame.push_str(source);
        }
        parts.push(frame);
    }
    if let Ok(value) = HeaderValue::from_str(&parts.join("; ")) {
        headers.insert(CONTENT_SECURITY_POLICY, value);
    }
}

fn clean_request_headers(headers: &mut HeaderMap) {
    let connection_headers = headers
        .get(CONNECTION)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for name in [
        HOST.as_str(),
        CONNECTION.as_str(),
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        UPGRADE.as_str(),
        "sec-websocket-key",
        "sec-websocket-version",
        "sec-websocket-extensions",
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-proto",
        "x-forwarded-port",
        "x-orqella-origin",
        "x-orqella-referer",
    ] {
        headers.remove(name);
    }
    for name in connection_headers {
        if let Ok(name) = HeaderName::from_bytes(name.as_bytes()) {
            headers.remove(name);
        }
    }
    // The upstream hub is loopback-only; never let a client supply a proxy
    // route through this process.
    headers.remove("proxy-connection");
}

fn clean_response_headers(headers: &mut HeaderMap) {
    let connection_headers = headers
        .get(CONNECTION)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for name in [
        CONNECTION.as_str(),
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        TRANSFER_ENCODING.as_str(),
        UPGRADE.as_str(),
        "proxy-connection",
    ] {
        headers.remove(name);
    }
    for name in connection_headers {
        if let Ok(name) = HeaderName::from_bytes(name.as_bytes()) {
            headers.remove(name);
        }
    }
}

fn host_value_port(value: &str) -> Option<u16> {
    if let Some(rest) = value.strip_prefix('[') {
        return rest
            .split_once("]:")
            .and_then(|(_, port)| port.parse().ok());
    }
    value
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse().ok())
}

fn origin_matches_request_host(origin: &str, request_host: &str) -> bool {
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    host.eq_ignore_ascii_case(host_without_port(request_host))
        && url.port_or_known_default() == host_value_port(request_host)
}

/// Rewrite the app's Origin/Referer to the canonical upstream origin only for
/// requests that originate from the local app origin. Cross-site requests keep
/// their real Origin/Referer so the app's own CSRF/CSWSH checks still work.
fn rewrite_app_origin_headers(
    headers: &mut HeaderMap,
    upstream_origin: &str,
    request_host: Option<&str>,
) {
    if let Some(origin) = headers.get(ORIGIN).cloned() {
        headers.insert("x-orqella-origin", origin);
    }
    if let Some(referer) = headers.get(REFERER).cloned() {
        headers.insert("x-orqella-referer", referer);
    }

    let same_origin = headers
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.eq_ignore_ascii_case("same-origin") || value.eq_ignore_ascii_case("none")
        });
    let origin_matches = headers
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
        .zip(request_host)
        .is_some_and(|(origin, request_host)| origin_matches_request_host(origin, request_host));
    if !(same_origin || origin_matches) {
        return;
    }

    if headers.contains_key(ORIGIN)
        && let Ok(value) = HeaderValue::from_str(upstream_origin)
    {
        headers.insert(ORIGIN, value);
    }
    if headers.contains_key(REFERER)
        && let Ok(value) = HeaderValue::from_str(&format!("{upstream_origin}/"))
    {
        headers.insert(REFERER, value);
    }
}

/// Unused imports kept out of the public surface until the app lease is added.
#[allow(dead_code)]
fn _header_name(value: &'static str) -> HeaderName {
    HeaderName::from_static(value)
}

/// True when a header should not be forwarded across the gateway.
pub fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// Return true when the request is safe to forward to the configured upstream.
///
/// The shell listener is bound to a loopback address and serves only that
/// origin; app hostnames are served by dedicated app listeners.
pub fn host_is_allowed(host: &str, shell_host: &str, _port: u16) -> bool {
    let host = host_without_port(host);
    is_loopback_host(host) || host.eq_ignore_ascii_case(shell_host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::CONTENT_LENGTH;
    use axum::routing::get;
    use axum::{Router, extract::ws::Message};
    use proptest::prelude::*;
    use std::time::Duration;

    async fn get_app_origin(client: &reqwest::Client, origin: &str) -> reqwest::Response {
        let url = url::Url::parse(origin).expect("app origin URL");
        let host = url.host_str().expect("app origin host");
        if host.starts_with("127.") || host == "localhost" {
            return client.get(origin).send().await.expect("app origin request");
        }
        // The app host is normally supplied by the daemon's managed hosts
        // entries. Tests avoid requiring /etc/hosts by dialing loopback and
        // sending the canonical Host header directly.
        let port = url.port().expect("app origin port");
        client
            .get(format!("http://127.0.0.1:{port}/"))
            .header(HOST, format!("{host}:{port}"))
            .send()
            .await
            .expect("app origin request")
    }

    async fn start_fake_hub() -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let app = Router::new()
            .route("/", get(|headers: HeaderMap| async move {
                let host = headers
                    .get(HOST)
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or("missing")
                    .to_string();
                (
                    [
                        (CONTENT_TYPE, "text/html; charset=utf-8"),
                        (
                            CONTENT_SECURITY_POLICY,
                            "default-src 'self'; frame-src 'self' http://*.orqella.localhost:*",
                        ),
                    ],
                    format!(
                        "<html><body>host={host}<script src=\"/assets/_shell/abc/app.js?v=1\"></script></body></html>"
                    ),
                )
            }))
            .route("/__orqella/ui/{key}", get(|| async {
                axum::response::Html("<!DOCTYPE html><SCRIPT type=module src='/alternate.js'></SCRIPT><main></main>")
            }))
            .route("/__orqella/recovery", get(|| async {
                axum::response::Html("<script defer src='/__orqella/control.js'></script>")
            }))
            .route("/m/demo/", get(|| async {
                axum::response::Html("<script src='/sdk/orqella.js'></script>")
            }))
            .route("/event", get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    "data: hello\n\n",
                )
            }))
            .route("/soak/event", get(|| async {
                let stream = futures_util::stream::unfold(0u32, |count| async move {
                    if count >= 30 {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let item = Ok::<_, std::convert::Infallible>(format!("data: tick {count}\n\n"));
                    Some((item, count + 1))
                });
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    Body::from_stream(stream),
                )
            }))
            .route("/ws", get(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    while let Some(Ok(message)) = socket.recv().await {
                        if let Message::Text(text) = message {
                            let _ = socket.send(Message::Text(text)).await;
                        }
                    }
                })
            }));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (addr, task)
    }

    #[test]
    fn maps_localhost_app_hosts_to_mdns_names() {
        assert_eq!(
            macos_browser_host("opencode.orqella.localhost"),
            "opencode.orqella.local"
        );
        assert_eq!(
            macos_browser_host("opencode.laptop.orqella.localhost"),
            "opencode.laptop.orqella.local"
        );
        let app = "edit.orqella.localhost";
        assert_eq!(
            app_browser_host([127, 0, 0, 2].into(), app, Some("hub-123"), 8),
            "edit.hub-123.orqella.local"
        );
        assert_eq!(
            app_browser_host([127, 0, 1, 2].into(), app, None, 0),
            "app-2.orqella-app.local"
        );
        assert_eq!(
            app_browser_host([127, 8, 2, 2].into(), app, None, 8),
            "peer-8-2.orqella-app.local"
        );
        assert!(!listener_host_allowed(
            "127.0.0.1:19477",
            [127, 0, 0, 1].into(),
            false,
            "peer-8-2.orqella-app.local"
        ));
    }

    #[test]
    fn accepts_shell_and_loopback_hosts() {
        assert!(host_is_allowed(
            "orqella.localhost:19477",
            "orqella.localhost",
            19477
        ));
        assert!(host_is_allowed(
            "127.0.0.1:19477",
            "orqella.localhost",
            19477
        ));
        assert!(!host_is_allowed(
            "opencode.orqella.localhost:19477",
            "orqella.localhost",
            19477
        ));
        assert!(!host_is_allowed(
            "evil.example:19477",
            "orqella.localhost",
            19477
        ));
    }

    #[test]
    fn listener_hosts_are_scoped_to_the_listener() {
        let shell_bind = IpAddr::from([127, 0, 0, 1]);
        assert!(listener_host_allowed(
            "127.0.0.1:19477",
            shell_bind,
            true,
            "orqella.localhost"
        ));
        assert!(!listener_host_allowed(
            "opencode.orqella.localhost:19477",
            shell_bind,
            true,
            "orqella.localhost"
        ));
        assert!(!listener_host_allowed(
            "127.0.0.2:19477",
            shell_bind,
            true,
            "orqella.localhost"
        ));
        let app_bind = IpAddr::from([127, 0, 0, 2]);
        assert!(listener_host_allowed(
            "127.0.0.2:19477",
            app_bind,
            false,
            "opencode.orqella.localhost"
        ));
        assert!(listener_host_allowed(
            "opencode.orqella.localhost:19477",
            app_bind,
            false,
            "opencode.orqella.localhost"
        ));
    }

    #[test]
    fn same_origin_app_paths_are_identified() {
        assert!(is_same_origin_app_path("/p/opencode/"));
        assert!(is_same_origin_app_path("/n/laptop/p/opencode/"));
        assert!(!is_same_origin_app_path("/n/laptop/m/opencode/"));
        assert!(!is_same_origin_app_path("/api/v1/info"));
        assert!(!is_same_origin_app_path("/pfoo"));
    }

    #[test]
    fn app_origin_csp_sources_cover_the_allocation_namespace() {
        let sources = app_origin_frame_sources(19477, 0, 2);
        #[cfg(not(target_os = "macos"))]
        {
            assert!(sources.contains(&"http://127.0.2.2:19477".to_string()));
            assert!(sources.contains(&"http://127.0.254.2:19477".to_string()));
            assert!(!sources.iter().any(|s| s.starts_with("http://127.0.0.")));
            assert_eq!(sources.len(), 253);
            let private = app_origin_frame_sources(19477, 128, 4);
            assert!(private.contains(&"http://127.128.2.4:19477".to_string()));
            assert!(!private.contains(&"http://127.128.2.2:19477".to_string()));
            let length = sources.iter().map(|source| source.len() + 1).sum::<usize>();
            assert!(length < 8192, "frame-src is too large: {length} bytes");
        }
        #[cfg(target_os = "macos")]
        assert_eq!(sources, vec!["http://*.orqella-app.local:*".to_string()]);
    }

    #[test]
    fn strips_hop_by_hop_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(CONNECTION, HeaderValue::from_static("close"));
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("4"));
        clean_response_headers(&mut headers);
        assert!(!headers.contains_key(CONNECTION));
        assert!(headers.contains_key(CONTENT_LENGTH));
    }
    #[tokio::test]
    async fn proxies_http_sse_and_websocket() {
        let (upstream_addr, upstream_task) = start_fake_hub().await;
        let gateway = Gateway::start(GatewayConfig {
            bind: IpAddr::from([127, 0, 0, 1]),
            port: 0,
            shell_host: "orqella.localhost".into(),
            upstream: Upstream::http("orqella.localhost", "127.0.0.1", upstream_addr.port()),
            app_origins: Vec::new(),
            origin_namespace: 0,
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let body = client
            .get(gateway.base_url.clone())
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(body.contains("host=orqella.localhost:"), "{body}");

        let event = client
            .get(format!("{}event", gateway.base_url))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(event.contains("data: hello"));

        let ws_url = format!("ws://{}/ws", gateway.local_addr);
        let (mut socket, _) = tokio_tungstenite::connect_async(ws_url).await.unwrap();
        socket
            .send(tokio_tungstenite::tungstenite::Message::Text("ping".into()))
            .await
            .unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(3), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            reply,
            tokio_tungstenite::tungstenite::Message::Text("ping".into())
        );

        let mut stream = client
            .get(format!("{}soak/event", gateway.base_url))
            .send()
            .await
            .unwrap()
            .bytes_stream();
        assert!(stream.next().await.unwrap().is_ok());
        tokio::time::timeout(Duration::from_secs(2), async {
            gateway.stop().await;
            assert!(!matches!(
                socket.next().await,
                Some(Ok(tokio_tungstenite::tungstenite::Message::Text(_)))
            ));
            assert!(!matches!(stream.next().await, Some(Ok(_))));
        })
        .await
        .expect("gateway withdrawal must close live sockets and streams");
        upstream_task.abort();
    }

    #[tokio::test]
    async fn verified_gateway_tracks_webview_proof_and_preserves_explicit_reconnect() {
        use std::sync::atomic::AtomicU8;
        let phase = Arc::new(AtomicU8::new(0));
        let observed = phase.clone();
        let app = Router::new()
            .route("/", get(|| async { "dashboard" }))
            .route("/healthz", get(|| async { "ok" }))
            .route(
                "/api/v1/shell/products",
                post(|headers: HeaderMap, body: String| async move {
                    assert_eq!(headers["accept-encoding"], "identity");
                    let reply = if body == "large" {
                        "x".repeat(32000)
                    } else {
                        r#"{"ok":true,"signed_out":true,"reconnect_required":true}"#.to_owned()
                    };
                    Body::from_stream(futures_util::stream::iter([
                        Ok::<_, std::io::Error>(reply[..12].to_owned()),
                        Ok(reply[12..].to_owned()),
                    ]))
                }),
            )
            .route(
                "/__orqella/session",
                get(move |headers: HeaderMap| {
                    let phase = observed.load(Ordering::SeqCst);
                    async move {
                        let cookie = headers[COOKIE].to_str().unwrap();
                        let active = match phase {
                            0 => cookie == "orqella_session=probe",
                            1 => cookie == "orqella_session=webview",
                            3 => cookie == "orqella_session=fresh",
                            _ => false,
                        };
                        axum::Json(serde_json::json!({
                            "privileged":active,"tailnet":true,
                            "reconnect_required":phase == 2 && cookie == "orqella_session=webview"
                        }))
                    }
                }),
            )
            .route(
                "/__orqella/native-session",
                post(|headers: HeaderMap, body: String| async move {
                    if !headers.contains_key(COOKIE) {
                        return (
                            [(SET_COOKIE, "orqella_session=webview; HttpOnly; Secure")],
                            "ok",
                        );
                    }
                    assert_eq!(headers[COOKIE], "orqella_session=webview");
                    assert_eq!(headers["x-orqella-reconnect"], "confirmed");
                    assert_eq!(headers[CONTENT_TYPE], "application/json");
                    assert_eq!(body, r#"{"code":"new-private-code"}"#);
                    (
                        [(SET_COOKIE, "orqella_session=fresh; HttpOnly; Secure")],
                        "ok",
                    )
                }),
            );
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let changes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let store = changes.clone();
        let gateway = Gateway::start_inner(
            GatewayConfig {
                port: 0,
                upstream: Upstream::http("orqella.localhost", "127.0.0.1", port),
                ..GatewayConfig::local(0)
            },
            Some(RemoteSession {
                probe_cookie: "orqella_session=probe".into(),
                confirmation: Arc::new(move |required| {
                    store.lock().unwrap().push(required);
                    Box::pin(async { Ok(()) })
                }),
                paired_proof: Some(Arc::new(|| {
                    Box::pin(async { Ok("new-private-code".into()) })
                })),
            }),
            None,
        )
        .await
        .unwrap();
        let watch = gateway.session_watch().unwrap();
        let client = reqwest::Client::new();
        let base = &gateway.base_url;
        assert_eq!(watch.check().await, SessionHealth::Active);
        let session = client
            .post(format!("{base}__orqella/native-session"))
            .send()
            .await
            .unwrap();
        let cookie = session.headers()[SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        phase.store(1, Ordering::SeqCst);
        assert_eq!(watch.check().await, SessionHealth::Active);
        let change = || {
            client
                .post(format!("{base}api/v1/shell/products"))
                .header(COOKIE, cookie)
                .header("accept-encoding", "gzip")
        };
        assert_eq!(
            change()
                .body("large")
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "x".repeat(32000)
        );
        assert!(changes.lock().unwrap().is_empty());
        let receipt = change()
            .body("revoke")
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        assert_eq!(receipt["signed_out"], true);
        assert_eq!(*changes.lock().unwrap(), [true]);
        phase.store(2, Ordering::SeqCst);
        let status = client
            .get(format!("{base}__orqella/session"))
            .header(COOKIE, cookie)
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        assert_eq!(status["reconnect_required"], true);
        assert_eq!(*changes.lock().unwrap(), [true]);
        phase.store(4, Ordering::SeqCst);
        assert_eq!(watch.check().await, SessionHealth::Lost);
        assert!(watch.requires_confirmation().await);
        phase.store(2, Ordering::SeqCst);
        assert_eq!(watch.check().await, SessionHealth::ReconnectRequired);
        assert!(watch.requires_confirmation().await);
        assert_eq!(
            client.get(base).send().await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            client
                .get(base)
                .header(COOKIE, cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let exchange = || {
            client
                .post(format!("{base}__orqella/tailnet-session"))
                .header(COOKIE, cookie)
                .header("x-orqella", "1")
        };
        assert_eq!(
            exchange().send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            exchange()
                .header("x-orqella-reconnect", "confirmed")
                .body("discarded")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        phase.store(3, Ordering::SeqCst);
        assert_eq!(watch.check().await, SessionHealth::Active);
        watch
            .observe_status("orqella_session=webview", SessionHealth::ReconnectRequired)
            .await;
        assert!(!watch.requires_confirmation().await);
        assert_eq!(*changes.lock().unwrap(), [true, false]);
        phase.store(4, Ordering::SeqCst);
        assert_eq!(
            client
                .get(format!("{base}healthz"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(watch.check().await, SessionHealth::Lost);
        assert_eq!(
            client.get(base).send().await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        gateway.stop().await;
        task.abort();
    }

    #[tokio::test]
    async fn exposes_isolated_app_origin_and_shell_shim() {
        let (upstream_addr, upstream_task) = start_fake_hub().await;
        let gateway = Gateway::start(GatewayConfig {
            bind: IpAddr::from([127, 0, 0, 1]),
            port: 0,
            shell_host: "orqella.localhost".into(),
            upstream: Upstream::http("orqella.localhost", "127.0.0.1", upstream_addr.port()),
            app_origins: vec![AppOriginConfig::local(
                IpAddr::from([127, 0, 0, 2]),
                "opencode",
                "opencode.orqella.localhost",
            )],
            origin_namespace: 0,
        })
        .await
        .unwrap();
        let app_origin = gateway
            .app_origin(IpAddr::from([127, 0, 0, 2]))
            .await
            .expect("app origin");
        let client = reqwest::Client::new();
        let body = client
            .get(&app_origin)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(body.contains("host=opencode.orqella.localhost:"), "{body}");
        let shell = client.get(gateway.base_url.clone()).send().await.unwrap();
        let csp = shell
            .headers()
            .get(CONTENT_SECURITY_POLICY)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(
            csp.contains(app_origin.trim_end_matches('/')),
            "origin {app_origin} missing from CSP: {csp}"
        );
        let html = shell.text().await.unwrap();
        assert!(!html.contains("__orqella_native_marker"));
        for path in ["__orqella/ui/alternate", "__orqella/recovery", "m/demo/"] {
            let document = client
                .get(format!("{}{path}", gateway.base_url))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            if path == "m/demo/" {
                assert!(!document.contains(gateway.shim_path()));
            } else {
                let start = document
                    .strip_prefix("<!DOCTYPE html>")
                    .unwrap_or(&document);
                assert!(start.starts_with(&format!("<script src=\"{}\"", gateway.shim_path())));
            }
        }
        assert!(
            html.find(gateway.shim_path()).unwrap()
                < html.find("/assets/_shell/abc/app.js?v=1").unwrap(),
            "{html}"
        );
        let shim = client
            .get(format!(
                "{}{}",
                gateway.base_url,
                gateway.shim_path().trim_start_matches('/')
            ))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(shim.contains("OrqellaClient"));
        assert!(!shim.contains("window.__ORQELLA_NATIVE_TOKEN"));
        assert!(!shim.contains("__orqella_open_window"), "{shim}");
        assert!(!shim.contains("Open app in a window"), "{shim}");
        let token = shim
            .split("const nativeToken = \"")
            .nth(1)
            .and_then(|value| value.split('"').next())
            .unwrap();
        let health = client
            .get(format!("{}__orqella/native/health", gateway.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(health.status(), reqwest::StatusCode::FORBIDDEN);
        let health = client
            .get(format!("{}__orqella/native/health", gateway.base_url))
            .header("x-orqella-native", token)
            .send()
            .await
            .unwrap();
        assert!(health.status().is_success());

        gateway.stop().await;
        upstream_task.abort();
    }
    #[test]
    fn https_upstreams_use_tls_for_http_and_websockets() {
        let upstream = Upstream::https("desk.tailnet-name.ts.net", 9443);
        assert!(upstream.tls);
        assert_eq!(
            upstream.http_base(),
            "https://desk.tailnet-name.ts.net:9443"
        );
        assert_eq!(upstream.ws_base(), "wss://desk.tailnet-name.ts.net:9443");
        assert_eq!(upstream.origin(), "https://desk.tailnet-name.ts.net:9443");
    }

    #[tokio::test]
    async fn silent_hub_cannot_delay_close_acknowledgement_or_disconnect() {
        use tokio::io::AsyncReadExt;
        let hub = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let gateway = Gateway::start(GatewayConfig {
            upstream: Upstream::http(
                "orqella.localhost",
                "127.0.0.1",
                hub.local_addr().unwrap().port(),
            ),
            ..GatewayConfig::local(0)
        })
        .await
        .unwrap();
        let url = format!("ws://{}/m/terminal/ws/terminal", gateway.local_addr);
        let attempt = tokio::spawn(tokio_tungstenite::connect_async(url));
        tokio::time::timeout(Duration::from_secs(2), async {
            let (stream, _) = hub.accept().await.unwrap();
            let mut upstream = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut view, _) = attempt.await.unwrap().unwrap();
            view.send(UpstreamMessage::Close(None)).await.unwrap();
            assert_eq!(
                upstream.next().await.unwrap().unwrap(),
                UpstreamMessage::Close(None)
            );
            // Avoid flushing the hub's queued acknowledgement.
            let mut raw = upstream.into_inner();
            assert_eq!(
                view.next().await.unwrap().unwrap(),
                UpstreamMessage::Close(None)
            );
            assert!(
                tokio::time::timeout(Duration::from_millis(100), raw.read(&mut [0]))
                    .await
                    .is_err()
            );
            gateway.stop().await;
            assert_eq!(raw.read(&mut [0]).await.unwrap(), 0);
        })
        .await
        .expect("disconnect must preempt the two-second close deadline");
    }

    #[tokio::test]
    async fn disconnect_cancels_a_pending_websocket_before_open() {
        use tokio::io::AsyncReadExt;
        let hub = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let gateway = Gateway::start(GatewayConfig {
            upstream: Upstream::http(
                "orqella.localhost",
                "127.0.0.1",
                hub.local_addr().unwrap().port(),
            ),
            ..GatewayConfig::local(0)
        })
        .await
        .unwrap();
        let url = format!("ws://{}/m/terminal/ws/terminal", gateway.local_addr);
        let attempt = tokio::spawn(tokio_tungstenite::connect_async(url));
        tokio::time::timeout(Duration::from_secs(2), async {
            let (mut stream, _) = hub.accept().await.unwrap();
            let mut request = [0; 4];
            stream.read_exact(&mut request).await.unwrap();
            assert_eq!(&request, b"GET ");
            gateway.stop().await;
            assert!(
                attempt.await.unwrap().is_err(),
                "WebView observed a premature Open"
            );
            stream.read_to_end(&mut Vec::new()).await.unwrap();
        })
        .await
        .expect("gateway withdrawal should not wait for the handshake timeout");
    }

    #[tokio::test]
    async fn gateway_starts_tls_for_module_websockets_to_https_hubs() {
        use tokio::io::AsyncReadExt;

        let hub = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let gateway = Gateway::start(GatewayConfig {
            upstream: Upstream::https("127.0.0.1", hub.local_addr().unwrap().port()),
            ..GatewayConfig::local(0)
        })
        .await
        .unwrap();
        let url = format!("ws://{}/m/terminal/ws/terminal", gateway.local_addr);
        let attempt = tokio::spawn(tokio_tungstenite::connect_async(url));

        // A wss:// URL alone does not prove the gateway sent a ClientHello.
        let mut prefix = [0; 6];
        tokio::time::timeout(Duration::from_secs(3), async {
            let (mut stream, _) = hub.accept().await.unwrap();
            stream.read_exact(&mut prefix).await.unwrap();
        })
        .await
        .expect("expected a TLS handshake at the hub");
        assert_eq!(prefix[0], 0x16, "expected a TLS handshake record");
        assert_eq!(prefix[5], 0x01, "expected a ClientHello");
        assert!(matches!(attempt.await.unwrap(),
            Err(tokio_tungstenite::tungstenite::Error::Http(response))
            if response.status() == StatusCode::BAD_GATEWAY));
        gateway.stop().await;
    }

    #[test]
    fn rewrites_shell_redirects() {
        let mut headers = HeaderMap::new();
        headers.insert(
            LOCATION,
            HeaderValue::from_static("http://orqella.localhost:9477/login"),
        );
        rewrite_location_header(
            &mut headers,
            Some("http://127.0.0.1:19477"),
            "http",
            "orqella.localhost",
            9477,
        );
        assert_eq!(
            headers.get(LOCATION).unwrap().to_str().unwrap(),
            "http://127.0.0.1:19477/login"
        );
    }

    #[test]
    fn rewrites_https_shell_redirects_and_secure_cookies() {
        let mut headers = HeaderMap::new();
        headers.insert(
            LOCATION,
            HeaderValue::from_static("https://desk.tailnet-name.ts.net:9443/login"),
        );
        headers.insert(
            SET_COOKIE,
            HeaderValue::from_static(
                "orqella_session=abc; Path=/; HttpOnly; SameSite=Strict; Secure",
            ),
        );
        rewrite_location_header(
            &mut headers,
            Some("http://127.0.0.1:19477"),
            "https",
            "desk.tailnet-name.ts.net",
            9443,
        );
        let prefix = "orqella_session=current.";
        rewrite_cookie_headers(&mut headers, Some(prefix));
        assert_eq!(
            headers.get(LOCATION).unwrap().to_str().unwrap(),
            "http://127.0.0.1:19477/login"
        );
        let cookie = headers.get(SET_COOKIE).unwrap().to_str().unwrap();
        assert!(!cookie.to_ascii_lowercase().contains("secure"), "{cookie}");
        assert!(cookie.contains("HttpOnly"), "{cookie}");
        assert!(cookie.contains("SameSite=Strict"), "{cookie}");
        let pair = cookie.split(';').next().unwrap();
        let mut request = HeaderMap::new();
        request.insert(
            COOKIE,
            HeaderValue::from_str(&format!("orqella_session=legacy; {pair}; other=secret"))
                .unwrap(),
        );
        let mut other_hub = request.clone();
        forward_shell_session(&mut request, prefix);
        assert_eq!(request[COOKIE], "orqella_session=abc");
        forward_shell_session(&mut other_hub, "orqella_session=other.");
        assert!(!other_hub.contains_key(COOKIE));
    }

    #[test]
    fn rewrites_app_cookies_and_locations() {
        let mut headers = HeaderMap::new();
        headers.insert(
            SET_COOKIE,
            HeaderValue::from_static(
                "sid=abc; Domain=opencode.orqella.localhost; Path=/; HttpOnly; Secure",
            ),
        );
        headers.append(
            SET_COOKIE,
            HeaderValue::from_static(
                "orqella_app_access=test; Path=/; HttpOnly; SameSite=None; Secure; Partitioned",
            ),
        );
        headers.insert(
            LOCATION,
            HeaderValue::from_static("http://opencode.orqella.localhost:9477/login"),
        );
        rewrite_app_response_headers(
            &mut headers,
            Some("http://127.0.0.2:19477"),
            "http",
            "opencode.orqella.localhost",
            9477,
            "http://127.0.0.1:19477",
        );
        let cookie = headers.get(SET_COOKIE).unwrap().to_str().unwrap();
        assert!(!cookie.to_ascii_lowercase().contains("domain="), "{cookie}");
        assert!(!cookie.to_ascii_lowercase().contains("secure"), "{cookie}");
        assert!(headers.get_all(SET_COOKIE).iter().any(|value| value
            == "orqella_app_access=test; Path=/; HttpOnly; SameSite=None; Secure; Partitioned"));
        assert_eq!(
            headers.get(LOCATION).unwrap().to_str().unwrap(),
            "http://127.0.0.2:19477/login"
        );
        assert_eq!(
            headers
                .get(CONTENT_SECURITY_POLICY)
                .unwrap()
                .to_str()
                .unwrap(),
            "frame-ancestors http://127.0.0.1:19477"
        );
        assert_eq!(
            headers
                .get("origin-agent-cluster")
                .unwrap()
                .to_str()
                .unwrap(),
            "?1"
        );

        let mut lookalike = HeaderMap::new();
        lookalike.insert(
            LOCATION,
            HeaderValue::from_static("http://opencode.orqella.localhost.evil.com/phish"),
        );
        rewrite_app_response_headers(
            &mut lookalike,
            Some("http://127.0.0.2:19477"),
            "http",
            "opencode.orqella.localhost",
            9477,
            "http://127.0.0.1:19477",
        );
        assert_eq!(
            lookalike.get(LOCATION).unwrap().to_str().unwrap(),
            "http://opencode.orqella.localhost.evil.com/phish"
        );
    }
    #[tokio::test]
    async fn desktop_uses_saved_app_owners_across_reversed_open_order_and_refuses_failed_saves() {
        let store: OriginStore = Arc::new(|owner, _| {
            Box::pin(async move {
                let slot = match owner.as_str() {
                    "desk|edit|edit.desk.orqella.localhost" => 57,
                    "desk|edit|edit.other.orqella.localhost" => 143,
                    "laptop|edit|edit.desk.orqella.localhost" => 29,
                    "conflict|edit|edit.desk.orqella.localhost" => 57,
                    _ => bail!("profile write failed"),
                };
                Ok((slot, None))
            })
        });
        let mut hosts = Vec::new();
        for reverse in [false, true] {
            let gateway = Gateway::start_desktop(
                GatewayConfig {
                    origin_namespace: 9,
                    ..GatewayConfig::local(0)
                },
                None,
                store.clone(),
            )
            .await
            .unwrap();
            let mut apps = [
                ("desk", "edit.desk.orqella.localhost"),
                ("desk", "edit.other.orqella.localhost"),
                ("laptop", "edit.desk.orqella.localhost"),
            ];
            if reverse {
                apps.reverse()
            }
            let mut opened = Vec::new();
            for (node, host) in apps {
                let origin = gateway.lease_app_origin(node, "edit", host).await.unwrap();
                assert_eq!(
                    origin,
                    gateway.lease_app_origin(node, "edit", host).await.unwrap()
                );
                opened.push(
                    url::Url::parse(&origin)
                        .unwrap()
                        .host_str()
                        .unwrap()
                        .to_owned(),
                );
            }
            assert!(
                gateway
                    .lease_app_origin("conflict", "edit", "edit.desk.orqella.localhost")
                    .await
                    .is_err()
            );
            assert!(
                gateway
                    .lease_app_origin("missing", "edit", "edit.desk.orqella.localhost")
                    .await
                    .is_err()
            );
            assert_eq!(gateway.manager.listeners.lock().await.len(), 3);
            if reverse {
                opened.reverse();
                assert_eq!(opened, hosts);
            } else {
                assert_ne!(opened[0], opened[2]);
                #[cfg(not(target_os = "macos"))]
                assert_eq!(opened, ["127.9.57.2", "127.9.143.2", "127.9.29.2"]);
                hosts = opened;
            }
            gateway.stop().await;
        }
    }

    #[tokio::test]
    async fn leases_new_app_origin_without_restart() {
        let (upstream_addr, upstream_task) = start_fake_hub().await;
        let gateway = Gateway::start(GatewayConfig {
            bind: IpAddr::from([127, 0, 0, 1]),
            port: 0,
            shell_host: "orqella.localhost".into(),
            upstream: Upstream::http("orqella.localhost", "127.0.0.1", upstream_addr.port()),
            app_origins: Vec::new(),
            origin_namespace: 0,
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let shim = client
            .get(format!(
                "{}{}",
                gateway.base_url,
                gateway.shim_path().trim_start_matches('/')
            ))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let token = shim
            .split("const nativeToken = \"")
            .nth(1)
            .and_then(|value| value.split('"').next())
            .unwrap();
        let response = client
            .post(format!("{}__orqella/native/app-origin", gateway.base_url))
            .header("x-orqella-native", token)
            .json(&serde_json::json!({
                "node": "local",
                "mount": "newapp",
                "canonical_host": "newapp.orqella.localhost"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK, "{response:?}");
        let body: serde_json::Value = response.json().await.unwrap();
        let origin = body["origin"].as_str().unwrap();
        if cfg!(target_os = "macos") {
            assert!(
                origin.starts_with("http://peer-0-2.orqella-app.local:"),
                "{origin}"
            );
        } else {
            let host = url::Url::parse(origin).unwrap();
            assert!(host.host_str().unwrap().starts_with("127.0."), "{origin}");
            assert!(
                !host.host_str().unwrap().starts_with("127.0.0."),
                "{origin}"
            );
        }
        let app = get_app_origin(&client, origin).await.text().await.unwrap();
        assert!(app.contains("host=newapp.orqella.localhost:"), "{app}");
        let inferred = client
            .post(format!("{}__orqella/native/app-origin", gateway.base_url))
            .header("x-orqella-native", token)
            .json(&serde_json::json!({
                "node": "local",
                "mount": "inferred"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(inferred.status(), reqwest::StatusCode::OK);
        let peer = client
            .post(format!("{}__orqella/native/app-origin", gateway.base_url))
            .header("x-orqella-native", token)
            .json(&serde_json::json!({
                "node": "laptop",
                "mount": "inferred"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(peer.status(), reqwest::StatusCode::OK);
        let peer_origin = peer.json::<serde_json::Value>().await.unwrap()["origin"]
            .as_str()
            .unwrap()
            .to_string();
        let peer_app = get_app_origin(&client, &peer_origin)
            .await
            .text()
            .await
            .unwrap();
        assert!(
            peer_app.contains("host=inferred.laptop.orqella.localhost:"),
            "{peer_app}"
        );
        let shell = client
            .get(gateway.base_url.clone())
            .send()
            .await
            .unwrap()
            .headers()
            .get(CONTENT_SECURITY_POLICY)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(shell.contains(origin.trim_end_matches('/')), "{shell}");
        gateway.stop().await;
        upstream_task.abort();
    }
    #[tokio::test]
    #[ignore = "30-second SSE and WebSocket soak"]
    async fn soak_keeps_sse_and_websocket_alive() {
        let (upstream_addr, upstream_task) = start_fake_hub().await;
        let gateway = Gateway::start(GatewayConfig {
            bind: IpAddr::from([127, 0, 0, 1]),
            port: 0,
            shell_host: "orqella.localhost".into(),
            upstream: Upstream::http("orqella.localhost", "127.0.0.1", upstream_addr.port()),
            app_origins: Vec::new(),
            origin_namespace: 0,
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let event = client
            .get(format!("{}soak/event", gateway.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(event.status(), reqwest::StatusCode::OK);
        let mut stream = event.bytes_stream();
        let sse = tokio::spawn(async move {
            let mut ticks = 0;
            while let Some(chunk) = stream.next().await {
                let value = chunk.expect("SSE chunk");
                ticks += String::from_utf8_lossy(&value)
                    .matches("data: tick")
                    .count();
            }
            ticks
        });

        let ws_url = format!("ws://{}/ws", gateway.local_addr);
        let (mut socket, _) = tokio_tungstenite::connect_async(ws_url).await.unwrap();
        for index in 0..25 {
            let payload = format!("soak-{index}");
            socket
                .send(tokio_tungstenite::tungstenite::Message::Text(
                    payload.clone().into(),
                ))
                .await
                .unwrap();
            let reply = tokio::time::timeout(Duration::from_secs(3), socket.next())
                .await
                .expect("websocket reply timed out")
                .expect("websocket closed")
                .expect("websocket frame");
            assert_eq!(
                reply,
                tokio_tungstenite::tungstenite::Message::Text(payload.into())
            );
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let ticks = tokio::time::timeout(Duration::from_secs(15), sse)
            .await
            .expect("SSE stream did not finish")
            .expect("SSE task");
        assert!(ticks >= 25, "only {ticks} SSE ticks arrived");

        gateway.stop().await;
        upstream_task.abort();
    }
    proptest! {
        #[test]
        fn loopback_hosts_are_allowed(last in 2u8..=254) {
            let host = format!("127.0.0.{last}");
            prop_assert!(host_is_allowed(&host, "orqella.localhost", 19477));
        }

        #[test]
        fn hub_subdomains_are_rejected_by_the_shell_policy(label in "[a-z][a-z0-9-]{0,20}") {
            let host = format!("{label}.orqella.localhost");
            prop_assert!(!host_is_allowed(&host, "orqella.localhost", 19477));
        }

        #[test]
        fn unrelated_hosts_are_rejected(label in "[a-z][a-z0-9-]{0,20}") {
            let host = format!("{label}.example.com");
            prop_assert!(!host_is_allowed(&host, "orqella.localhost", 19477));
        }

        #[test]
        fn arbitrary_ports_do_not_break_host_matching(port in proptest::arbitrary::any::<u16>()) {
            let host = format!("orqella.localhost:{port}");
            prop_assert!(host_is_allowed(&host, "orqella.localhost", port));
        }

        #[test]
        fn ipv6_loopback_with_port_is_allowed(port in proptest::arbitrary::any::<u16>()) {
            let host = format!("[::1]:{port}");
            prop_assert!(host_is_allowed(&host, "orqella.localhost", port));
        }

        #[test]
        fn custom_headers_survive_request_cleaning(name in "x-[a-z]{1,12}") {
            let header = HeaderName::from_bytes(name.as_bytes()).unwrap();
            let mut headers = HeaderMap::new();
            headers.insert(header.clone(), HeaderValue::from_static("value"));
            clean_request_headers(&mut headers);
            prop_assert_eq!(headers.get(&header).and_then(|value| value.to_str().ok()), Some("value"));
        }

    }

    #[test]
    fn same_origin_app_requests_are_rewritten() {
        let mut headers = HeaderMap::new();
        headers.insert(ORIGIN, HeaderValue::from_static("http://127.0.0.2:19477"));
        headers.insert(
            REFERER,
            HeaderValue::from_static("http://127.0.0.2:19477/app"),
        );
        rewrite_app_origin_headers(
            &mut headers,
            "http://opencode.orqella.localhost:9477",
            Some("127.0.0.2:19477"),
        );
        assert_eq!(
            headers.get(ORIGIN).unwrap().to_str().unwrap(),
            "http://opencode.orqella.localhost:9477"
        );
        assert_eq!(
            headers.get(REFERER).unwrap().to_str().unwrap(),
            "http://opencode.orqella.localhost:9477/"
        );
    }

    #[test]
    fn cross_site_app_requests_keep_their_origin() {
        let mut headers = HeaderMap::new();
        headers.insert(ORIGIN, HeaderValue::from_static("http://evil.example"));
        headers.insert(
            REFERER,
            HeaderValue::from_static("http://evil.example/path"),
        );
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        rewrite_app_origin_headers(
            &mut headers,
            "http://opencode.orqella.localhost:9477",
            Some("127.0.0.2:19477"),
        );
        assert_eq!(
            headers.get(ORIGIN).unwrap().to_str().unwrap(),
            "http://evil.example"
        );
        assert_eq!(
            headers.get(REFERER).unwrap().to_str().unwrap(),
            "http://evil.example/path"
        );
    }

    #[test]
    fn rebinding_hostnames_are_rejected() {
        assert!(!host_is_allowed(
            "127.0.0.1.attacker.example:19477",
            "orqella.localhost",
            19477
        ));
        assert!(!host_is_allowed(
            "127.0.0.1.nip.io:19477",
            "orqella.localhost",
            19477
        ));
        assert!(host_is_allowed("127.0.0.2", "orqella.localhost", 19477));
    }
    #[tokio::test]
    async fn rejects_rebinding_hosts_at_the_proxy() {
        let (upstream_addr, upstream_task) = start_fake_hub().await;
        let gateway = Gateway::start(GatewayConfig {
            bind: IpAddr::from([127, 0, 0, 1]),
            port: 0,
            shell_host: "orqella.localhost".into(),
            upstream: Upstream::http("orqella.localhost", "127.0.0.1", upstream_addr.port()),
            app_origins: Vec::new(),
            origin_namespace: 0,
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let response = client
            .get(gateway.base_url.clone())
            .header(HOST, "127.0.0.1.attacker.example:19477")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::MISDIRECTED_REQUEST);
        let app_host = client
            .get(gateway.base_url.clone())
            .header(HOST, "opencode.orqella.localhost:19477")
            .send()
            .await
            .unwrap();
        assert_eq!(app_host.status(), reqwest::StatusCode::MISDIRECTED_REQUEST);
        for path in ["p/opencode/", "n/laptop/p/opencode/"] {
            let path_response = client
                .get(format!("{}{path}", gateway.base_url))
                .send()
                .await
                .unwrap();
            assert_eq!(path_response.status(), reqwest::StatusCode::FORBIDDEN);
        }
        gateway.stop().await;
        upstream_task.abort();
    }

    #[tokio::test]
    async fn rejects_non_loopback_listeners() {
        let error = match Gateway::start(GatewayConfig {
            bind: IpAddr::from([0, 0, 0, 0]),
            port: 0,
            shell_host: "orqella.localhost".into(),
            upstream: Upstream::http("orqella.localhost", "127.0.0.1", 9477),
            app_origins: Vec::new(),
            origin_namespace: 0,
        })
        .await
        {
            Ok(_) => panic!("public bind address was accepted"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("loopback"), "{error}");
    }

    #[tokio::test]
    async fn routes_authenticated_native_notifications() {
        let (upstream_addr, upstream_task) = start_fake_hub().await;
        let gateway = Gateway::start(GatewayConfig {
            bind: IpAddr::from([127, 0, 0, 1]),
            port: 0,
            shell_host: "orqella.localhost".into(),
            upstream: Upstream::http("orqella.localhost", "127.0.0.1", upstream_addr.port()),
            app_origins: Vec::new(),
            origin_namespace: 0,
        })
        .await
        .unwrap();
        let received = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = received.clone();
        gateway.set_notification_sender(Arc::new(move |title, body| {
            sink.lock().unwrap().push((title, body));
        }));
        let client = reqwest::Client::new();
        let shim = client
            .get(format!(
                "{}{}",
                gateway.base_url,
                gateway.shim_path().trim_start_matches('/')
            ))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let token = shim
            .split("const nativeToken = \"")
            .nth(1)
            .and_then(|value| value.split('"').next())
            .unwrap();

        let denied = client
            .post(format!("{}__orqella/native/notify", gateway.base_url))
            .json(&serde_json::json!({"title": "Denied"}))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);

        let response = client
            .post(format!("{}__orqella/native/notify", gateway.base_url))
            .header("x-orqella-native", token)
            .json(&serde_json::json!({"title": "Build finished", "body": "The module is ready."}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let payloads = received.lock().unwrap().clone();
        assert_eq!(
            payloads,
            vec![(
                "Build finished".to_string(),
                "The module is ready.".to_string()
            )]
        );

        let invalid = client
            .post(format!("{}__orqella/native/notify", gateway.base_url))
            .header("x-orqella-native", token)
            .json(&serde_json::json!({"title": "  "}))
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), reqwest::StatusCode::BAD_REQUEST);

        let cross_origin = client
            .post(format!("{}__orqella/native/notify", gateway.base_url))
            .header("x-orqella-native", token)
            .header(ORIGIN, "http://evil.example")
            .json(&serde_json::json!({"title": "Cross origin"}))
            .send()
            .await
            .unwrap();
        assert_eq!(cross_origin.status(), reqwest::StatusCode::FORBIDDEN);

        gateway.stop().await;
        upstream_task.abort();
    }

    #[tokio::test]
    async fn shortcut_creation_requires_the_live_shell_and_a_structured_destination() {
        let gateway = local_desktop_gateway("127.0.0.1:1".parse().unwrap()).await;
        gateway.set_shortcut_creator(Arc::new(|request| {
            assert_eq!(request.module, "files");
            Ok(request.node == "peer")
        }));
        let client = reqwest::Client::new();
        let post = || {
            client
                .post(format!("{}__orqella/native/shortcut", gateway.base_url))
                .header("x-orqella-native", gateway.manager.native_token.as_str())
        };
        let origin = gateway.base_url.trim_end_matches('/');
        let mut data = serde_json::json!({"module":"files","node":"peer","hub":"desk","label":"Files","launcher":false});
        for other in ["null", "https://other.example"] {
            assert_eq!(
                post()
                    .header(ORIGIN, other)
                    .json(&data)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            post().json(&data).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        let request = || post().header(ORIGIN, origin);
        assert_eq!(
            request().json(&data).send().await.unwrap().status(),
            StatusCode::CREATED
        );
        data["node"] = "local".into();
        assert_eq!(
            request().json(&data).send().await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
        data["path"] = "/private".into();
        assert_eq!(
            request().json(&data).send().await.unwrap().status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        gateway.stop().await;
    }

    async fn local_desktop_gateway(address: SocketAddr) -> Gateway {
        Gateway::start_desktop(
            GatewayConfig {
                upstream: Upstream::http("orqella.localhost", "127.0.0.1", address.port()),
                ..GatewayConfig::local(0)
            },
            None,
            Arc::new(|_, _| Box::pin(async { Ok((1, None)) })),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn local_desktop_does_not_retire_on_http_failure() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = local_desktop_gateway(upstream.local_addr().unwrap()).await;
        let service = tokio::spawn(async move {
            let app = Router::new().fallback(|| async { StatusCode::SERVICE_UNAVAILABLE });
            axum::serve(upstream, app).await.unwrap();
        });
        let status = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("{}__orqella/session", gateway.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(status.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!gateway.retired(), "an HTTP error is not a restart");
        gateway.stop().await;
        service.abort();
    }

    #[tokio::test]
    async fn local_desktop_keeps_settings_but_never_forwards_to_a_restarted_listener() {
        // Never accept a connection on the first listener. This also avoids
        // a TIME_WAIT conflict when rebinding on Windows.
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = upstream.local_addr().unwrap();
        let gateway = local_desktop_gateway(address).await;
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let base = &gateway.base_url;
        drop(upstream);
        let status = client
            .get(format!("{base}__orqella/session"))
            .send()
            .await
            .unwrap();
        assert_eq!(status.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(gateway.retired());

        let replacement = TcpListener::bind(address).await.unwrap();
        let offline = client.get(base).send().await.unwrap();
        assert_eq!(offline.status(), StatusCode::SERVICE_UNAVAILABLE);
        let page = offline.text().await.unwrap();
        assert!(page.contains(gateway.shim_path()) && page.contains("data-offline"));
        let write = client
            .post(format!("{base}api/v1/shell/products"))
            .body("must not arrive")
            .send()
            .await
            .unwrap();
        assert_eq!(write.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), replacement.accept())
                .await
                .is_err()
        );
        gateway.set_settings_opener(Arc::new(|| {}));
        let request = |path| {
            client
                .post(format!("{base}__orqella/native/{path}"))
                .header("x-orqella-native", gateway.manager.native_token.as_str())
        };
        assert_eq!(
            request("settings")
                .header(ORIGIN, "https://example.com")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request("settings").send().await.unwrap().status(),
            StatusCode::ACCEPTED
        );
        assert_eq!(
            request("notify")
                .json(&serde_json::json!({"title":"stale"}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        gateway.stop().await;
    }

    #[tokio::test]
    async fn routes_authenticated_settings_open() {
        let (upstream_addr, upstream_task) = start_fake_hub().await;
        let gateway = Gateway::start(GatewayConfig {
            bind: IpAddr::from([127, 0, 0, 1]),
            port: 0,
            shell_host: "orqella.localhost".into(),
            upstream: Upstream::http("orqella.localhost", "127.0.0.1", upstream_addr.port()),
            app_origins: Vec::new(),
            origin_namespace: 0,
        })
        .await
        .unwrap();
        let opened = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sink = opened.clone();
        gateway.set_settings_opener(Arc::new(move || {
            sink.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        let client = reqwest::Client::new();
        let shim = client
            .get(format!(
                "{}{}",
                gateway.base_url,
                gateway.shim_path().trim_start_matches('/')
            ))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let token = shim
            .split("const nativeToken = \"")
            .nth(1)
            .and_then(|value| value.split('"').next())
            .unwrap();
        assert!(shim.contains("native/settings"), "{shim}");

        let denied = client
            .post(format!("{}__orqella/native/settings", gateway.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);
        let response = client
            .post(format!("{}__orqella/native/settings", gateway.base_url))
            .header("x-orqella-native", token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
        assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 1);

        gateway.stop().await;
        upstream_task.abort();
    }
}
