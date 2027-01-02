use crate::agent::BuildManager;
use crate::config::{Config, Paths, PeerConfig, PeerTransport};
use crate::downloads::DownloadStore;
use crate::fleet::{FleetAuth, FleetPeer};
use crate::modules::SidecarManager;
use crate::modules::signing;
use crate::modules::store::ModuleStore;
use crate::pairing::{AccessLease, PairLease, PairingStore};
use crate::peers::{MachineView, PeerHealth};
use crate::shells::store::Registry;
use crate::tailnet::TailnetManager;
use crate::util;
use anyhow::Result;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

tokio::task_local! {
    // Only a verified request category. No login, address or token.
    pub(crate) static AUDIT_INITIATOR: Option<&'static str>;
}

struct Session {
    id: uuid::Uuid,
    principal: [u8; 32],
    live: tokio::sync::watch::Sender<()>,
    shells: HashMap<String, uuid::Uuid>,
    expires: Instant,
    pair: Option<PairLease>,
}

impl Session {
    fn lease(&self) -> AccessLease {
        AccessLease::Session {
            id: self.id,
            expires: self.expires,
            live: self.live.subscribe(),
            home: None,
            card: None,
            pair: self.pair.clone(),
        }
    }

    fn valid(&self, now: Instant) -> bool {
        self.expires > now && self.pair.as_ref().is_none_or(PairLease::valid)
    }
}

struct SocketGrant {
    token: String,
    owner: Option<AccessLease>,
    backend: Option<uuid::Uuid>,
}

// Keep no session credential or installation history in a sign-out marker.
// A successful Serve exchange rotates the challenge, never the old cookie.
struct Reconnect {
    expires: Instant,
    challenge: uuid::Uuid,
    // A generation identifier is not a credential. The client must still
    // present a new single-use proof for this exact pairing.
    pairing: Option<uuid::Uuid>,
}

pub struct AppState {
    pub paths: Paths,
    pub config: RwLock<Arc<Config>>,
    pub modules: Arc<ModuleStore>,
    pub sidecars: Arc<SidecarManager>,
    pub downloads: DownloadStore,
    pub builder: Arc<BuildManager>,
    pub pairing: Arc<PairingStore>,
    pub approvals: Option<crate::approvals::ApprovalStore>,
    pub fleet_auth: FleetAuth,
    pub fleet_cache: RwLock<Vec<FleetPeer>>,
    pub(crate) fleet_verified: std::sync::atomic::AtomicBool,
    pub tailnet: RwLock<Option<Arc<TailnetManager>>>,
    pub(crate) tailnet_lock: tokio::sync::Mutex<()>,
    pub tailnet_hosts: RwLock<HashSet<String>>,
    pub tailnet_origins: RwLock<HashSet<String>>,
    pub peer_health: RwLock<HashMap<String, PeerHealth>>,
    pub(crate) peer_probes: Mutex<HashMap<String, uuid::Uuid>>,
    pub wake_cache: RwLock<crate::wake::WakeCache>,
    /// Last user-driven wake attempt per peer. Asset requests for an offline
    /// machine must not each send another magic packet.
    sessions: RwLock<HashMap<String, Session>>,
    shell_session_revision: Mutex<Option<uuid::Uuid>>,
    reconnects: Mutex<HashMap<[u8; 32], Reconnect>>,
    pub(crate) browser_entries: Mutex<crate::http::browser_entry::Entries>,
    pub(crate) app_access: Mutex<crate::http::app_access::Access>,
    ws_tokens: RwLock<HashMap<String, Vec<SocketGrant>>>,
    pub(crate) pairing_lock: Mutex<()>,
    /// Validated peer embed declarations from the latest dashboard inventory.
    /// Public module bootstraps never start peer requests.
    pub(crate) peer_frames: RwLock<HashMap<String, PeerFramePolicy>>,
    audit_lock: Mutex<()>,
    pub update_lock: tokio::sync::Mutex<()>,
    pub shell_lock: tokio::sync::Mutex<()>,
    pub dashboards_lock: tokio::sync::Mutex<()>,
    pub(crate) dashboard_syncs: Mutex<HashMap<String, crate::http::dashboards::SyncAttempt>>,
    pub client: reqwest::Client,
    #[cfg(test)]
    pub(crate) test_peer_tls: std::sync::OnceLock<Arc<tokio_rustls::rustls::ClientConfig>>,
    /// Client for the module index and its release archives. Unlike the
    /// loopback client, it follows a small number of redirects for public
    /// release assets.
    pub index_client: reqwest::Client,
    pub(crate) github_client: reqwest::Client,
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

pub(crate) struct PeerFramePolicy {
    pub node: String,
    pub module: String,
    pub sources: String,
}

impl AppState {
    // Only a unit-test hub can supply a private trust root. Shipped clients
    // always use the connector's normal certificate and name verification.
    pub(crate) fn peer_ws_connector(&self) -> Option<tokio_tungstenite::Connector> {
        #[cfg(test)]
        if let Some(client) = self.test_peer_tls.get() {
            return Some(tokio_tungstenite::Connector::Rustls(client.clone()));
        }
        None
    }

    pub async fn new(paths: Paths, mut config: Config) -> Result<Arc<Self>> {
        tighten_runtime_permissions(&paths);
        let modules = Arc::new(ModuleStore::load(paths.clone()).await?);
        let signing_key = signing::load_or_create_key(&paths)?;
        let public_key = signing::public_key_hex(&signing_key);
        let mut config_changed = config.ensure_machine_id();
        let pairing = Arc::new(PairingStore::load(
            paths.data_dir.join("paired-devices.json"),
        ));
        // Retired credentials and interrupted revocations must not leave a
        // saved route shadowing an independently verified fleet machine.
        let before = config.peers.len();
        if pairing.available().is_ok() {
            config
                .peers
                .retain(|peer| pairing.route_lease(peer).is_ok());
        }
        config_changed |= before != config.peers.len();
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
        let approvals = match crate::approvals::ApprovalStore::open(
            &paths.data_dir,
            &config.machine_id,
        ) {
            Ok(store) => Some(store),
            Err(error) => {
                tracing::warn!(%error, "cannot load scoped approvals; remembered access paused");
                None
            }
        };
        modules.set_trusted_keys(config.trusted_module_keys.clone());
        let sidecars = Arc::new(SidecarManager::new(
            config.sidecar.clone(),
            paths.runtime_dir.clone(),
            paths.logs_dir.clone(),
            paths.data_dir.join("sidecar-venvs"),
            vec![paths.config_dir.clone(), paths.data_dir.clone()],
        ));
        modules.attach_sidecars(&sidecars);
        let builder = Arc::new(BuildManager::new(
            paths.clone(),
            config.agent.clone(),
            Arc::clone(&sidecars),
        ));
        let hub_tls = crate::update::hub_tls()?;
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(hub_tls.clone())
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(std::time::Duration::from_secs(10))
            .pool_idle_timeout(std::time::Duration::from_secs(30))
            .pool_max_idle_per_host(8)
            .build()?;
        let github_client = reqwest::Client::builder()
            .https_only(true)
            .tls_backend_preconfigured(crate::update::distribution_tls()?)
            .redirect(reqwest::redirect::Policy::limited(5))
            .no_proxy()
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()?;
        let index_client = reqwest::Client::builder()
            .tls_backend_preconfigured(hub_tls)
            .redirect(reqwest::redirect::Policy::limited(5))
            .no_proxy()
            .connect_timeout(std::time::Duration::from_secs(10))
            .pool_idle_timeout(std::time::Duration::from_secs(30))
            .pool_max_idle_per_host(4)
            .build()?;
        let wake_cache = crate::wake::WakeCache::load(&paths.data_dir.join("wake.json"));
        // Even with automatic discovery off, an explicit re-pairing can
        // retire an old binding. Only show discovered rows when opted in.
        let remembered = crate::fleet::remembered(&paths);
        if let Err(error) = &remembered {
            tracing::warn!(%error, "cannot read local fleet bindings; pausing Tailnet routes");
        }
        let admin_token = load_or_create_admin_token(&paths)?;
        let bootstrap_token = load_or_create_bootstrap_token(&paths)?;
        let mcp_token = if config.mcp.enabled {
            Some(load_or_create_mcp_token(&paths)?)
        } else {
            None
        };
        let state = Arc::new(Self {
            paths,
            config: RwLock::new(Arc::new(config)),
            modules,
            sidecars,
            downloads: DownloadStore::new(),
            builder,
            pairing,
            approvals,
            fleet_auth: FleetAuth::new(),
            fleet_verified: std::sync::atomic::AtomicBool::new(remembered.is_ok()),
            fleet_cache: RwLock::new(remembered.unwrap_or_default()),
            tailnet: RwLock::new(None),
            tailnet_lock: tokio::sync::Mutex::new(()),
            tailnet_hosts: RwLock::new(HashSet::new()),
            tailnet_origins: RwLock::new(HashSet::new()),
            peer_health: RwLock::new(HashMap::new()),
            peer_probes: Mutex::default(),
            wake_cache: RwLock::new(wake_cache),
            sessions: RwLock::new(HashMap::new()),
            shell_session_revision: Mutex::new(None),
            reconnects: Mutex::default(),
            browser_entries: Mutex::default(),
            app_access: Mutex::default(),
            ws_tokens: RwLock::new(HashMap::new()),
            pairing_lock: Mutex::new(()),
            peer_frames: RwLock::new(HashMap::new()),
            audit_lock: Mutex::new(()),
            update_lock: tokio::sync::Mutex::new(()),
            shell_lock: tokio::sync::Mutex::new(()),
            dashboards_lock: tokio::sync::Mutex::new(()),
            dashboard_syncs: Mutex::new(HashMap::new()),
            client,
            #[cfg(test)]
            test_peer_tls: Default::default(),
            index_client,
            github_client,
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
                let _guard = tailnet_state.tailnet_lock.lock().await;
                tailnet_state.start_tailnet().await;
            });
        }
        // CLI changes must also close idle connections without waiting for a
        // request. No registry I/O until an installed dashboard is opened.
        let weak = Arc::downgrade(&state);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let Some(state) = weak.upgrade() else { break };
                state.refresh_shell_sessions();
            }
        });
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
        let changed = {
            let mut previous = self.tailnet_hosts.write().expect("tailnet hosts lock");
            let changed = *previous != hosts;
            *previous = hosts;
            changed
        };
        let origin_changed = {
            let mut previous = self.tailnet_origins.write().expect("tailnet origins lock");
            let changed = *previous != origins;
            *previous = origins;
            changed
        };
        if changed || origin_changed {
            self.browser_entries
                .lock()
                .expect("browser entries")
                .clear();
        }
        if changed {
            let mut access = self.app_access.lock().expect("app grants");
            access.homes.clear();
            access.links.clear();
        }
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

    // Startup and HTTP changes hold tailnet_lock across the config and route change.
    pub(crate) async fn start_tailnet(self: &Arc<Self>) {
        if !self.config().tailnet.enabled {
            return;
        }
        let manager = crate::tailnet::TailnetManager::start(Arc::clone(self)).await;
        *self.tailnet.write().expect("tailnet lock") = Some(manager);
    }

    pub fn stop_tailnet(&self) {
        self.app_access.lock().expect("app grants").homes.clear();
        self.tailnet.write().expect("tailnet lock").take();
        self.set_tailnet_endpoints(None, None);
        // Keep the established discovery bindings during a Direct outage.
        self.set_fleet_peers(
            self.fleet_peers()
                .into_iter()
                .map(crate::fleet::pause)
                .collect(),
        );
        self.withdraw_invalid_routes();
        self.withdraw_native_sessions(&self.tailnet_status());
    }

    /// Drop the session sender to wake idle streams and socket owners. A
    /// recovered route may mint fresh proof, never revive a previous cookie.
    pub(crate) fn withdraw_native_sessions(&self, status: &crate::tailnet::TailnetStatus) {
        let enabled = self.config().tailnet.enabled;
        if let Some(approvals) = &self.approvals {
            approvals.retire_live(|scope| match &scope.owner.transport {
                crate::approvals::Transport::Tailnet { node } => {
                    !enabled || status.verified_node(node).is_none()
                }
                _ => false,
            });
        }
        let verified = |lease: &PairLease| {
            lease.tailnet_node_id.as_deref().is_none_or(|node| {
                enabled
                    && status.verified_node(node).is_some()
                    && self.binding_allows(&lease.machine_id, node)
            })
        };
        self.sessions
            .write()
            .expect("session lock")
            .retain(|_, session| session.pair.as_ref().is_none_or(verified));
        self.pairing.retain_native_codes(verified);
    }

    pub(crate) fn end_session(&self, id: uuid::Uuid) {
        self.sessions
            .write()
            .expect("session lock")
            .retain(|_, session| session.id != id);
    }

    pub fn fleet_peers(&self) -> Vec<FleetPeer> {
        self.fleet_cache.read().expect("fleet cache lock").clone()
    }

    pub fn set_fleet_peers(&self, peers: Vec<FleetPeer>) {
        // Explicit ping results belong to the prior discovery snapshot.
        let mut probes = self.peer_probes.lock().expect("peer probes");
        let config = self.config();
        let mut health = self.peer_health.write().expect("peer health lock");
        let configured = |id: &String| config.peers.iter().any(|p| &p.id == id);
        probes.retain(|id, _| configured(id));
        health.retain(|id, _| configured(id));
        *self.fleet_cache.write().expect("fleet cache lock") = peers;
    }

    pub(crate) fn withdraw_invalid_routes(&self) {
        let mut probes = self.peer_probes.lock().expect("peer probes");
        let mut health = self.peer_health.write().expect("peer health lock");
        for peer in &self.config().peers {
            if peer.transport == PeerTransport::Tailnet && self.peer_url(peer).is_none() {
                probes.remove(&peer.id);
                health.remove(&peer.id);
            }
        }
        for peer in self.fleet_peers() {
            if !self.tailnet_verified(&peer.node_id, &peer.url) {
                probes.remove(peer.id());
                health.remove(peer.id());
            }
        }
    }

    /// Recheck the node map before contacting any saved addresses.
    pub async fn refresh_fleet(&self) {
        let _guard = self.tailnet_lock.lock().await;
        let Some(manager) = self.tailnet.read().expect("tailnet lock").clone() else {
            return;
        };
        manager.refresh(self).await;
    }

    pub fn config(&self) -> Arc<Config> {
        self.config.read().expect("config lock").clone()
    }

    pub fn update_config(&self, change: impl FnOnce(&mut Config)) -> Result<()> {
        self.update_config_if(|_| true, change)?;
        Ok(())
    }

    pub(crate) fn update_config_if(
        &self,
        current: impl FnOnce(&Config) -> bool,
        change: impl FnOnce(&mut Config),
    ) -> Result<Option<Arc<Config>>> {
        let mut guard = self.config.write().expect("config lock");
        if !current(&guard) {
            return Ok(None);
        }
        let mut candidate = (**guard).clone();
        change(&mut candidate);
        candidate.save(&self.paths)?;
        if candidate.agent != guard.agent {
            self.builder.set_agent(candidate.agent.clone());
        }
        let updated = Arc::new(candidate);
        let previous = std::mem::replace(&mut *guard, updated.clone());
        drop(guard);
        if let Some(approvals) = &self.approvals {
            let all = previous.machine_id != updated.machine_id
                || previous.server.allow_remote != updated.server.allow_remote
                || previous.server.dashboard != updated.server.dashboard;
            let tailnet = previous.tailnet.enabled != updated.tailnet.enabled
                || previous.tailnet.serve_port != updated.tailnet.serve_port
                || previous.tailnet.browser_control != updated.tailnet.browser_control
                || previous.tailnet.browser_users != updated.tailnet.browser_users;
            if all || tailnet || previous.proxy != updated.proxy {
                approvals.retire_live(|scope| {
                    all || tailnet
                        && !matches!(scope.owner.transport, crate::approvals::Transport::Local)
                        || matches!(&scope.resource, crate::approvals::Resource::App { mount, .. }
                            if previous.proxy(mount) != updated.proxy(mount))
                });
            }
        }
        if previous.machine_id != updated.machine_id
            || previous.tailnet.enabled != updated.tailnet.enabled
            || previous.tailnet.serve_port != updated.tailnet.serve_port
            || previous.tailnet.browser_control != updated.tailnet.browser_control
            || previous.tailnet.browser_users != updated.tailnet.browser_users
            || previous.tailnet.fleet != updated.tailnet.fleet
            || previous.server.allow_remote != updated.server.allow_remote
            || previous.proxy != updated.proxy
            || previous.server.dashboard != updated.server.dashboard
        {
            self.app_access.lock().expect("app grants").links.clear();
        }
        if !previous.tailnet.home_apps.is_empty()
            && (previous.machine_id != updated.machine_id
                || previous.tailnet.enabled != updated.tailnet.enabled
                || previous.tailnet.browser_control != updated.tailnet.browser_control
                || previous.tailnet.browser_users != updated.tailnet.browser_users
                || previous.tailnet.home_apps != updated.tailnet.home_apps
                || previous
                    .tailnet
                    .home_apps
                    .iter()
                    .any(|app| previous.proxy(&app.mount) != updated.proxy(&app.mount)))
        {
            self.app_access.lock().expect("app grants").homes.clear();
        }
        if previous.peers != updated.peers {
            let mut probes = self.peer_probes.lock().expect("peer probes");
            let mut health = self.peer_health.write().expect("peer health lock");
            for route in previous.peers.iter().chain(&updated.peers) {
                if !previous.peers.contains(route) || !updated.peers.contains(route) {
                    probes.remove(&route.id);
                    health.remove(&route.id);
                }
            }
        }
        Ok(Some(updated))
    }

    fn tailnet_verified(&self, id: &str, url: &str) -> bool {
        self.config().tailnet.enabled
            && self
                .tailnet
                .read()
                .expect("tailnet lock")
                .as_ref()
                .is_some_and(|manager| manager.verifies(id, url))
    }

    pub(crate) fn binding_allows(&self, machine: &str, node: &str) -> bool {
        self.fleet_verified
            .load(std::sync::atomic::Ordering::Acquire)
            && self
                .fleet_cache
                .read()
                .expect("fleet cache lock")
                .iter()
                .all(|p| p.id() != machine || (!p.reserved && !p.changed && p.node_id == node))
    }

    pub fn peer_url(&self, peer: &PeerConfig) -> Option<String> {
        self.destination_lease(peer).ok()?;
        peer.url.clone()
    }

    /// resolve_peer replaces the route id with a machine id. Recover the exact
    /// route, rejecting a snapshot taken before revocation or replacement.
    /// A blocked LAN pairing can still have a saved URL if cleanup failed.
    pub(crate) fn destination_lease(&self, peer: &PeerConfig) -> Result<Option<PairLease>> {
        if peer.transport == PeerTransport::Tailnet {
            let url = peer
                .url
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Tailnet route is paused"))?;
            if !self.tailnet_verified(&peer.tailnet_node_id, url)
                || !self.binding_allows(peer.effective_machine_id(), &peer.tailnet_node_id)
            {
                anyhow::bail!("Tailnet route is paused");
            }
            if peer.token.is_empty()
                && (!self.config().tailnet.fleet
                    || !self.fleet_peers().iter().any(|current| {
                        current.id() == peer.effective_machine_id()
                            && current.node_id == peer.tailnet_node_id
                            && &current.url == url
                            && current.error.as_deref() != Some(crate::peers::DENIED)
                    }))
            {
                anyhow::bail!("Tailnet route is paused");
            }
        }
        if peer.token.is_empty() {
            return Ok(None);
        }
        let config = self.config();
        let route = config
            .peers
            .iter()
            .find(|route| {
                route.effective_machine_id() == peer.effective_machine_id()
                    && route.url == peer.url
                    && route.token == peer.token
                    && route.transport == peer.transport
                    && route.tailnet_node_id == peer.tailnet_node_id
            })
            .ok_or_else(|| anyhow::anyhow!("route changed"))?;
        let lease = self.pairing.route_lease(route)?;
        if let Some(pair) = &lease
            && pair.tailnet_node_id.as_deref()
                != (peer.transport == PeerTransport::Tailnet)
                    .then_some(peer.tailnet_node_id.as_str())
        {
            anyhow::bail!("pairing transport changed");
        }
        Ok(lease)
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
            && config.tailnet.fleet
            && let Some(fleet) = self.fleet_peers().into_iter().find(|peer| peer.id() == id)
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
        for route in &mut routes {
            route.url = self.peer_url(route);
        }
        routes.sort_by_key(|peer| (peer.url.is_none(), peer.priority, peer.name.clone()));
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
            .filter(|peer| {
                peer.url.is_some()
                    && health
                        .get(&peer.id)
                        .is_some_and(|health| health.online && health.url == peer.url)
            })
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
        let fleet = if config.tailnet.fleet {
            self.fleet_peers()
        } else {
            Vec::new()
        };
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
                let available = routes
                    .iter()
                    .copied()
                    .filter(|peer| self.peer_url(peer).is_some())
                    .collect::<Vec<_>>();
                let online_routes = available
                    .iter()
                    .copied()
                    .filter(|peer| {
                        health
                            .get(&peer.id)
                            .is_some_and(|health| health.online && health.url == peer.url)
                    })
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
                    .or_else(|| available.first().copied());
                let active_health =
                    active.and_then(|peer| health.get(&peer.id).filter(|h| h.url == peer.url));
                let mut transports = Vec::new();
                for route in &routes {
                    let transport = route.transport.as_str().to_string();
                    if !transports.contains(&transport) {
                        transports.push(transport);
                    }
                }
                let error = if available.is_empty()
                    && routes.iter().any(|p| self.pairing.route_lease(p).is_err())
                {
                    Some("Paired access blocked. Review paired devices on this hub.".into())
                } else if available.is_empty()
                    && routes.iter().any(|p| p.transport == PeerTransport::Tailnet)
                {
                    Some(
                        if fleet
                            .iter()
                            .any(|p| p.id() == id && (p.reserved || p.changed))
                        {
                            crate::fleet::CHANGED
                        } else if routes.iter().any(|p| {
                            p.transport == PeerTransport::Tailnet && p.tailnet_node_id.is_empty()
                        }) {
                            "Tailnet pairing has no verified node ID. Enable Direct and pair again."
                        } else {
                            crate::peers::PAUSED
                        }
                        .into(),
                    )
                } else if online_routes.is_empty() {
                    available
                        .iter()
                        .filter_map(|route| health.get(&route.id).filter(|h| h.url == route.url))
                        .filter_map(|health| health.error.clone())
                        .min_by_key(|error| error != crate::peers::DENIED)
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
                    .or_else(|| routes.first().copied())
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
            let verified = self.tailnet_verified(&peer.node_id, &peer.url);
            let probe = health
                .get(&id)
                .filter(|h| h.url.as_deref() == Some(&peer.url));
            let denied = peer.error.as_deref() == Some(crate::peers::DENIED);
            let online =
                verified && !denied && probe.map(|health| health.online).unwrap_or(peer.online);
            views.push(MachineView {
                id,
                name: peer.name,
                online,
                local: false,
                transports: vec!["tailnet".into()],
                active_transport: verified.then(|| "tailnet".into()),
                latency_ms: probe
                    .map(|health| health.latency_ms)
                    .unwrap_or(peer.latency_ms as u128),
                error: if peer.reserved || peer.changed {
                    Some(crate::fleet::CHANGED.into())
                } else if denied {
                    Some(crate::peers::DENIED.into())
                } else if !verified {
                    Some(crate::peers::PAUSED.into())
                } else if online {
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

    fn wake_binding(&self, peer: &PeerConfig) -> String {
        use hmac::{Hmac, Mac};
        let mut mac =
            Hmac::<sha2::Sha256>::new_from_slice(self.admin_token.as_bytes()).expect("HMAC key");
        mac.update(
            &serde_json::to_vec(&(
                "wake-v1",
                &self.config().machine_id,
                peer.effective_machine_id(),
                peer.transport.as_str(),
                &peer.url,
                &peer.tailnet_node_id,
                &peer.token,
            ))
            .expect("wake binding"),
        );
        hex::encode(mac.finalize().into_bytes())
    }

    pub fn wake_cache_fresh(&self, peer: &PeerConfig) -> bool {
        self.wake_cache
            .read()
            .expect("wake cache lock")
            .is_fresh(peer.effective_machine_id(), &self.wake_binding(peer))
    }

    pub(crate) fn verified_interfaces(
        &self,
        peer: &PeerConfig,
    ) -> Option<Vec<crate::wake::WakeInterface>> {
        let node = peer.effective_machine_id();
        if self.destination_lease(peer).is_err()
            || self
                .routes_for_machine(node)
                .iter()
                .any(|route| route.effective_machine_id() != node)
            || self
                .machine_views()
                .iter()
                .find(|machine| machine.id == node)
                .is_none_or(|machine| machine.error.as_deref() == Some(crate::peers::DENIED))
        {
            return None;
        }
        self.wake_cache
            .read()
            .expect("wake cache lock")
            .entry(node, &self.wake_binding(peer))
            .map(|entry| entry.interfaces.clone())
    }

    pub fn wake_targets(&self, peer: &PeerConfig) -> Vec<crate::wake::WakeTarget> {
        let interfaces = self.verified_interfaces(peer).unwrap_or_default();
        crate::wake::matching_targets(&interfaces, &crate::wake::local_interfaces())
    }

    pub fn record_wake_interfaces(
        &self,
        peer: &PeerConfig,
        interfaces: Vec<crate::wake::WakeInterface>,
    ) -> Result<()> {
        let mut cache = self.wake_cache.write().expect("wake cache lock");
        cache.record(
            peer.effective_machine_id(),
            &self.wake_binding(peer),
            interfaces,
        );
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
            "initiator": AUDIT_INITIATOR.try_with(|actor| *actor).ok().flatten(),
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
    /// Called only after local bootstrap, paired native or Serve verification.
    pub(crate) fn issue_session(&self, pair: Option<PairLease>) -> String {
        let principal = pair
            .as_ref()
            .map_or_else(|| Sha256::digest(b"local-owner-v1").into(), |p| p.principal);
        self.new_session(pair, principal)
    }

    // Bind durable reviews to the verified login, not a forwarded header,
    // transient browser node ID, cookie or route.
    pub(crate) fn issue_serve_session(&self, login: &str) -> String {
        self.new_session(None, Self::serve_principal(login))
    }

    pub(crate) fn serve_principal(login: &str) -> [u8; 32] {
        let login = login.trim().to_ascii_lowercase();
        Sha256::digest(format!("serve-owner-v1\0{login}")).into()
    }

    pub(crate) fn session_principal(&self, id: uuid::Uuid) -> Option<[u8; 32]> {
        self.sessions
            .read()
            .expect("session lock")
            .values()
            .find(|s| s.id == id && s.valid(Instant::now()))
            .map(|s| s.principal)
    }

    fn new_session(&self, pair: Option<PairLease>, principal: [u8; 32]) -> String {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let now = Instant::now();
        let mut sessions = self.sessions.write().expect("session lock");
        sessions.retain(|_, session| session.valid(now));
        while sessions.len() >= 1024 {
            if let Some(key) = sessions.keys().next().cloned() {
                sessions.remove(&key);
            } else {
                break;
            }
        }
        sessions.insert(
            token.clone(),
            Session {
                id: uuid::Uuid::new_v4(),
                principal,
                live: tokio::sync::watch::channel(()).0,
                shells: HashMap::new(),
                expires: now + Duration::from_secs(24 * 60 * 60),
                pair,
            },
        );
        token
    }

    /// Bind before returning the document, using the actual installation key
    /// (the signed and compiled official UI share a display/storage identity).
    pub(crate) fn bind_shell(&self, token: &str, key: &str, revision: uuid::Uuid) -> bool {
        let mut watched = self
            .shell_session_revision
            .lock()
            .expect("shell session lock");
        let Ok(registry) = Registry::read(&self.paths) else {
            return false;
        };
        if registry.revision != revision || registry.active(key).is_err() {
            return false;
        }
        let mut sessions = self.sessions.write().expect("session lock");
        let Some(session) = sessions.get_mut(token).filter(|s| s.valid(Instant::now())) else {
            return false;
        };
        let approval = registry.products[key].approval;
        if session
            .shells
            .get(key)
            .is_some_and(|prior| *prior != approval)
        {
            return false;
        }
        session.shells.insert(key.to_owned(), approval);
        watched.get_or_insert(revision);
        true
    }

    /// Reconcile all approvals together. Rapid revoke/reapprove and remove/
    /// reinstall never restore an old cookie, even between two observations.
    pub(crate) fn refresh_shell_sessions(&self) {
        let mut watched = self
            .shell_session_revision
            .lock()
            .expect("shell session lock");
        let Some(revision) = *watched else { return };
        if Registry::still_current(&self.paths, revision) {
            return;
        }
        let registry = Registry::read(&self.paths).ok();
        let mut sessions = self.sessions.write().expect("session lock");
        let now = Instant::now();
        let mut reconnects = self.reconnects.lock().expect("reconnect lock");
        reconnects.retain(|_, marker| marker.expires > now);
        sessions.retain(|token, session| {
            if !session.valid(now) {
                return false;
            }
            let approved = session.shells.iter().all(|(key, approval)| {
                registry
                    .as_ref()
                    .and_then(|r| r.products.get(key))
                    .is_some_and(|item| !item.revoked && item.approval == *approval)
            });
            if !approved {
                reconnects.insert(
                    Sha256::digest(token.as_bytes()).into(),
                    Reconnect {
                        expires: session.expires,
                        challenge: uuid::Uuid::new_v4(),
                        pairing: session.pair.as_ref().map(|pair| pair.id),
                    },
                );
            }
            approved
        });
        if reconnects.len() > 4096 {
            let mut oldest: Vec<_> = reconnects
                .iter()
                .map(|(key, item)| (item.expires, *key))
                .collect();
            oldest.sort_unstable();
            for (_, key) in oldest.into_iter().take(reconnects.len() - 4096) {
                reconnects.remove(&key);
            }
        }
        *watched = registry
            .filter(|_| sessions.values().any(|s| !s.shells.is_empty()))
            .map(|r| r.revision);
    }

    pub(crate) fn reconnect_challenge(&self, token: &str) -> Option<uuid::Uuid> {
        let key: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        self.reconnects
            .lock()
            .expect("reconnect lock")
            .get(&key)
            .filter(|marker| marker.expires > Instant::now())
            .map(|marker| marker.challenge)
    }

    /// Recheck after the potentially slow Serve identity lookup, including
    /// when the original request started before a concurrent revocation.
    pub(crate) fn confirm_serve(&self, token: Option<&str>, challenge: Option<&str>) -> bool {
        self.confirm_reconnect(token, challenge, None)
    }

    pub(crate) fn confirm_reconnect(
        &self,
        token: Option<&str>,
        challenge: Option<&str>,
        pairing: Option<uuid::Uuid>,
    ) -> bool {
        let mut reconnects = self.reconnects.lock().expect("reconnect lock");
        let marker = token
            .and_then(|token| {
                let key: [u8; 32] = Sha256::digest(token.as_bytes()).into();
                reconnects.get_mut(&key)
            })
            .filter(|marker| marker.expires > Instant::now());
        let Some(marker) = marker else {
            return challenge.is_none();
        };
        if marker.pairing != pairing || challenge != Some(marker.challenge.to_string().as_str()) {
            return false;
        }
        marker.challenge = uuid::Uuid::new_v4();
        true
    }

    /// Stable per-scope token for the module WebSocket bridge. Scopes are
    /// `module-id` for local modules and `node:module-id` for remote frames.
    pub fn ws_token(&self, scope: &str) -> String {
        self.ws_token_for(
            scope,
            self.modules.get(scope).and_then(|m| m.grant_id("backend")),
        )
    }

    pub(crate) fn ws_token_for(&self, scope: &str, backend: Option<uuid::Uuid>) -> String {
        let mut tokens = self.ws_tokens.write().expect("ws token lock");
        let grants = tokens.entry(scope.to_string()).or_default();
        grants.retain(|grant| {
            grant.backend == backend && grant.owner.as_ref().is_none_or(AccessLease::valid)
        });
        let owner = crate::pairing::current_access();
        if let Some(grant) = grants.iter().find(|grant| {
            grant.owner.as_ref().map(AccessLease::id) == owner.as_ref().map(AccessLease::id)
        }) {
            return grant.token.clone();
        }
        let token = uuid::Uuid::new_v4().simple().to_string();
        grants.push(SocketGrant {
            token: token.clone(),
            owner,
            backend,
        });
        token
    }

    /// Only grants issued outside a dashboard session or pair lack a lease.
    pub(crate) fn socket_grant(
        &self,
        scope: &str,
        supplied: &str,
    ) -> Option<(Option<AccessLease>, Option<uuid::Uuid>)> {
        let delegated = |lease: &Option<AccessLease>| match lease {
            Some(
                AccessLease::Session {
                    id, home: Some(_), ..
                }
                | AccessLease::Scoped {
                    id, home: Some(_), ..
                },
            ) => Some(*id),
            _ => None,
        };
        let current = crate::pairing::current_access();
        let page = delegated(&current);
        self.ws_tokens
            .read()
            .expect("ws token lock")
            .get(scope)?
            .iter()
            .find(|grant| {
                crate::pairing::constant_time_eq(grant.token.as_bytes(), supplied.as_bytes())
                    && grant.owner.as_ref().is_none_or(AccessLease::valid)
                    && delegated(&grant.owner) == page
            })
            // Inventory is read per node, but the authenticated socket route
            // also carries the individual dashboard card's revocation watch.
            .map(|grant| {
                (
                    if page.is_some() {
                        current
                    } else {
                        grant.owner.clone()
                    },
                    grant.backend,
                )
            })
    }

    /// Rotate a module's WebSocket token when its identity/code changes.
    pub fn invalidate_ws_token(&self, scope: &str) {
        self.ws_tokens.write().expect("ws token lock").remove(scope);
    }

    pub fn session_valid(&self, token: &str) -> bool {
        self.session_grant(token).is_some()
    }

    pub(crate) fn session_grant(&self, token: &str) -> Option<AccessLease> {
        self.sessions
            .read()
            .expect("session lock")
            .get(token)
            .filter(|session| session.valid(Instant::now()))
            .map(Session::lease)
    }

    pub(crate) fn access_generation(&self, id: uuid::Uuid) -> Option<AccessLease> {
        // A delegated page generation is only addressable through its
        // authenticated route, never by presenting its media token alone.
        if let Some(
            lease @ (AccessLease::Session { home: Some(_), .. }
            | AccessLease::Scoped { home: Some(_), .. }),
        ) = crate::pairing::current_access()
        {
            return (lease.id() == id && lease.valid()).then_some(lease);
        }
        self.sessions
            .read()
            .expect("session lock")
            .values()
            .find(|s| s.id == id && s.valid(Instant::now()))
            .map(Session::lease)
            .or_else(|| self.pairing.generation(id).map(AccessLease::Peer))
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
        signing::key_path(paths),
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
    async fn page_capabilities_require_their_own_live_route_and_parent() {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::new(paths(root.path()), Config::default())
            .await
            .unwrap();
        let parent = state.session_grant(&state.issue_session(None)).unwrap();
        let dashboard = crate::pairing::REQUEST_ACCESS
            .scope(Some(parent.clone()), async { state.ws_token("probe") })
            .await;
        let make_page = || {
            let mut lease = parent.clone();
            let AccessLease::Session { id, home, .. } = &mut lease else {
                unreachable!()
            };
            *id = uuid::Uuid::new_v4();
            let (live, watch) = tokio::sync::watch::channel(());
            *home = Some(watch);
            (live, lease)
        };
        let (live, native) = make_page();
        let (_connection, browser) = make_page();
        let token = crate::pairing::REQUEST_ACCESS
            .scope(Some(native.clone()), async {
                let token = state.ws_token("probe");
                assert!(state.socket_grant("probe", &token).is_some());
                assert!(state.socket_grant("probe", &dashboard).is_none());
                assert!(state.access_generation(native.id()).is_some());
                assert!(state.access_generation(parent.id()).is_none());
                token
            })
            .await;
        assert!(state.socket_grant("probe", &token).is_none());
        assert!(state.access_generation(native.id()).is_none());
        crate::pairing::REQUEST_ACCESS
            .scope(Some(browser.clone()), async {
                assert!(state.socket_grant("probe", &token).is_none());
                assert!(state.access_generation(native.id()).is_none());
            })
            .await;
        drop(live);
        assert!(!native.valid());
        assert!(browser.valid());
        state.end_session(parent.id());
        assert!(!browser.valid());
    }

    #[tokio::test]
    async fn scoped_socket_grants_and_resolved_routes_cannot_outlive_a_pairing() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let state = AppState::new(paths.clone(), Config::default())
            .await
            .unwrap();
        state
            .pairing
            .register_peer("device", "Desk", "hub", "direct", "shared", None)
            .unwrap();
        state
            .update_config(|config| {
                config.peers.push(PeerConfig {
                    id: "pair-device".into(),
                    machine_id: "device".into(),
                    name: "Desk".into(),
                    url: Some("http://127.0.0.1:9477".into()),
                    transport: crate::config::PeerTransport::Direct,
                    token: "shared".into(),
                    priority: 100,
                    tailnet_node_id: String::new(),
                })
            })
            .unwrap();
        let peer = state.resolve_peer("device").unwrap();
        let destination = state.destination_lease(&peer).unwrap().unwrap();
        let local = state.ws_token("sample");
        let paired = crate::pairing::REQUEST_ACCESS
            .scope(
                state.pairing.peer_lease("shared").map(AccessLease::Peer),
                async { state.ws_token("sample") },
            )
            .await;
        assert_ne!(local, paired);
        let socket = state.socket_grant("sample", &paired).unwrap().0.unwrap();
        assert!(state.socket_grant("other", &paired).is_none());
        state.pairing.revoke("device").unwrap();
        assert!(!destination.valid());
        assert!(!socket.valid());
        assert!(state.destination_lease(&peer).is_err());
        assert!(state.peer_url(&peer).is_none());
        assert!(state.resolve_peer("device").unwrap().url.is_none());
        assert!(state.socket_grant("sample", &paired).is_none());
        assert!(state.socket_grant("sample", &local).is_some());
        // Simulate a crash before the config route was removed.
        let restarted = AppState::new(paths, (*state.config()).clone())
            .await
            .unwrap();
        assert!(restarted.resolve_peer("device").is_none());
    }

    #[tokio::test]
    async fn unbound_pair_is_retired_before_discovery_and_on_fresh_restore() {
        let root = tempfile::tempdir().unwrap();
        let local = paths(root.path());
        let mut config = Config::load_or_create(&local).unwrap();
        config.tailnet.enabled = false;
        let file = local.data_dir.join("paired-devices.json");
        let store = PairingStore::load(file.clone());
        let mut peer = route(
            "pair-studio",
            "studio",
            "Studio",
            PeerTransport::Tailnet,
            10,
            "https://studio.example.ts.net:9443",
        );
        peer.tailnet_node_id = "original".into();
        store
            .register_peer("studio", "Studio", "hub", "direct", &peer.token, None)
            .unwrap();
        store
            .register_peer("lan", "LAN", "hub", "direct", "independent", None)
            .unwrap();
        store
            .register_bound(
                &crate::pairing::PairingSource {
                    machine_id: "desktop".into(),
                    name: "Desktop".into(),
                    kind: "desktop".into(),
                    url: None,
                    transport: "tailnet".into(),
                },
                "bound",
                "desktop-node",
                |_| Ok(()),
            )
            .unwrap();
        drop(store);
        // Old installs had a node ID on the route only, not the credential.
        let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let old = &mut saved["devices"][0];
        old["transport"] = json!("tailnet");
        old.as_object_mut().unwrap().remove("tailnet_node_id");
        std::fs::write(&file, saved.to_string()).unwrap();
        config.peers.push(peer.clone());
        config.save(&local).unwrap();
        let archive = root.path().join("before.zip");
        crate::backup::create_backup(&local, &archive).unwrap();

        let state = AppState::new(local.clone(), config).await.unwrap();
        assert!(state.resolve_peer("studio").is_none());
        assert!(Config::load_or_create(&local).unwrap().peers.is_empty());
        let restarted = PairingStore::load(file);
        assert!(restarted.verify_peer_token(&peer.token).is_none());
        assert!(restarted.start_native(&peer.token).is_none());
        assert!(restarted.start_native("independent").is_some());
        assert!(restarted.start_native("bound").is_some());
        assert!(restarted.list()[0].revoked);
        assert!(
            restarted
                .register_peer("other", "Other", "hub", "direct", &peer.token, None)
                .is_err()
        );

        state
            .update_config(|cfg| cfg.tailnet.enabled = true)
            .unwrap();
        *state.tailnet.write().unwrap() = Some(TailnetManager::fixture(
            state.config().tailnet.clone(),
            json!({
                "BackendState":"Running",
                "Peer":{"peer":{"ID":"original","DNSName":"studio.example.ts.net.","Online":true}}
            }),
        ));
        crate::fleet::publish(
            &state,
            vec![
                serde_json::from_value(json!({
                    "machine_id":"studio","node_id":"original","name":"Studio",
                    "dns_name":"studio.example.ts.net","url":peer.url,"online":true,
                    "version":"1.0.0","latency_ms":1,"checked_at":"now"
                }))
                .unwrap(),
            ],
        )
        .unwrap();
        let discovered = state.resolve_peer("studio").unwrap();
        assert_eq!(discovered.url, peer.url);
        assert!(discovered.token.is_empty());
        assert!(state.machine_views()[0].online);

        let fresh = paths(&root.path().join("fresh"));
        fresh.ensure().unwrap();
        Config::load_or_create(&fresh).unwrap();
        let report = crate::backup::restore_backup(&fresh, &archive).unwrap();
        assert_eq!(report.blocked_pairings, 1);
        assert!(Config::load_or_create(&fresh).unwrap().peers.is_empty());
        let restored = PairingStore::load(fresh.data_dir.join("paired-devices.json"));
        assert!(restored.verify_peer_token(&peer.token).is_none());
        assert!(restored.start_native("independent").is_some());
        assert!(restored.start_native("bound").is_some());
    }

    #[tokio::test]
    async fn withdrawing_direct_ends_native_streams_without_revoking_pairings_or_lan() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let state = AppState::new(paths, Config::default()).await.unwrap();
        state
            .pairing
            .register_bound(
                &crate::pairing::PairingSource {
                    machine_id: "desktop".into(),
                    name: "Desktop".into(),
                    kind: "desktop".into(),
                    transport: "tailnet".into(),
                    url: None,
                },
                "paired",
                "original",
                |_| Ok(()),
            )
            .unwrap();
        state
            .pairing
            .register_peer("direct", "Desk", "desktop", "direct", "lan", None)
            .unwrap();
        let paired = state.issue_session(state.pairing.peer_lease("paired"));
        let lan = state.issue_session(state.pairing.peer_lease("lan"));
        let local = state.issue_session(None);
        let lease = state.session_grant(&paired).unwrap();
        let socket = crate::pairing::REQUEST_ACCESS
            .scope(Some(lease.clone()), async { state.ws_token("sample") })
            .await;
        assert!(state.socket_grant("sample", &socket).is_some());
        state.stop_tailnet();
        tokio::time::timeout(Duration::from_secs(1), lease.revoked())
            .await
            .unwrap();
        assert!(state.socket_grant("sample", &socket).is_none());
        assert!(!state.session_valid(&paired));
        assert!(state.session_valid(&lan));
        assert!(state.session_valid(&local));
        assert!(state.pairing.peer_lease("paired").unwrap().valid());
    }

    #[tokio::test]
    async fn app_state_starts_private_and_records_sessions_and_wake_data() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let mut config = Config::default();
        config.audit.enabled = true;
        let state = AppState::new(paths.clone(), config).await.unwrap();

        let session = state.issue_session(None);
        assert!(state.session_valid(&session));
        state
            .sessions
            .write()
            .unwrap()
            .get_mut(&session)
            .unwrap()
            .expires = Instant::now();
        assert!(!state.session_valid(&session));
        let next = state.issue_session(None);
        assert!(state.session_valid(&next));
        assert!(!state.sessions.read().unwrap().contains_key(&session));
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
        let mut peer = route(
            "alias",
            "peer-1",
            "Peer",
            PeerTransport::Direct,
            1,
            "http://localhost:9477",
        );
        state
            .record_wake_interfaces(&peer, vec![interface])
            .unwrap();
        assert!(paths.data_dir.join("wake.json").is_file());
        assert!(state.wake_cache_fresh(&peer));
        peer.name = "Renamed".into();
        assert!(state.wake_cache_fresh(&peer));
        peer.token = "replacement".into();
        assert!(!state.wake_cache_fresh(&peer));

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
        let mut tailnet = route(
            "tailnet-peer",
            "machine-1",
            "Peer",
            PeerTransport::Tailnet,
            10,
            "https://peer.example.ts.net:9443",
        );
        tailnet.tailnet_node_id = "original".into();
        let config = Config {
            machine_id: "local-machine".into(),
            peers: vec![direct.clone(), tailnet.clone()],
            ..Config::default()
        };
        let state = AppState::new(paths, config).await.unwrap();
        state
            .update_config(|config| config.tailnet.enabled = true)
            .unwrap();
        *state.tailnet.write().unwrap() = Some(TailnetManager::fixture(
            state.config().tailnet.clone(),
            json!({
                "BackendState":"Running",
                "Peer":{"peer":{"ID":"original","DNSName":"peer.example.ts.net.","Online":true}}
            }),
        ));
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

        // A successful ping from before the identity change is not a lease.
        {
            let mut health = state.peer_health.write().unwrap();
            health.insert(direct.id.clone(), route_health(&direct, true, 40));
            health.insert(tailnet.id.clone(), route_health(&tailnet, true, 5));
        }
        *state.tailnet.write().unwrap() = Some(TailnetManager::fixture(
            state.config().tailnet.clone(),
            json!({
                "BackendState":"Running",
                "Peer":{"peer":{"ID":"other","DNSName":"peer.example.ts.net.","Online":true}}
            }),
        ));
        assert!(state.peer_url(&resolved).is_none());
        assert_eq!(
            state.resolve_peer("machine-1").unwrap().transport,
            PeerTransport::Direct
        );
        assert_eq!(
            state.machine_views()[0].active_transport.as_deref(),
            Some("direct")
        );
    }

    #[tokio::test]
    async fn tailnet_endpoints_allow_the_active_dns_name_and_origin() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let state = AppState::new(paths, Config::default()).await.unwrap();
        state.set_tailnet_endpoints(
            Some("desk.tailnet-name.ts.net."),
            Some("https://desk.tailnet-name.ts.net:9443/"),
        );
        assert!(state.tailnet_host_allowed("desk.tailnet-name.ts.net"));
        assert!(state.tailnet_host_allowed("DESK.tailnet-name.ts.net."));
        assert!(state.tailnet_origin_allowed("https://desk.tailnet-name.ts.net:9443"));
        assert!(!state.tailnet_origin_allowed("https://evil.tailnet-name.ts.net:9443"));
        assert!(!state.tailnet_host_allowed("server.tailnet-name.ts.net"));
        state.stop_tailnet();
        assert!(!state.tailnet_host_allowed("desk.tailnet-name.ts.net"));
        assert!(!state.tailnet_origin_allowed("https://desk.tailnet-name.ts.net:9443"));
    }
}
