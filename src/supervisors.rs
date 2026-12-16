use crate::modules::manifest::BackendKind;
use crate::peers;
use crate::state::AppState;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Peer health is cheap to read but expensive to probe: each probe reaches a
/// peer over Tailscale. Online peers are refreshed once a minute; offline peers
/// back off to once every five minutes.
const PEER_LOOP_TICK: Duration = Duration::from_secs(20);
const PEER_ONLINE_INTERVAL: Duration = Duration::from_secs(60);
const PEER_OFFLINE_BACKOFF: Duration = Duration::from_secs(300);

const RESUME_POLL: Duration = Duration::from_secs(5);
/// `Instant` stops while the machine is suspended; `SystemTime` does not. A
/// gap this large between the two clocks means the process just resumed.
const RESUME_GAP: Duration = Duration::from_secs(20);

pub async fn sidecar_supervisor(state: Arc<AppState>) {
    loop {
        state.sidecars.trim_logs(4 * 1024 * 1024);
        let dead = state.sidecars.reap();
        for id in dead {
            let status = state.sidecars.record_failure(&id, "sidecar exited");
            tracing::warn!(
                module = %id,
                attempts = status.attempts,
                retry_in_secs = status.next_retry_in_secs,
                "sidecar exited; restart scheduled"
            );
        }
        for module in state.modules.installed() {
            if module.manifest.backend.kind != BackendKind::Sidecar
                || !module.state.enabled
                || !module.grants("backend")
            {
                continue;
            }
            if state.sidecars.is_running(&module.manifest.id)
                || !state.sidecars.should_attempt(&module.manifest.id)
            {
                continue;
            }
            if !module.manifest.backend.supported_here() {
                continue;
            }
            if let Err(error) = state.sidecars.start(&module).await {
                let status = state
                    .sidecars
                    .record_failure(&module.manifest.id, error.to_string());
                tracing::warn!(
                    module = %module.manifest.id,
                    attempts = status.attempts,
                    retry_in_secs = status.next_retry_in_secs,
                    %error,
                    "sidecar restart failed"
                );
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(8)).await;
    }
}

fn annotate_probe_error(_health: &mut peers::PeerHealth) {}

/// Probe every configured peer immediately, ignoring the background schedule.
pub async fn refresh_all_peers(state: Arc<AppState>) {
    let peers = state.config().peers.clone();
    let checks = peers.into_iter().map(|peer| {
        let state = Arc::clone(&state);
        async move { peers::probe(&state.client, &peer, peer.url.as_deref()).await }
    });
    let health = futures_util::future::join_all(checks)
        .await
        .into_iter()
        .map(|mut health| {
            annotate_probe_error(&mut health);
            (health.id.clone(), health)
        })
        .collect();
    *state.peer_health.write().expect("peer health lock") = health;
}

/// Probe every route for one machine immediately and publish the results.
/// Returns `None` when the machine is not configured.
pub async fn probe_peer(state: Arc<AppState>, id: &str) -> Option<peers::PeerHealth> {
    let routes = state.routes_for_machine(id);
    if routes.is_empty() {
        return None;
    }
    let mut fallback = None;
    let mut online = None;
    for peer in routes {
        let mut health = peers::probe(&state.client, &peer, peer.url.as_deref()).await;
        annotate_probe_error(&mut health);
        state
            .peer_health
            .write()
            .expect("peer health lock")
            .insert(health.id.clone(), health.clone());
        if fallback.is_none() {
            fallback = Some(health.clone());
        }
        if health.online && online.is_none() {
            online = Some(health);
        }
    }
    let mut result = online.or(fallback)?;
    result.id = id.to_string();
    result.machine_id = id.to_string();
    Some(result)
}

/// Cache the LAN interfaces reported by online peers. The cache lets the hub
/// send a wake-on-LAN packet after the peer has gone to sleep.
pub async fn refresh_wake_cache(state: Arc<AppState>) {
    for machine in state.machine_views() {
        if !machine.online {
            continue;
        }
        let Some(peer) = state.resolve_peer(&machine.id) else {
            continue;
        };
        if state.wake_cache_fresh(&peer) {
            continue;
        }
        let Some(url) = state.peer_url(&peer) else {
            continue;
        };
        let Ok(value) =
            peers::fetch_json(&state.client, &peer, Some(&url), "/api/v1/peer/wake").await
        else {
            continue;
        };
        if value["machine_id"].as_str() != Some(peer.effective_machine_id()) {
            continue;
        }
        let Some(interfaces) = value.get("interfaces").cloned() else {
            continue;
        };
        let Ok(interfaces) = serde_json::from_value::<Vec<crate::wake::WakeInterface>>(interfaces)
        else {
            continue;
        };
        if let Err(error) = state.record_wake_interfaces(&peer, interfaces) {
            tracing::warn!(%error, peer = %peer.name, "could not cache wake-on-LAN interfaces");
        }
    }
}

#[derive(Clone, Copy)]
struct ClockSample {
    wall: SystemTime,
    mono: Instant,
}

impl ClockSample {
    fn now() -> Self {
        Self {
            wall: SystemTime::now(),
            mono: Instant::now(),
        }
    }
}

struct ResumeClock {
    last: ClockSample,
}

impl ResumeClock {
    fn new() -> Self {
        Self {
            last: ClockSample::now(),
        }
    }

    /// Return the wall-clock time that elapsed while the monotonic clock was
    /// not running. Normal ticks are a few milliseconds apart; a suspended
    /// machine produces a gap roughly equal to the sleep duration.
    fn observe(&mut self, now: ClockSample) -> Option<Duration> {
        let wall = now.wall.duration_since(self.last.wall).unwrap_or_default();
        let mono = now.mono.saturating_duration_since(self.last.mono);
        self.last = now;
        let gap = wall.saturating_sub(mono);
        (gap >= RESUME_GAP).then_some(gap)
    }
}

/// Refresh Tailscale after a system resume. The daemon's periodic tailnet
/// refresh covers normal operation; a resume can leave a stale path until the
/// next interval, so probe the manager immediately.
pub async fn tailnet_resume_watchdog(state: Arc<AppState>) {
    let mut clock = ResumeClock::new();
    loop {
        tokio::time::sleep(RESUME_POLL).await;
        let Some(paused) = clock.observe(ClockSample::now()) else {
            continue;
        };
        let tailnet = state.tailnet.read().expect("tailnet lock").clone();
        if let Some(tailnet) = tailnet {
            tracing::info!(
                paused_secs = paused.as_secs(),
                "system resume detected; refreshing Tailscale Direct"
            );
            tailnet.refresh_and_ensure_serve(&state).await;
        }
    }
}

/// Probe only the peers whose backoff has elapsed. The existing health entry is
/// kept for every other configured peer, so an offline machine does not cause a
/// new connection attempt every twenty seconds.
async fn refresh_due_peers(
    state: Arc<AppState>,
    next_probe: &mut HashMap<String, Instant>,
) -> Vec<(String, peers::PeerHealth, Instant)> {
    let peers = state.config().peers.clone();
    next_probe.retain(|id, _| peers.iter().any(|peer| &peer.id == id));
    let now = Instant::now();
    let due = peers
        .iter()
        .filter(|peer| next_probe.get(&peer.id).is_none_or(|at| *at <= now))
        .cloned()
        .collect::<Vec<_>>();
    let checks = due.into_iter().map(|peer| {
        let state = Arc::clone(&state);
        async move { peers::probe(&state.client, &peer, peer.url.as_deref()).await }
    });
    let results = futures_util::future::join_all(checks).await;
    let mut updates = Vec::with_capacity(results.len());
    for mut health in results {
        annotate_probe_error(&mut health);
        let next = if health.online {
            Instant::now() + PEER_ONLINE_INTERVAL
        } else {
            Instant::now() + PEER_OFFLINE_BACKOFF
        };
        updates.push((health.id.clone(), health, next));
    }
    let configured = peers
        .iter()
        .map(|peer| peer.id.as_str())
        .collect::<Vec<_>>();
    let mut current = state.peer_health.write().expect("peer health lock");
    current.retain(|id, _| configured.iter().any(|known| *known == id));
    current.extend(
        updates
            .iter()
            .map(|(id, health, _)| (id.clone(), health.clone())),
    );
    drop(current);
    for (id, _, next) in &updates {
        next_probe.insert(id.clone(), *next);
    }
    updates
}

pub async fn peer_refresh_loop(state: Arc<AppState>) {
    tokio::spawn(tailnet_resume_watchdog(Arc::clone(&state)));
    let mut next_probe = HashMap::new();
    loop {
        refresh_due_peers(Arc::clone(&state), &mut next_probe).await;
        refresh_wake_cache(Arc::clone(&state)).await;
        tokio::time::sleep(PEER_LOOP_TICK).await;
    }
}

#[cfg(test)]
mod resume_clock_tests {
    use super::*;

    fn clock_at(wall: SystemTime, mono: Instant) -> ResumeClock {
        ResumeClock {
            last: ClockSample { wall, mono },
        }
    }

    #[test]
    fn ignores_a_normal_tick() {
        let mono = Instant::now();
        let mut clock = clock_at(SystemTime::UNIX_EPOCH, mono);
        assert_eq!(
            clock.observe(ClockSample {
                wall: SystemTime::UNIX_EPOCH + Duration::from_secs(5),
                mono: mono + Duration::from_secs(5),
            }),
            None
        );
    }

    #[test]
    fn detects_a_suspend_gap() {
        let mono = Instant::now();
        let mut clock = clock_at(SystemTime::UNIX_EPOCH, mono);
        let gap = clock
            .observe(ClockSample {
                wall: SystemTime::UNIX_EPOCH + Duration::from_secs(1225),
                mono: mono + Duration::from_secs(5),
            })
            .expect("suspend gap");
        assert_eq!(gap, Duration::from_secs(1220));
    }

    #[test]
    fn ignores_a_short_clock_step() {
        let mono = Instant::now();
        let mut clock = clock_at(SystemTime::UNIX_EPOCH, mono);
        assert_eq!(
            clock.observe(ClockSample {
                wall: SystemTime::UNIX_EPOCH + Duration::from_secs(25),
                mono: mono + Duration::from_secs(10),
            }),
            None
        );
    }

    #[test]
    fn ignores_a_backward_wall_clock_step() {
        let mono = Instant::now();
        let mut clock = clock_at(SystemTime::UNIX_EPOCH + Duration::from_secs(100), mono);
        assert_eq!(
            clock.observe(ClockSample {
                wall: SystemTime::UNIX_EPOCH + Duration::from_secs(50),
                mono: mono + Duration::from_secs(5),
            }),
            None
        );
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use crate::config::{Config, Paths, PeerConfig};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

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

    async fn peer_server() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = vec![0u8; 4096];
                let read = socket.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..read]);
                let body = if request.contains("/api/v1/peer/wake") {
                    r#"{"machine_id":"peer-test","interfaces":[{"name":"enp6s0","mac":"aa:bb:cc:dd:ee:ff","ip":"192.168.68.10","netmask":"255.255.255.0","broadcast":"192.168.68.255"}]}"#
                } else {
                    r#"{"ok":true}"#
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        format!("http://{address}")
    }

    #[tokio::test]
    async fn refreshes_peer_health_and_caches_lan_interfaces() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let url = peer_server().await;
        let config = Config {
            peer_token: Some("local-token".into()),
            peers: vec![PeerConfig {
                id: "peer-test".into(),
                machine_id: "peer-test".into(),
                name: "Test peer".into(),
                transport: crate::config::PeerTransport::Direct,
                url: Some(url),
                token: "peer-token".into(),
                priority: 100,
                tailnet_node_id: String::new(),
            }],
            ..Config::default()
        };
        let state = AppState::new(paths.clone(), config).await.unwrap();

        refresh_all_peers(Arc::clone(&state)).await;
        let health = state
            .peer_health
            .read()
            .expect("peer health lock")
            .get("peer-test")
            .cloned()
            .expect("peer health");
        assert!(health.online, "{health:?}");
        assert_eq!(health.name, "Test peer");
        assert!(
            chrono::DateTime::parse_from_rfc3339(&health.checked_at).is_ok(),
            "{}",
            health.checked_at
        );

        refresh_wake_cache(Arc::clone(&state)).await;
        assert!(state.wake_cache_fresh(&state.resolve_peer("peer-test").unwrap()));
        let cache = std::fs::read_to_string(paths.data_dir.join("wake.json")).unwrap();
        assert!(cache.contains("enp6s0"));
        assert!(cache.contains("aa:bb:cc:dd:ee:ff"));
    }

    #[tokio::test]
    async fn on_demand_probe_updates_one_peer() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        paths.ensure().unwrap();
        let url = peer_server().await;
        let config = Config {
            peers: vec![PeerConfig {
                id: "peer-test".into(),
                machine_id: "peer-test".into(),
                name: "Test peer".into(),
                transport: crate::config::PeerTransport::Direct,
                url: Some(url),
                token: "peer-token".into(),
                priority: 100,
                tailnet_node_id: String::new(),
            }],
            ..Config::default()
        };
        let state = AppState::new(paths, config).await.unwrap();

        let health = probe_peer(Arc::clone(&state), "peer-test")
            .await
            .expect("peer health");
        assert!(health.online, "{health:?}");
        assert!(
            chrono::DateTime::parse_from_rfc3339(&health.checked_at).is_ok(),
            "{}",
            health.checked_at
        );
        let cached = state
            .peer_health
            .read()
            .expect("peer health lock")
            .get("peer-test")
            .cloned()
            .expect("cached peer health");
        assert_eq!(cached.checked_at, health.checked_at);
        assert!(probe_peer(Arc::clone(&state), "missing").await.is_none());
    }
}
