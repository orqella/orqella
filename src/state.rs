use crate::agent::BuildManager;
use crate::config::{Config, Paths, PeerConfig};
use crate::downloads::DownloadStore;
use crate::fleet::{FleetAuth, FleetPeer};
use crate::modules::SidecarManager;
use crate::modules::signing;
use crate::modules::store::ModuleStore;
use crate::pairing::PairingStore;
use crate::peers::{MachineView, PeerHealth};
use crate::tailnet::TailnetManager;
use crate::util;
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
struct SessionRecord {
    expires: Instant,
    privileged: bool,
}

pub struct AppState {
    pub paths: Paths,
    pub config: RwLock<Arc<Config>>,
    pub modules: Arc<ModuleStore>,
    pub sidecars: Arc<SidecarManager>,
    pub downloads: DownloadStore,
    pub builder: Arc<BuildManager>,
    pub pairing: Arc<PairingStore>,
    pub fleet_auth: FleetAuth,
    pub fleet_cache: RwLock<Vec<FleetPeer>>,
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
    pub shell_lock: tokio::sync::Mutex<()>,
    pub dashboards_lock: tokio::sync::Mutex<()>,
    pub client: reqwest::Client,
    /// Client for the module index and its release archives. Unlike the
    /// loopback client, it follows a small number of redirects for public
    /// release assets.
    pub index_client: reqwest::Client,
    pub started: Instant,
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
            pairing,
            fleet_auth: FleetAuth::new(),
            fleet_cache: RwLock::new(Vec::new()),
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
            shell_lock: tokio::sync::Mutex::new(()),
            dashboards_lock: tokio::sync::Mutex::new(()),
            client,
            index_client,
            started: Instant::now(),
            admin_token,
            bootstrap_token,
            mcp_token,
        });
        if state.config().tailnet.enabled {
            // Tailscale detection and Serve setup can block on the admin
            // console or a slow daemon; keep startup non-blocking.
            let tailnet_state = Arc::clone(&state);
            tokio::spawn(async move {
                tailnet_state.start_tailnet().await;
            });
        }
        Ok(state)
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
        self.set_fleet_peers(Vec::new());
    }

    pub fn fleet_peers(&self) -> Vec<FleetPeer> {
        self.fleet_cache.read().expect("fleet cache lock").clone()
    }

    pub fn set_fleet_peers(&self, peers: Vec<FleetPeer>) {
        *self.fleet_cache.write().expect("fleet cache lock") = peers;
    }

    /// Refresh the discovered tailnet fleet without rebuilding the full
    /// Tailscale status. Used by the dashboard's explicit Refresh action.
    pub async fn refresh_fleet(&self) {
        let status = self.tailnet_status();
        if !status.running {
            return;
        }
        let fleet = crate::fleet::discover(self, &status).await;
        if let Some(manager) = self.tailnet.read().expect("tailnet lock").clone() {
            manager.set_fleet_status(&fleet);
        }
        self.set_fleet_peers(fleet);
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

    /// All routes for one machine, sorted by preference. A discovered tailnet
    /// hub is represented as a synthetic tailnet route with no pair token.
    pub fn routes_for_machine(&self, id: &str) -> Vec<PeerConfig> {
        let config = self.config();
        let mut routes = config
            .peers
            .iter()
            .filter(|peer| peer.effective_machine_id() == id || peer.id == id)
            .cloned()
            .collect::<Vec<_>>();
        if routes.is_empty()
            && let Some(fleet) = self
                .fleet_peers()
                .into_iter()
                .find(|peer| peer.id() == id || peer.node_id == id || peer.machine_id == id)
        {
            routes.push(PeerConfig {
                id: fleet.id().to_string(),
                machine_id: fleet.id().to_string(),
                name: fleet.name,
                transport: crate::config::PeerTransport::Tailnet,
                url: Some(fleet.url),
                token: String::new(),
                priority: 100,
                tailnet_node_id: fleet.node_id,
            });
        }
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
        let fleet = self.fleet_peers();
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
                }
            })
            .collect::<Vec<_>>();
        let mut represented = views
            .iter()
            .map(|view| view.id.clone())
            .collect::<HashSet<_>>();
        let paired_urls = config
            .peers
            .iter()
            .filter_map(|peer| peer.url.as_deref())
            .map(|url| url.trim_end_matches('/'))
            .collect::<HashSet<_>>();
        for peer in fleet {
            let id = peer.id().to_string();
            if represented.contains(&id) || paired_urls.contains(peer.url.trim_end_matches('/')) {
                continue;
            }
            represented.insert(id.clone());
            let probe = health.get(&id);
            let online = probe.map(|health| health.online).unwrap_or(peer.online);
            views.push(MachineView {
                id,
                name: peer.name,
                online,
                local: false,
                transports: vec!["tailnet".into()],
                active_transport: Some("tailnet".into()),
                latency_ms: probe
                    .map(|health| health.latency_ms)
                    .unwrap_or(peer.latency_ms as u128),
                error: if online {
                    None
                } else {
                    probe.and_then(|health| health.error.clone()).or(peer.error)
                },
                checked_at: probe
                    .map(|health| health.checked_at.clone())
                    .unwrap_or(peer.checked_at),
            });
        }
        views.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then_with(|| left.id.cmp(&right.id))
        });
        views
    }

    /// One resolved route per machine. Used by update and inventory loops so a
    /// machine with multiple routes is contacted once, not twice.
    pub fn machine_peers(&self) -> Vec<PeerConfig> {
        self.machine_views()
            .into_iter()
            .filter_map(|view| self.resolve_peer(&view.id))
            .collect()
    }

    pub fn machine_online(&self, id: &str) -> bool {
        let config = self.config();
        let health = self.peer_health.read().expect("peer health lock");
        if config.peers.iter().any(|peer| {
            peer.effective_machine_id() == id
                && health.get(&peer.id).is_some_and(|health| health.online)
        }) {
            return true;
        }
        drop(health);
        self.fleet_peers()
            .iter()
            .any(|peer| peer.id() == id && peer.online)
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
    use crate::config::PeerTransport;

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
            .record_wake_interfaces("peer-1", "Peer", vec![interface])
            .unwrap();
        assert!(paths.data_dir.join("wake.json").is_file());
        assert!(state.wake_cache_fresh("peer-1"));

        state
            .update_config(|config| config.theme = "signal".into())
            .unwrap();
        assert_eq!(state.config().theme, "signal");
        let saved = std::fs::read_to_string(&paths.config_file).unwrap();
        assert!(saved.contains("theme = \"signal\""));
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
        let direct = route(
            "direct-peer",
            "machine-1",
            "Peer",
            PeerTransport::Direct,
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
            peers: vec![direct.clone(), tailnet.clone()],
            ..Config::default()
        };
        let state = AppState::new(paths, config).await.unwrap();
        {
            let mut health = state.peer_health.write().expect("peer health lock");
            health.insert(direct.id.clone(), route_health(&direct, true, 40));
            health.insert(tailnet.id.clone(), route_health(&tailnet, true, 5));
        }

        let views = state.machine_views();
        assert_eq!(views.len(), 1, "{views:?}");
        assert_eq!(views[0].id, "machine-1");
        assert_eq!(
            views[0].transports,
            vec!["tailnet".to_string(), "direct".to_string()]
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
        assert_eq!(fallback.transport, PeerTransport::Direct);
        let view = &state.machine_views()[0];
        assert_eq!(view.active_transport.as_deref(), Some("direct"));

        // With no healthy route, the highest-priority route is still returned
        // so callers get a useful error instead of "unknown machine".
        state
            .peer_health
            .write()
            .expect("peer health lock")
            .insert(direct.id.clone(), route_health(&direct, false, 0));
        let offline = state.resolve_peer("machine-1").expect("offline route");
        assert_eq!(offline.transport, PeerTransport::Tailnet);
        assert!(!state.machine_views()[0].online);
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
}
