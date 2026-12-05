use crate::agent::BuildManager;
use crate::config::{Config, Paths, PeerConfig, PeerTransport};
use crate::downloads::DownloadStore;
use crate::link::{Entitlement, LinkManager, LinkStatus};
use crate::link_ssh::LinkSshServer;
use crate::modules::SidecarManager;
use crate::modules::signing;
use crate::modules::store::ModuleStore;
use crate::pairing::PairingStore;
use crate::peers::{MachineView, PeerHealth};
use crate::tailnet::TailnetManager;
use crate::util;
use crate::web::WebBridge;
use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
struct SessionRecord {
    expires: Instant,
    privileged: bool,
}

/// Link is dormant in the same binary until an entitled account activates it.
/// A free/idle install must never bind Iroh or call Link in the background.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LinkActivation {
    #[default]
    Dormant,
    SigningIn,
    Unentitled,
    Starting,
    Running,
    Lapsed,
    Error,
}

impl LinkActivation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dormant => "dormant",
            Self::SigningIn => "signing_in",
            Self::Unentitled => "unentitled",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Lapsed => "lapsed",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct LinkRuntimeState {
    pub activation: LinkActivation,
    pub plan: String,
    pub billing_url: String,
    pub trial_end: Option<String>,
    pub error: Option<String>,
}

impl LinkRuntimeState {
    fn from_entitlement(activation: LinkActivation, entitlement: &Entitlement) -> Self {
        Self {
            activation,
            plan: entitlement.link_plan.clone(),
            billing_url: entitlement.billing_url.clone(),
            trial_end: entitlement.trial_end.clone(),
            error: None,
        }
    }
}

pub struct AppState {
    pub paths: Paths,
    pub config: RwLock<Arc<Config>>,
    pub modules: Arc<ModuleStore>,
    pub sidecars: Arc<SidecarManager>,
    pub downloads: DownloadStore,
    pub builder: Arc<BuildManager>,
    pub link: RwLock<Option<Arc<LinkManager>>>,
    pub link_ssh: RwLock<Option<Arc<LinkSshServer>>>,
    pub web: RwLock<Option<Arc<WebBridge>>>,
    pub link_error: RwLock<Option<String>>,
    pub link_runtime: RwLock<LinkRuntimeState>,
    pub pairing: Arc<PairingStore>,
    pub tailnet: RwLock<Option<Arc<TailnetManager>>>,
    pub tailnet_hosts: RwLock<HashSet<String>>,
    pub tailnet_origins: RwLock<HashSet<String>>,
    pub peer_health: RwLock<HashMap<String, PeerHealth>>,
    pub wake_cache: RwLock<crate::wake::WakeCache>,
    /// Last user-driven wake attempt per peer. Asset requests for an offline
    /// machine must not each send another magic packet.
    wake_attempts: Mutex<HashMap<String, Instant>>,
    sessions: RwLock<HashMap<String, SessionRecord>>,
    ws_tokens: RwLock<HashMap<String, String>>,
    audit_lock: Mutex<()>,
    pub update_lock: tokio::sync::Mutex<()>,
    pub link_restart_lock: tokio::sync::Mutex<()>,
    pub dashboards_lock: tokio::sync::Mutex<()>,
    pub client: reqwest::Client,
    /// Client for the module index and its release archives. Unlike the
    /// loopback client, it follows a small number of redirects for public
    /// release assets.
    pub index_client: reqwest::Client,
    pub started: Instant,
    /// Per-daemon bearer for the browser WebRTC bridge. It is not the CLI
    /// admin token and cannot change the module trust store.
    pub bridge_token: String,
    /// Local CLI capability for trust-store changes and privileged local API
    /// mutations. It is stored outside the module sandbox and is never returned
    /// by the HTTP API.
    pub admin_token: String,
    /// One-time-ish local shell capability. `orqella open` places it in the URL
    /// fragment so a browser can exchange it for a privileged session without
    /// exposing it to other local apps, VM guests, or sandboxed sidecars.
    pub bootstrap_token: String,
    /// Bearer for the opt-in Streamable HTTP MCP endpoint. It is separate from
    /// the admin token so an HTTP MCP client can be revoked independently.
    pub mcp_token: Option<String>,
}

impl AppState {
    pub async fn new(paths: Paths, mut config: Config) -> Result<Arc<Self>> {
        tighten_runtime_permissions(&paths);
        let modules = Arc::new(ModuleStore::load(paths.clone()).await?);
        let signing_key = signing::load_or_create_key(&paths)?;
        let public_key = signing::public_key_hex(&signing_key);
        let mut config_changed = config.ensure_machine_id();
        if !config
            .trusted_module_keys
            .iter()
            .any(|key| key.public_key.eq_ignore_ascii_case(&public_key))
        {
            config.trusted_module_keys.push(crate::config::TrustedKey {
                public_key,
                label: "this machine".into(),
            });
            config_changed = true;
        }
        if config_changed {
            config.save(&paths)?;
        }
        modules.set_trusted_keys(config.trusted_module_keys.clone());
        let sidecars = Arc::new(SidecarManager::new(
            config.sidecar.clone(),
            paths.runtime_dir.clone(),
            paths.logs_dir.clone(),
            paths.data_dir.join("sidecar-venvs"),
            vec![paths.config_dir.clone(), paths.data_dir.clone()],
        ));
        let builder = Arc::new(BuildManager::new(
            paths.clone(),
            config.agent.clone(),
            Arc::clone(&sidecars),
        ));
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(std::time::Duration::from_secs(10))
            .pool_idle_timeout(std::time::Duration::from_secs(30))
            .pool_max_idle_per_host(8)
            .build()?;
        let index_client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::limited(5))
            .no_proxy()
            .connect_timeout(std::time::Duration::from_secs(10))
            .pool_idle_timeout(std::time::Duration::from_secs(30))
            .pool_max_idle_per_host(4)
            .build()?;
        let wake_cache = crate::wake::WakeCache::load(&paths.data_dir.join("wake.json"));
        let admin_token = load_or_create_admin_token(&paths)?;
        let bootstrap_token = load_or_create_bootstrap_token(&paths)?;
        let mcp_token = if config.mcp.enabled {
            Some(load_or_create_mcp_token(&paths)?)
        } else {
            None
        };
        let bridge_token = uuid::Uuid::new_v4().simple().to_string();
        let pairing = Arc::new(PairingStore::load(
            paths.data_dir.join("paired-devices.json"),
        ));
        let state = Arc::new(Self {
            paths,
            config: RwLock::new(Arc::new(config)),
            modules,
            sidecars,
            downloads: DownloadStore::new(),
            builder,
            link: RwLock::new(None),
            link_ssh: RwLock::new(None),
            web: RwLock::new(None),
            link_error: RwLock::new(None),
            link_runtime: RwLock::new(LinkRuntimeState::default()),
            pairing,
            tailnet: RwLock::new(None),
            tailnet_hosts: RwLock::new(HashSet::new()),
            tailnet_origins: RwLock::new(HashSet::new()),
            peer_health: RwLock::new(HashMap::new()),
            wake_cache: RwLock::new(wake_cache),
            wake_attempts: Mutex::new(HashMap::new()),
            sessions: RwLock::new(HashMap::new()),
            ws_tokens: RwLock::new(HashMap::new()),
            audit_lock: Mutex::new(()),
            update_lock: tokio::sync::Mutex::new(()),
            link_restart_lock: tokio::sync::Mutex::new(()),
            dashboards_lock: tokio::sync::Mutex::new(()),
            client,
            index_client,
            started: Instant::now(),
            bridge_token,
            admin_token,
            bootstrap_token,
            mcp_token,
        });
        let link_config = state.config().link.clone();
        if state.config().tailnet.enabled {
            // Tailscale detection and Serve setup can block on the admin
            // console or a slow daemon. Link startup must not wait for it.
            let tailnet_state = Arc::clone(&state);
            tokio::spawn(async move {
                tailnet_state.start_tailnet().await;
            });
        }
        if link_config.enabled && link_config.token.is_some() {
            match restart_link(Arc::clone(&state)).await {
                Ok(()) => {}
                Err(error) => {
                    *state.link_error.write().expect("link error lock") =
                        Some(link_error_message(&error));
                    tracing::warn!(%error, "could not start Link");
                    if link_error_should_retry(&error) {
                        spawn_link_retry(Arc::clone(&state));
                    }
                }
            }
        }
        Ok(state)
    }

    pub fn link_status(&self) -> LinkStatus {
        let config = self.config();
        let runtime = self.link_runtime.read().expect("link runtime lock").clone();
        self.link
            .read()
            .expect("link lock")
            .as_ref()
            .map(|link| link.status())
            .unwrap_or_else(|| LinkStatus {
                activation: runtime.activation.as_str().to_string(),
                enabled: runtime.activation == LinkActivation::Running,
                device_id: config.link.device_id.clone().unwrap_or_default(),
                device_name: config.link.device_name.clone().unwrap_or_default(),
                endpoint_id: String::new(),
                direct_addresses: Vec::new(),
                ssh_port: config.link.ssh_port,
                ssh_user: config.link.ssh_user.clone().unwrap_or_default(),
                ssh_host_key_fingerprint: config.link.ssh_host_key_fingerprint.clone(),
                relay_active: false,
                active_forward_streams: 0,
                ssh_ca_configured: false,
                link_entitled: runtime.activation == LinkActivation::Running,
                link_plan: if runtime.plan.is_empty() {
                    "free".into()
                } else {
                    runtime.plan.clone()
                },
                trial_end: runtime.trial_end.clone(),
                billing_url: runtime.billing_url.clone(),
            })
    }

    pub fn link_runtime(&self) -> LinkRuntimeState {
        self.link_runtime.read().expect("link runtime lock").clone()
    }

    pub fn set_link_runtime(&self, runtime: LinkRuntimeState) {
        *self.link_runtime.write().expect("link runtime lock") = runtime;
    }

    pub fn set_tailnet_endpoints(&self, dns_name: Option<&str>, serve_url: Option<&str>) {
        let mut hosts = HashSet::new();
        let mut origins = HashSet::new();
        if let Some(dns_name) = dns_name.map(str::trim).filter(|name| !name.is_empty()) {
            hosts.insert(dns_name.trim_end_matches('.').to_ascii_lowercase());
        }
        if let Some(serve_url) = serve_url.map(str::trim).filter(|url| !url.is_empty()) {
            origins.insert(serve_url.trim_end_matches('/').to_ascii_lowercase());
            if let Ok(url) = url::Url::parse(serve_url)
                && let Some(host) = url.host_str()
            {
                hosts.insert(host.to_ascii_lowercase());
            }
        }
        *self.tailnet_hosts.write().expect("tailnet hosts lock") = hosts;
        *self.tailnet_origins.write().expect("tailnet origins lock") = origins;
    }

    pub fn tailnet_host_allowed(&self, host: &str) -> bool {
        self.tailnet_hosts
            .read()
            .expect("tailnet hosts lock")
            .contains(&host.trim_end_matches('.').to_ascii_lowercase())
    }

    pub fn tailnet_origin_allowed(&self, origin: &str) -> bool {
        self.tailnet_origins
            .read()
            .expect("tailnet origins lock")
            .contains(&origin.trim_end_matches('/').to_ascii_lowercase())
    }

    pub fn tailnet_status(&self) -> crate::tailnet::TailnetStatus {
        let config = self.config();
        self.tailnet
            .read()
            .expect("tailnet lock")
            .as_ref()
            .map(|tailnet| tailnet.status())
            .unwrap_or_else(|| crate::tailnet::TailnetStatus {
                enabled: config.tailnet.enabled,
                // The manager is still starting; do not report Tailscale as
                // missing before the first probe finishes.
                installed: config.tailnet.enabled,
                serve_port: config.tailnet.serve_port,
                ..Default::default()
            })
    }

    pub async fn start_tailnet(self: &Arc<Self>) {
        if !self.config().tailnet.enabled {
            return;
        }
        let manager = crate::tailnet::TailnetManager::start(Arc::clone(self)).await;
        *self.tailnet.write().expect("tailnet lock") = Some(manager);
    }

    pub fn stop_tailnet(&self) {
        self.tailnet.write().expect("tailnet lock").take();
        self.set_tailnet_endpoints(None, None);
    }

    pub fn config(&self) -> Arc<Config> {
        self.config.read().expect("config lock").clone()
    }

    pub fn update_config(&self, change: impl FnOnce(&mut Config)) -> Result<()> {
        let mut guard = self.config.write().expect("config lock");
        let config = Arc::make_mut(&mut *guard);
        change(config);
        config.save(&self.paths)?;
        Ok(())
    }

    pub fn peer_url(&self, peer: &crate::config::PeerConfig) -> Option<String> {
        peer.url.clone()
    }

    /// All routes for one machine, sorted by preference.
    pub fn routes_for_machine(&self, id: &str) -> Vec<PeerConfig> {
        let config = self.config();
        let mut routes = config
            .peers
            .iter()
            .filter(|peer| peer.effective_machine_id() == id || peer.id == id)
            .cloned()
            .collect::<Vec<_>>();
        routes.sort_by_key(|peer| (peer.priority, peer.name.clone()));
        routes
    }

    /// Resolve a machine id to the best currently healthy route. The returned
    /// record uses the machine id as `id` so callers can keep treating peers as
    /// a flat endpoint.
    pub fn resolve_peer(&self, id: &str) -> Option<PeerConfig> {
        let routes = self.routes_for_machine(id);
        if routes.is_empty() {
            return None;
        }
        let health = self.peer_health.read().expect("peer health lock");
        let online = routes
            .iter()
            .filter(|peer| health.get(&peer.id).is_some_and(|health| health.online))
            .min_by_key(|peer| {
                (
                    peer.priority,
                    health
                        .get(&peer.id)
                        .map(|health| health.latency_ms)
                        .unwrap_or(u128::MAX),
                )
            });
        let best = online.or_else(|| routes.first())?;
        Some(PeerConfig {
            id: best.effective_machine_id().to_string(),
            machine_id: best.effective_machine_id().to_string(),
            name: best.name.clone(),
            transport: best.transport,
            url: best.url.clone(),
            token: best.token.clone(),
            priority: best.priority,
            tailnet_node_id: best.tailnet_node_id.clone(),
        })
    }

    /// One UI-facing machine entry aggregating all of its routes.
    pub fn machine_views(&self) -> Vec<MachineView> {
        let config = self.config();
        let health = self.peer_health.read().expect("peer health lock");
        let mut groups: BTreeMap<String, Vec<&PeerConfig>> = BTreeMap::new();
        for route in &config.peers {
            groups
                .entry(route.effective_machine_id().to_string())
                .or_default()
                .push(route);
        }
        let mut views = groups
            .into_iter()
            .map(|(id, mut routes)| {
                routes.sort_by_key(|peer| (peer.priority, peer.name.clone()));
                let online_routes = routes
                    .iter()
                    .copied()
                    .filter(|peer| health.get(&peer.id).is_some_and(|health| health.online))
                    .collect::<Vec<_>>();
                let active = online_routes
                    .iter()
                    .copied()
                    .min_by_key(|peer| {
                        (
                            peer.priority,
                            health
                                .get(&peer.id)
                                .map(|health| health.latency_ms)
                                .unwrap_or(u128::MAX),
                        )
                    })
                    .or_else(|| routes.first().copied());
                let active_health = active.and_then(|peer| health.get(&peer.id));
                let mut transports = Vec::new();
                for route in &routes {
                    let transport = route.transport.as_str().to_string();
                    if !transports.contains(&transport) {
                        transports.push(transport);
                    }
                }
                let link_id = routes
                    .iter()
                    .find(|route| route.transport == PeerTransport::Link)
                    .map(|route| route.id.clone());
                let error = if online_routes.is_empty() {
                    routes
                        .iter()
                        .filter_map(|route| health.get(&route.id))
                        .find_map(|health| health.error.clone())
                } else {
                    None
                };
                let checked_at = routes
                    .iter()
                    .filter_map(|route| health.get(&route.id))
                    .max_by(|left, right| left.checked_at.cmp(&right.checked_at))
                    .map(|health| health.checked_at.clone())
                    .unwrap_or_default();
                let name = active
                    .map(|route| route.name.clone())
                    .unwrap_or_else(|| id.clone());
                MachineView {
                    id,
                    name,
                    online: !online_routes.is_empty(),
                    local: false,
                    transports,
                    active_transport: active.map(|route| route.transport.as_str().to_string()),
                    latency_ms: active_health.map(|health| health.latency_ms).unwrap_or(0),
                    error,
                    checked_at,
                    link_id,
                }
            })
            .collect::<Vec<_>>();
        views.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then_with(|| left.id.cmp(&right.id))
        });
        views
    }

    /// One resolved route per machine. Used by update and inventory loops so a
    /// machine with Tailnet + Link routes is contacted once, not twice.
    pub fn machine_peers(&self) -> Vec<PeerConfig> {
        self.machine_views()
            .into_iter()
            .filter_map(|view| self.resolve_peer(&view.id))
            .collect()
    }

    pub fn machine_online(&self, id: &str) -> bool {
        let config = self.config();
        let health = self.peer_health.read().expect("peer health lock");
        config.peers.iter().any(|peer| {
            peer.effective_machine_id() == id
                && health.get(&peer.id).is_some_and(|health| health.online)
        })
    }

    pub fn wake_cache_fresh(&self, node: &str) -> bool {
        self.wake_cache
            .read()
            .expect("wake cache lock")
            .is_fresh(node)
    }

    pub fn wake_targets(&self, node: &str, name: &str) -> Vec<crate::wake::WakeTarget> {
        let interfaces = self
            .wake_cache
            .read()
            .expect("wake cache lock")
            .interfaces(node, name);
        crate::wake::matching_targets(&interfaces, &crate::wake::local_interfaces())
    }

    /// Best-effort wake when a user-driven request targets an offline peer.
    ///
    /// This sends the magic packet and the TCP wake trigger without waiting for
    /// the machine to answer, so an ordinary page or module request is not held
    /// for the whole wake window. The explicit wake endpoint does the retry.
    /// Attempts are throttled because a single page can fan out into many peer
    /// requests.
    pub async fn wake_peer_best_effort(&self, peer: &crate::config::PeerConfig) {
        let online = self.machine_online(&peer.id);
        if online {
            return;
        }
        let targets = self.wake_targets(&peer.id, &peer.name);
        if targets.is_empty() {
            return;
        }
        {
            let mut attempts = self.wake_attempts.lock().expect("wake attempts lock");
            if attempts
                .get(&peer.id)
                .is_some_and(|at| at.elapsed() < Duration::from_secs(30))
            {
                return;
            }
            attempts.insert(peer.id.clone(), Instant::now());
        }
        let _ = tokio::join!(
            crate::wake::send_targets(&targets, 2),
            crate::wake::trigger_tcp(&targets, crate::wake::DEFAULT_WAKE_TCP_PORT),
        );
    }

    pub fn record_wake_interfaces(
        &self,
        node: &str,
        name: &str,
        interfaces: Vec<crate::wake::WakeInterface>,
    ) -> Result<()> {
        let mut cache = self.wake_cache.write().expect("wake cache lock");
        cache.record(node, name, interfaces);
        cache.save(&self.paths.data_dir.join("wake.json"))
    }

    pub fn audit(&self, action: &str, detail: Value) {
        if !self.config().audit.enabled {
            return;
        }
        let _guard = self.audit_lock.lock().expect("audit lock");
        let record = json!({
            "at": util::now_iso(),
            "action": action,
            "detail": detail,
        });
        let path = self.paths.data_dir.join("audit.jsonl");
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = util::restrict_file(&path);
            use std::io::Write;
            let _ = writeln!(file, "{record}");
        }
        prune_audit(&path);
    }
}

impl AppState {
    /// Issue a browser session. Only a session minted through the local
    /// bootstrap capability may change modules, run agent jobs, or change
    /// daemon configuration; ordinary sessions are read-only.
    pub fn issue_session(&self, privileged: bool) -> String {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let now = Instant::now();
        let mut sessions = self.sessions.write().expect("session lock");
        sessions.retain(|_, record| record.expires > now);
        while sessions.len() >= 1024 {
            if let Some(key) = sessions.keys().next().cloned() {
                sessions.remove(&key);
            } else {
                break;
            }
        }
        sessions.insert(
            token.clone(),
            SessionRecord {
                expires: now + Duration::from_secs(24 * 60 * 60),
                privileged,
            },
        );
        token
    }

    /// Stable per-scope token for the module WebSocket bridge. Scopes are
    /// `module-id` for local modules and `node:module-id` for remote frames.
    pub fn ws_token(&self, scope: &str) -> String {
        let mut tokens = self.ws_tokens.write().expect("ws token lock");
        tokens
            .entry(scope.to_string())
            .or_insert_with(|| uuid::Uuid::new_v4().simple().to_string())
            .clone()
    }

    /// Rotate a module's WebSocket token when its identity/code changes.
    pub fn invalidate_ws_token(&self, scope: &str) {
        self.ws_tokens.write().expect("ws token lock").remove(scope);
    }

    pub fn session_valid(&self, token: &str) -> bool {
        self.session_privileged(token).is_some()
    }

    /// Return `Some(true)` for a privileged session, `Some(false)` for a
    /// read-only session, and `None` for an unknown/expired token.
    pub fn session_privileged(&self, token: &str) -> Option<bool> {
        if token.is_empty() {
            return None;
        }
        let now = Instant::now();
        let mut sessions = self.sessions.write().expect("session lock");
        sessions.retain(|_, record| record.expires > now);
        sessions.get(token).map(|record| record.privileged)
    }
}

/// Return the HTTP status carried by a Link account request failure.
pub(crate) fn link_error_status(error: &anyhow::Error) -> Option<reqwest::StatusCode> {
    error.chain().find_map(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .and_then(reqwest::Error::status)
    })
}

/// Turn a Link startup failure into a message a person can act on.
pub(crate) fn link_error_message(error: &anyhow::Error) -> String {
    match link_error_status(error) {
        Some(reqwest::StatusCode::UNAUTHORIZED) => {
            "Orqella Link rejected this machine's saved sign-in. Sign in again from Settings → General to re-enroll this machine.".into()
        }
        Some(status) if status.is_client_error() => format!(
            "Orqella Link rejected the request ({status}). Sign out and sign in again from Settings → General if this continues. {error:#}"
        ),
        _ => format!("{error:#}"),
    }
}

/// A rejected credential or a bad request will not fix itself. Only retry
/// transport and server failures.
pub(crate) fn link_error_should_retry(error: &anyhow::Error) -> bool {
    link_error_status(error).is_none_or(|status| status.is_server_error())
}

pub(crate) fn clear_link_credentials(state: &AppState) {
    if let Err(error) = state.update_config(|config| {
        config.link.enabled = false;
        config.link.token = None;
        config.link.device_id = None;
        config
            .peers
            .retain(|peer| peer.transport != PeerTransport::Link);
    }) {
        tracing::warn!(%error, "could not clear rejected Link credentials");
    }
}

/// Link startup can race the network after a reboot. Retry with backoff until
/// the daemon connects, the account is disabled, or a manual restart wins.
fn spawn_link_retry(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut delay = Duration::from_secs(5);
        loop {
            tokio::time::sleep(delay).await;
            if state.link.read().expect("link lock").is_some() {
                return;
            }
            let config = state.config().link.clone();
            if !config.enabled || config.token.as_deref().is_none_or(|token| token.is_empty()) {
                return;
            }
            match restart_link(Arc::clone(&state)).await {
                Ok(()) => {
                    tracing::info!("Link connected after startup retry");
                    return;
                }
                Err(error) => {
                    *state.link_error.write().expect("link error lock") =
                        Some(link_error_message(&error));
                    if !link_error_should_retry(&error) {
                        return;
                    }
                    tracing::warn!(
                        %error,
                        retry_in_secs = delay.as_secs(),
                        "Link retry failed"
                    );
                    delay = (delay * 2).min(Duration::from_secs(60));
                }
            }
        }
    });
}

/// Start the browser WebRTC bridge only while an entitled Link manager is
/// running. The bridge is an Iroh endpoint, so a dormant/unentitled install
/// must never create it.
async fn ensure_web_bridge(state: Arc<AppState>) -> Result<()> {
    if !state.config().web.enabled {
        return Ok(());
    }
    if state.web.read().expect("web bridge lock").is_some() {
        return Ok(());
    }
    let link = state.link.read().expect("link lock").clone();
    let Some(link) = link else {
        return Ok(());
    };
    let web_secret =
        crate::link::load_or_create_secret(&state.paths.data_dir.join("web/iroh.key"))?;
    let web_endpoint_id = web_secret.public().to_string();
    let relay = match link.web_relay_credentials(&web_endpoint_id, None).await {
        Ok(credentials) => Some(credentials),
        Err(error) => {
            tracing::warn!(%error, "could not fetch managed relays for browser WebRTC bridge");
            None
        }
    };
    let web = Arc::new(
        WebBridge::start(
            &state.paths,
            &state.config().web,
            state.config().server.port,
            web_secret,
            relay.as_ref(),
            state.bridge_token.clone(),
        )
        .await?,
    );
    web.set_link_manager(link).await;
    *state.web.write().expect("web bridge lock") = Some(web.clone());
    let refresh_state = Arc::clone(&state);
    let refresh_web = Arc::downgrade(&web);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
            let Some(web) = refresh_web.upgrade() else {
                break;
            };
            let link = refresh_state.link.read().expect("link lock").clone();
            let Some(link) = link else {
                continue;
            };
            match link.web_relay_credentials(web.endpoint_id(), None).await {
                Ok(credentials) => {
                    if let Err(error) = web.install_relay_credentials(&credentials).await {
                        tracing::warn!(%error, "could not refresh browser bridge relay credentials");
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "could not refresh browser bridge relay credentials");
                }
            }
        }
    });
    Ok(())
}

pub async fn restart_link(state: Arc<AppState>) -> Result<()> {
    // A resume watchdog and the settings/account handlers can all request a
    // restart. Keep them from tearing down and rebuilding Link concurrently.
    let _restart = state.link_restart_lock.lock().await;
    // Drop the browser bridge completely before preflight. An unentitled or
    // dormant Link must not leave an Iroh endpoint running.
    let web = state.web.write().expect("web bridge lock").take();
    if let Some(web) = web {
        web.clear_link_manager().await;
        web.stop();
    }
    let old = state.link.write().expect("link lock").take();
    if let Some(link) = old {
        link.shutdown().await;
    }
    let old_ssh = state.link_ssh.write().expect("link ssh lock").take();
    if let Some(old) = old_ssh {
        old.stop();
    }

    let config = state.config().link.clone();
    if !config.enabled {
        state.set_link_runtime(LinkRuntimeState::default());
        remove_link_routes(&state);
        *state.link_error.write().expect("link error lock") = None;
        return Ok(());
    }
    let Some(token) = config.token.filter(|token| !token.is_empty()) else {
        let message = "Link account token is missing";
        state.set_link_runtime(LinkRuntimeState {
            activation: LinkActivation::Error,
            error: Some(message.into()),
            ..LinkRuntimeState::default()
        });
        remove_link_routes(&state);
        anyhow::bail!("{message}");
    };

    state.set_link_runtime(LinkRuntimeState {
        activation: LinkActivation::Starting,
        ..LinkRuntimeState::default()
    });

    // Entitlement preflight is deliberately before any Iroh bind, device
    // registration, SSH server, or relay request. A free/unentitled account
    // must never create Link transport cost.
    let account = match crate::link::AccountClient::production() {
        Ok(account) => account,
        Err(error) => {
            state.set_link_runtime(LinkRuntimeState {
                activation: LinkActivation::Error,
                error: Some(link_error_message(&error)),
                ..LinkRuntimeState::default()
            });
            remove_link_routes(&state);
            return Err(error);
        }
    };
    let entitlement = match account.entitlement(&token).await {
        Ok(entitlement) => entitlement,
        Err(error) => {
            if link_error_status(&error) == Some(reqwest::StatusCode::UNAUTHORIZED) {
                clear_link_credentials(&state);
            }
            state.set_link_runtime(LinkRuntimeState {
                activation: if link_error_status(&error) == Some(reqwest::StatusCode::UNAUTHORIZED)
                {
                    LinkActivation::Dormant
                } else {
                    LinkActivation::Error
                },
                error: Some(link_error_message(&error)),
                ..LinkRuntimeState::default()
            });
            remove_link_routes(&state);
            return Err(error);
        }
    };
    if !entitlement.link_entitled {
        state.set_link_runtime(LinkRuntimeState::from_entitlement(
            LinkActivation::Unentitled,
            &entitlement,
        ));
        remove_link_routes(&state);
        *state.link_error.write().expect("link error lock") = None;
        return Ok(());
    }
    state.set_link_runtime(LinkRuntimeState::from_entitlement(
        LinkActivation::Starting,
        &entitlement,
    ));

    let name = config.device_name.unwrap_or_else(|| {
        hostname::get()
            .ok()
            .and_then(|name| name.into_string().ok())
            .unwrap_or_else(|| "orqella-device".into())
    });
    let ssh_user = config
        .ssh_user
        .or_else(|| std::env::var("USER").ok())
        .or_else(|| std::env::var("USERNAME").ok())
        .unwrap_or_else(|| "orqella".into());
    let secret_path = state.paths.data_dir.join("link/iroh.key");
    let peer_token = state.config().peer_token.clone().unwrap_or_default();
    #[cfg(unix)]
    let dashboard_socket = Some(state.paths.runtime_dir.join("orqella.sock"));
    #[cfg(not(unix))]
    let dashboard_socket = None;
    let link_ssh = match LinkSshServer::start(
        &state.paths.data_dir,
        dashboard_socket,
        state.config().server.port,
    )
    .await
    {
        Ok(link_ssh) => link_ssh,
        Err(error) => {
            state.set_link_runtime(LinkRuntimeState {
                activation: LinkActivation::Error,
                error: Some(link_error_message(&error)),
                ..LinkRuntimeState::default()
            });
            return Err(error);
        }
    };
    let embedded_ssh_port = link_ssh.port();
    let embedded_ssh_fingerprint = link_ssh.fingerprint().to_string();
    let web_endpoint_id = if state.config().web.enabled {
        WebBridge::prepared_endpoint_id(&state.paths).unwrap_or_default()
    } else {
        String::new()
    };
    let machine_id = state.config().machine_id.clone();
    let tailnet = state.tailnet_status();
    let hub_origin = if tailnet.enabled && tailnet.serve_configured {
        tailnet.serve_url
    } else {
        String::new()
    };
    let manager = match LinkManager::start(
        token,
        config.device_id,
        name,
        ssh_user,
        embedded_ssh_port,
        embedded_ssh_fingerprint,
        peer_token,
        state.config().server.port,
        web_endpoint_id,
        machine_id,
        hub_origin,
        state.config().tailnet.enabled,
        config.port,
        entitlement,
        &secret_path,
    )
    .await
    {
        Ok(manager) => manager,
        Err(error) => {
            if link_error_status(&error) == Some(reqwest::StatusCode::UNAUTHORIZED) {
                clear_link_credentials(&state);
            }
            state.set_link_runtime(LinkRuntimeState {
                activation: LinkActivation::Error,
                error: Some(link_error_message(&error)),
                ..LinkRuntimeState::default()
            });
            return Err(error);
        }
    };
    let status = manager.status();
    let device_id = status.device_id.clone();
    link_ssh.set_target_device_id(device_id.clone());
    *state.link_ssh.write().expect("link ssh lock") = Some(Arc::new(link_ssh));
    let device_token = manager.token().to_string();
    let link_peers = manager.peers();
    state.update_config(|config| {
        config.link.device_id = Some(device_id);
        config.link.token = Some(device_token);
        replace_link_routes(config, &link_peers);
    })?;
    *state.link.write().expect("link lock") = Some(Arc::new(manager));
    *state.link_error.write().expect("link error lock") = None;
    state.set_link_runtime(LinkRuntimeState {
        activation: LinkActivation::Running,
        plan: status.link_plan,
        billing_url: status.billing_url,
        trial_end: status.trial_end,
        error: None,
    });
    if let Err(error) = ensure_web_bridge(Arc::clone(&state)).await {
        tracing::warn!(%error, "could not start browser WebRTC bridge");
    }
    Ok(())
}

/// Remove persisted Link routes without touching Direct/Tailnet routes.
fn remove_link_routes(state: &AppState) {
    if state
        .config()
        .peers
        .iter()
        .any(|peer| peer.transport == PeerTransport::Link)
    {
        let _ = state.update_config(|config| {
            config
                .peers
                .retain(|peer| peer.transport != PeerTransport::Link);
        });
    }
}

/// Replace only Link routes, preserving Direct/Tailnet routes.
fn replace_link_routes(config: &mut Config, peers: &[crate::link::LinkPeer]) {
    config
        .peers
        .retain(|peer| peer.transport != PeerTransport::Link);
    for peer in peers {
        let route_id = format!("link-{}", peer.id);
        let machine_id = if peer.machine_id.trim().is_empty() {
            route_id.clone()
        } else {
            peer.machine_id.clone()
        };
        config.peers.push(PeerConfig {
            id: route_id,
            machine_id,
            name: peer.name.clone(),
            transport: PeerTransport::Link,
            url: Some(peer.url.clone()),
            token: peer.token.clone(),
            priority: PeerTransport::Link.default_priority(),
            tailnet_node_id: String::new(),
        });
    }
}

/// Replace the persisted Link routes with the current Link forwards. Used after
/// a manual refresh and by the periodic peer refresh.
pub fn persist_link_peers(state: &AppState, link: &LinkManager) -> Result<()> {
    let peers = link.peers();
    state.update_config(|config| replace_link_routes(config, &peers))
}

pub async fn stop_link(state: Arc<AppState>) {
    let _restart = state.link_restart_lock.lock().await;
    // Release the bridge's hold on the manager so the endpoint and its fixed
    // UDP port are actually dropped. This is also what makes a lapse stop the
    // Iroh/WebRTC endpoint, not just Link authentication.
    let web = state.web.write().expect("web bridge lock").take();
    if let Some(web) = web {
        web.clear_link_manager().await;
        web.stop();
    }
    let old = state.link.write().expect("link lock").take();
    if let Some(link) = old {
        link.shutdown().await;
    }
    if let Some(ssh) = state.link_ssh.write().expect("link ssh lock").take() {
        ssh.stop();
    }
    remove_link_routes(&state);
    state.set_link_runtime(LinkRuntimeState::default());
}

fn load_or_create_admin_token(paths: &Paths) -> Result<String> {
    load_or_create_token(&paths.data_dir.join("admin.token"))
}

fn load_or_create_bootstrap_token(paths: &Paths) -> Result<String> {
    load_or_create_token(&paths.data_dir.join("bootstrap.token"))
}

fn load_or_create_mcp_token(paths: &Paths) -> Result<String> {
    load_or_create_token(&paths.data_dir.join("mcp.token"))
}

fn load_or_create_token(path: &std::path::Path) -> Result<String> {
    if path.is_file() {
        let _ = util::restrict_file(path);
        let token = std::fs::read_to_string(path)?.trim().to_string();
        if !token.is_empty() {
            return Ok(token);
        }
    }
    let token = uuid::Uuid::new_v4().simple().to_string();
    util::write_atomic(path, token.as_bytes())?;
    Ok(token)
}

fn tighten_runtime_permissions(paths: &Paths) {
    for path in [
        paths.data_dir.join("audit.jsonl"),
        paths.data_dir.join("update.json"),
        paths.data_dir.join("update.log"),
        paths.data_dir.join("wake.json"),
        paths.data_dir.join("module-signing.key"),
        paths.data_dir.join("link/iroh.key"),
        paths.data_dir.join("web/iroh.key"),
        paths.config_file.clone(),
        paths.data_dir.join("admin.token"),
        paths.data_dir.join("bootstrap.token"),
        paths.data_dir.join("mcp.token"),
    ] {
        if path.is_file() {
            let _ = util::restrict_file(&path);
        }
    }
    if let Ok(entries) = std::fs::read_dir(&paths.logs_dir) {
        for entry in entries.flatten() {
            if entry.path().is_file() {
                let _ = util::restrict_file(&entry.path());
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(paths.data_dir.join("module-data")) {
        for entry in entries.flatten() {
            if entry.path().is_file() {
                let _ = util::restrict_file(&entry.path());
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(&paths.modules_dir) {
        for entry in entries.flatten() {
            let log = entry.path().join("sidecar.log");
            if std::fs::symlink_metadata(&log).is_ok_and(|metadata| metadata.file_type().is_file())
            {
                let _ = util::restrict_file(&log);
            }
        }
    }
}

fn prune_audit(path: &std::path::Path) {
    const MAX_BYTES: u64 = 2 * 1024 * 1024;
    const KEEP_LINES: usize = 2_000;
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    if metadata.len() <= MAX_BYTES {
        return;
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let lines: Vec<&str> = raw.lines().collect();
    let start = lines.len().saturating_sub(KEEP_LINES);
    let mut kept = lines[start..].join("\n");
    kept.push('\n');
    let _ = crate::util::write_atomic(path, kept.as_bytes());
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    fn paths(root: &std::path::Path) -> Paths {
        Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            runtime_dir: root.join("run"),
            config_file: root.join("config/config.toml"),
            state_file: root.join("data/state.json"),
            modules_dir: root.join("data/modules"),
            workshop_dir: root.join("data/workshop"),
            logs_dir: root.join("data/logs"),
        }
    }

    #[test]
    fn admin_token_is_created_once_private_and_stable() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let first = load_or_create_admin_token(&paths).unwrap();
        assert!(first.len() >= 32);
        let second = load_or_create_admin_token(&paths).unwrap();
        assert_eq!(first, second);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(paths.data_dir.join("admin.token"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn blank_admin_token_is_replaced() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        std::fs::write(paths.data_dir.join("admin.token"), "  \n").unwrap();
        let token = load_or_create_admin_token(&paths).unwrap();
        assert!(!token.trim().is_empty());
        assert_eq!(
            std::fs::read_to_string(paths.data_dir.join("admin.token"))
                .unwrap()
                .trim(),
            token
        );
    }

    #[test]
    fn audit_pruning_keeps_the_newest_lines_and_bounds_the_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("audit.jsonl");
        let line = "x".repeat(900);
        let mut raw = String::new();
        for index in 0..2500 {
            raw.push_str(&format!("{index:04} {line}\n"));
        }
        std::fs::write(&path, raw).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 2 * 1024 * 1024);
        prune_audit(&path);
        let pruned = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = pruned.lines().collect();
        assert_eq!(lines.len(), 2000);
        assert!(lines.last().unwrap().starts_with("2499 "));
    }

    #[test]
    fn audit_pruning_ignores_small_missing_and_binary_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("audit.jsonl");
        prune_audit(&path);
        std::fs::write(&path, "small\n").unwrap();
        prune_audit(&path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "small\n");
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        std::fs::write(&path, vec![0xff_u8; 3 * 1024 * 1024]).unwrap();
        prune_audit(&path);
        // Invalid UTF-8 is left untouched rather than truncated to garbage.
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 3 * 1024 * 1024);
    }

    #[tokio::test]
    async fn app_state_starts_private_and_records_sessions_and_wake_data() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let mut config = Config::default();
        config.audit.enabled = true;
        let state = AppState::new(paths.clone(), config).await.unwrap();

        let session = state.issue_session(false);
        assert!(state.session_valid(&session));
        assert_eq!(state.session_privileged(&session), Some(false));
        let privileged = state.issue_session(true);
        assert_eq!(state.session_privileged(&privileged), Some(true));
        assert!(!state.session_valid(""));
        assert!(!state.session_valid("missing"));
        assert_eq!(state.ws_token("module"), state.ws_token("module"));
        assert_ne!(state.ws_token("module"), state.ws_token("other"));

        state.audit("test.event", json!({"value": 1}));
        let audit = std::fs::read_to_string(paths.data_dir.join("audit.jsonl")).unwrap();
        assert!(audit.contains("test.event"));
        assert!(audit.contains("\"value\":1"));

        let interface = crate::wake::WakeInterface {
            name: "enp6s0".into(),
            mac: "aa:bb:cc:dd:ee:ff".into(),
            ip: "192.168.68.10".parse().unwrap(),
            netmask: "255.255.255.0".parse().unwrap(),
            broadcast: "192.168.68.255".parse().unwrap(),
        };
        state
            .record_wake_interfaces("link-peer", "Peer", vec![interface])
            .unwrap();
        assert!(paths.data_dir.join("wake.json").is_file());
        assert!(state.wake_cache_fresh("link-peer"));

        state
            .update_config(|config| config.theme = "signal".into())
            .unwrap();
        assert_eq!(state.config().theme, "signal");
        let saved = std::fs::read_to_string(&paths.config_file).unwrap();
        assert!(saved.contains("theme = \"signal\""));
    }

    #[tokio::test]
    async fn stopping_an_unstarted_link_is_safe_and_resets_peers() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let mut config = Config::default();
        config.peers.push(crate::config::PeerConfig {
            id: "link-test".into(),
            machine_id: "link-test".into(),
            name: "Test".into(),
            transport: crate::config::PeerTransport::Link,
            url: None,
            token: "t".into(),
            priority: 100,
            tailnet_node_id: String::new(),
        });
        let state = AppState::new(paths, config).await.unwrap();
        stop_link(Arc::clone(&state)).await;
        assert!(state.config().peers.is_empty());
        assert!(!state.link_status().relay_active);
        assert_eq!(state.link_runtime().activation, LinkActivation::Dormant);
    }

    fn route(
        id: &str,
        machine_id: &str,
        name: &str,
        transport: PeerTransport,
        priority: u8,
        url: &str,
    ) -> PeerConfig {
        PeerConfig {
            id: id.into(),
            machine_id: machine_id.into(),
            name: name.into(),
            transport,
            url: Some(url.into()),
            token: format!("{id}-token"),
            priority,
            tailnet_node_id: String::new(),
        }
    }

    fn route_health(peer: &PeerConfig, online: bool, latency_ms: u128) -> PeerHealth {
        PeerHealth {
            id: peer.id.clone(),
            machine_id: peer.effective_machine_id().into(),
            name: peer.name.clone(),
            online,
            latency_ms,
            error: (!online).then(|| "offline".into()),
            url: peer.url.clone(),
            checked_at: crate::util::now_iso(),
            transport: peer.transport.as_str().into(),
            priority: peer.priority,
        }
    }

    #[tokio::test]
    async fn machine_routes_resolve_by_priority_and_health() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let link = route(
            "link-peer",
            "machine-1",
            "Peer",
            PeerTransport::Link,
            100,
            "http://127.0.0.1:41000",
        );
        let tailnet = route(
            "tailnet-peer",
            "machine-1",
            "Peer",
            PeerTransport::Tailnet,
            10,
            "https://peer.example.ts.net:9443",
        );
        let config = Config {
            machine_id: "local-machine".into(),
            peers: vec![link.clone(), tailnet.clone()],
            ..Config::default()
        };
        let state = AppState::new(paths, config).await.unwrap();
        {
            let mut health = state.peer_health.write().expect("peer health lock");
            health.insert(link.id.clone(), route_health(&link, true, 40));
            health.insert(tailnet.id.clone(), route_health(&tailnet, true, 5));
        }

        let views = state.machine_views();
        assert_eq!(views.len(), 1, "{views:?}");
        assert_eq!(views[0].id, "machine-1");
        assert_eq!(
            views[0].transports,
            vec!["tailnet".to_string(), "link".to_string()]
        );
        assert_eq!(views[0].active_transport.as_deref(), Some("tailnet"));
        assert!(views[0].online);
        assert_eq!(state.machine_peers().len(), 1);

        let resolved = state.resolve_peer("machine-1").expect("resolved route");
        assert_eq!(resolved.id, "machine-1");
        assert_eq!(resolved.transport, PeerTransport::Tailnet);
        assert_eq!(
            resolved.url.as_deref(),
            Some("https://peer.example.ts.net:9443")
        );

        // A failed preferred route falls back to the next healthy route.
        state
            .peer_health
            .write()
            .expect("peer health lock")
            .insert(tailnet.id.clone(), route_health(&tailnet, false, 0));
        let fallback = state.resolve_peer("machine-1").expect("fallback route");
        assert_eq!(fallback.transport, PeerTransport::Link);
        let view = &state.machine_views()[0];
        assert_eq!(view.active_transport.as_deref(), Some("link"));

        // With no healthy route, the highest-priority route is still returned
        // so callers get a useful error instead of "unknown machine".
        state
            .peer_health
            .write()
            .expect("peer health lock")
            .insert(link.id.clone(), route_health(&link, false, 0));
        let offline = state.resolve_peer("machine-1").expect("offline route");
        assert_eq!(offline.transport, PeerTransport::Tailnet);
        assert!(!state.machine_views()[0].online);
    }

    #[tokio::test]
    async fn stopping_link_preserves_tailnet_routes() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let link = route(
            "link-peer",
            "machine-1",
            "Peer",
            PeerTransport::Link,
            100,
            "http://127.0.0.1:41000",
        );
        let tailnet = route(
            "tailnet-peer",
            "machine-1",
            "Peer",
            PeerTransport::Tailnet,
            10,
            "https://peer.example.ts.net:9443",
        );
        let config = Config {
            machine_id: "local-machine".into(),
            peers: vec![link, tailnet.clone()],
            ..Config::default()
        };
        let state = AppState::new(paths, config).await.unwrap();
        stop_link(Arc::clone(&state)).await;
        let peers = state.config().peers.clone();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].id, tailnet.id);
        assert_eq!(peers[0].transport, PeerTransport::Tailnet);
    }

    #[tokio::test]
    async fn tailnet_endpoints_allow_the_active_dns_name_and_origin() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let state = AppState::new(paths, Config::default()).await.unwrap();
        state.set_tailnet_endpoints(
            Some("eoludesk.tail2be64f.ts.net."),
            Some("https://eoludesk.tail2be64f.ts.net:9443/"),
        );
        assert!(state.tailnet_host_allowed("eoludesk.tail2be64f.ts.net"));
        assert!(state.tailnet_host_allowed("EOLUDESK.tail2be64f.ts.net."));
        assert!(state.tailnet_origin_allowed("https://eoludesk.tail2be64f.ts.net:9443"));
        assert!(!state.tailnet_origin_allowed("https://evil.tail2be64f.ts.net:9443"));
        assert!(!state.tailnet_host_allowed("eoluserv.tail2be64f.ts.net"));
        state.stop_tailnet();
        assert!(!state.tailnet_host_allowed("eoludesk.tail2be64f.ts.net"));
        assert!(!state.tailnet_origin_allowed("https://eoludesk.tail2be64f.ts.net:9443"));
    }

    #[test]
    fn replacing_link_routes_preserves_other_transports() {
        let mut config = Config {
            machine_id: "local-machine".into(),
            peers: vec![route(
                "tailnet-peer",
                "machine-1",
                "Peer",
                PeerTransport::Tailnet,
                10,
                "https://peer.example.ts.net:9443",
            )],
            ..Config::default()
        };
        replace_link_routes(
            &mut config,
            &[crate::link::LinkPeer {
                id: "device-1".into(),
                machine_id: "machine-1".into(),
                name: "Peer".into(),
                url: "http://127.0.0.1:41000".into(),
                token: "link-token".into(),
            }],
        );
        assert_eq!(config.peers.len(), 2);
        assert!(
            config
                .peers
                .iter()
                .any(|peer| peer.transport == PeerTransport::Tailnet)
        );
        let link = config
            .peers
            .iter()
            .find(|peer| peer.transport == PeerTransport::Link)
            .expect("link route");
        assert_eq!(link.id, "link-device-1");
        assert_eq!(link.machine_id, "machine-1");
        assert_eq!(link.priority, 100);
        assert_eq!(
            config
                .peers
                .iter()
                .filter(|peer| peer.effective_machine_id() == "machine-1")
                .count(),
            2
        );
    }

    #[test]
    fn legacy_link_peers_without_machine_id_keep_the_link_route_id() {
        let mut config = Config::default();
        replace_link_routes(
            &mut config,
            &[crate::link::LinkPeer {
                id: "device-2".into(),
                machine_id: String::new(),
                name: "Old peer".into(),
                url: "http://127.0.0.1:41001".into(),
                token: "link-token".into(),
            }],
        );
        assert_eq!(config.peers[0].machine_id, "link-device-2");
    }

    #[tokio::test]
    async fn dormant_link_does_not_start_link_web_or_ssh() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let config = Config {
            web: crate::config::WebConfig {
                enabled: true,
                ..crate::config::WebConfig::default()
            },
            ..Config::default()
        };
        let state = AppState::new(paths, config).await.unwrap();
        assert!(state.link.read().expect("link lock").is_none());
        assert!(state.link_ssh.read().expect("link ssh lock").is_none());
        assert!(state.web.read().expect("web bridge lock").is_none());
        assert_eq!(state.link_runtime().activation, LinkActivation::Dormant);
        assert_eq!(state.link_status().activation, "dormant");
        assert!(!state.link_status().enabled);
    }

    #[tokio::test]
    async fn restarting_a_disabled_link_removes_only_link_routes() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let link = route(
            "link-peer",
            "machine-1",
            "Peer",
            PeerTransport::Link,
            100,
            "http://127.0.0.1:41000",
        );
        let tailnet = route(
            "tailnet-peer",
            "machine-1",
            "Peer",
            PeerTransport::Tailnet,
            10,
            "https://peer.example.ts.net:9443",
        );
        let config = Config {
            machine_id: "local-machine".into(),
            peers: vec![link, tailnet.clone()],
            ..Config::default()
        };
        let state = AppState::new(paths, config).await.unwrap();
        restart_link(Arc::clone(&state)).await.unwrap();
        let peers = state.config().peers.clone();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].transport, PeerTransport::Tailnet);
        assert_eq!(state.link_runtime().activation, LinkActivation::Dormant);
    }

    #[tokio::test]
    async fn missing_link_token_removes_link_routes_preserving_tailnet() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let config = Config {
            machine_id: "local-machine".into(),
            link: crate::config::LinkConfig {
                enabled: true,
                token: None,
                ..crate::config::LinkConfig::default()
            },
            peers: vec![
                route(
                    "link-peer",
                    "machine-1",
                    "Peer",
                    PeerTransport::Link,
                    100,
                    "http://127.0.0.1:41000",
                ),
                route(
                    "tailnet-peer",
                    "machine-1",
                    "Peer",
                    PeerTransport::Tailnet,
                    10,
                    "https://peer.example.ts.net:9443",
                ),
            ],
            ..Config::default()
        };
        let state = AppState::new(paths, config).await.unwrap();
        assert!(restart_link(Arc::clone(&state)).await.is_err());
        let peers = state.config().peers.clone();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].transport, PeerTransport::Tailnet);
    }

    #[tokio::test]
    async fn unentitled_runtime_reports_billing_and_no_running_link() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let state = AppState::new(paths, Config::default()).await.unwrap();
        let entitlement = Entitlement {
            link_entitled: false,
            link_plan: "link_pro".into(),
            relay_enabled: false,
            max_devices: 0,
            billing_url: "https://link.orqella.io/account/billing".into(),
            trial_end: None,
        };
        state.set_link_runtime(LinkRuntimeState::from_entitlement(
            LinkActivation::Unentitled,
            &entitlement,
        ));
        let status = state.link_status();
        assert_eq!(status.activation, "unentitled");
        assert!(!status.enabled);
        assert!(!status.link_entitled);
        assert_eq!(status.link_plan, "link_pro");
        assert_eq!(
            status.billing_url,
            "https://link.orqella.io/account/billing"
        );
    }
}
