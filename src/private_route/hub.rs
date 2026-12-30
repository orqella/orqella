use super::*;
use crate::{
    http::{self, AppState},
    pairing::PairingSource,
};
use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Request as HttpRequest, StatusCode},
    response::{IntoResponse, Response},
};
use hyper_util::rt::TokioIo;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinSet,
};
use tokio_util::compat::FuturesAsyncReadCompatExt;
use tower::ServiceExt;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Enrollment {
    request: Request,
    name: String,
    #[serde(default)]
    fingerprint: String,
    #[serde(default)]
    kind: Option<String>,
    hub_origin: Option<String>,
    pair_relay: Option<PairRelay>,
}

// Only `orqella open` sessions have this principal. In particular a Serve
// login exchanged on localhost is still a Serve login.
fn owner(state: &AppState) -> bool {
    owner_session(state).is_some()
}

pub(super) fn administrator(state: &AppState, headers: &HeaderMap) -> bool {
    let mut values = headers.get_all("x-orqella-admin-token").iter();
    values.next().is_some_and(|h| {
        !h.is_empty() && http::constant_time_eq(h.as_bytes(), state.admin_token.as_bytes())
    }) && values.next().is_none()
        && !headers.contains_key("origin")
        && !headers.contains_key("cookie")
        && AUTHENTICATED.try_with(|_| ()).is_err()
}

pub(super) fn owner_session(state: &AppState) -> Option<Uuid> {
    match crate::pairing::current_access() {
        Some(AccessLease::Session {
            id,
            pair: None,
            home: None,
            card: None,
            ..
        }) if state.session_principal(id) == Some(Sha256::digest(b"local-owner-v1").into()) => {
            Some(id)
        }
        _ => None,
    }
}

pub(super) fn enroll_phone(
    state: &Arc<AppState>,
    name: String,
    request: Request,
    hub_origin: Option<String>,
    pair_relay: Option<PairRelay>,
) -> Result<Approval> {
    enroll(
        state,
        Enrollment {
            request,
            name,
            fingerprint: String::new(),
            kind: Some("mobile".into()),
            hub_origin,
            pair_relay,
        },
    )
}

pub(crate) async fn network(State(state): State<Arc<AppState>>) -> Response {
    if !owner(&state) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(net) = rtc::Network::load(&state.paths) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    let urls: Vec<_> = net.ice_servers.iter().flat_map(|s| &s.urls).collect();
    (
        [("cache-control", "no-store")],
        Json(serde_json::json!({
            "port": net.port, "urls": urls, "relay_only": net.relay_only,
            "helper": signal::helper().is_ok()
        })),
    )
        .into_response()
}

pub(crate) async fn save_network(
    State(state): State<Arc<AppState>>,
    Json(net): Json<rtc::Network>,
) -> Response {
    if !owner(&state) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let _guard = state.pairing_lock.lock().expect("pairing operation");
    let Ok(bytes) = serde_json::to_vec(&net) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if bytes.len() > 32768 || net.validate().is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if util::write_atomic(&state.paths.config_dir.join("private-network.json"), &bytes).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    state.audit(
        "private.network",
        serde_json::json!({"relay_only": net.relay_only}),
    );
    Json(serde_json::json!({"saved": true})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairing::REQUEST_ACCESS;

    #[tokio::test]
    async fn binding_requires_fresh_serve_identity_and_active_matching_pair() -> Result<()> {
        let home = tempfile::tempdir()?;
        let mut config = crate::config::Config::default();
        config.tailnet.enabled = true;
        config.tailnet.browser_control = true;
        let state = AppState::new(Paths::from_root(home.path())?, config).await?;
        let origin = "https://hub.tail.ts.net:9443";
        state.set_tailnet_endpoints(None, Some(origin));
        let login = "owner@example.invalid";
        let mut headers = HeaderMap::new();
        headers.insert("host", "hub.tail.ts.net:9443".parse()?);
        headers.insert("tailscale-user-login", login.parse()?);
        let client = Link::new([1; 32], public([2; 32])?, [3; 32])?;
        let key = client.key.public_key().as_ref();
        let device = Device {
            seed: [2; 32],
            remote: hex::encode(key),
            secret: [3; 32],
        };
        let source = PairingSource {
            machine_id: format!("rtc-{}", &fingerprint(key)[..32]),
            name: "Desktop".into(),
            kind: "desktop".into(),
            url: None,
            transport: "webrtc".into(),
        };
        create(&root(&state.paths)?.join(&source.machine_id), &device)?;
        state
            .pairing
            .register_bound(&source, &device.token()?, "", |_| Ok(()))?;
        let mut challenge = selection::Challenge {
            device: Sha256::digest(key).into(),
            nonce: [7; 32],
            origin: origin.into(),
        };
        assert!(prove_binding(&state, &headers, "other@example.invalid", &challenge).is_err());
        let session = state.issue_serve_session(login);
        let app = http::router(state.clone());
        let post = |path: &str, body: Vec<u8>| {
            HttpRequest::post(path)
                .header("host", "hub.tail.ts.net:9443")
                .header("tailscale-user-login", login)
                .header("cookie", format!("orqella_session={session}"))
                .header("content-type", "application/json")
                .header("x-orqella", "1")
                .body(Body::from(body))
                .unwrap()
        };
        let response = app
            .clone()
            .oneshot(post(
                "/__orqella/private-binding",
                serde_json::to_vec(&challenge)?,
            ))
            .await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(state.session_grant(&session).is_some());
        let oversized = app
            .clone()
            .oneshot(post("/__orqella/private-binding", vec![0; 1025]))
            .await?;
        assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let revision = state.pairing.list()[0].revision;
        let keys = serde_json::json!({"machine_id":source.machine_id,"revision":revision});
        let discovery = serde_json::json!({"pairing":keys,"destination":"https://mail.example"});
        let response = app
            .clone()
            .oneshot(post(
                "/api/v1/private/discovery",
                serde_json::to_vec(&discovery)?,
            ))
            .await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let (tx, mut rx) = tokio::sync::watch::channel(None);
        state.private_listeners.lock().unwrap().insert(revision, tx);
        let mut admin = HeaderMap::new();
        admin.insert("x-orqella-admin-token", state.admin_token.parse()?);
        for extra in [
            None,
            Some("origin"),
            Some("cookie"),
            Some("x-orqella-admin-token"),
        ] {
            let mut headers = admin.clone();
            if let Some(name) = extra {
                headers.append(name, "unexpected".parse()?);
            }
            let response = mailbox_keys(
                State(state.clone()),
                headers,
                Json(serde_json::from_value(keys.clone())?),
            )
            .await;
            let expected = if extra.is_none() {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            };
            assert_eq!(response.status(), expected);
        }
        let relay = |revision, headers, choice| {
            set_relay(
                State(state.clone()),
                headers,
                Json(RelayRequest {
                    pairing: MailboxRequest {
                        machine_id: source.machine_id.clone(),
                        revision,
                    },
                    choice,
                }),
            )
        };
        let only = || {
            RelayChoice::Only(PairRelay {
                url: "turns:relay.example:5349?transport=tcp".into(),
                password: "b".repeat(64),
            })
        };
        assert_eq!(
            relay(revision, HeaderMap::new(), only()).await.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            relay(Uuid::new_v4(), admin.clone(), only()).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            relay(revision, admin.clone(), only()).await.status(),
            StatusCode::OK
        );
        let path = root(&state.paths)?.join(&source.machine_id);
        assert!(read::<Device>(&path).is_err());
        let default = rtc::Network::load(&state.paths)?;
        let policy = read::<StoredDevice>(&path)?.network(&device.token()?, &default)?;
        assert!(policy.relay_only && !default.relay_only && default.ice_servers.is_empty());
        assert_eq!(policy.ice_servers[0].username, "hub");
        assert!(
            read::<StoredDevice>(&path)?
                .network("different", &default)
                .is_err()
        );
        let change = |revision| {
            set_discovery(
                State(state.clone()),
                admin.clone(),
                Json(DiscoveryRequest {
                    pairing: MailboxRequest {
                        machine_id: source.machine_id.clone(),
                        revision,
                    },
                    destination: "https://mail.example".into(),
                }),
            )
        };
        assert_eq!(change(Uuid::new_v4()).await.status(), StatusCode::CONFLICT);
        assert!(!rx.has_changed()?);
        assert_eq!(change(revision).await.status(), StatusCode::OK);
        assert!(matches!(
            &*rx.borrow_and_update(),
            Some(discovery::Route::Https { .. })
        ));
        assert!(state.session_grant(&session).is_some());
        let response = app
            .oneshot(post(
                "/api/v1/private/mailbox-keys",
                serde_json::to_vec(&keys)?,
            ))
            .await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let mut input = MailboxRequest {
            machine_id: source.machine_id.clone(),
            revision,
        };
        let pins = active_keys(&state, &input)?;
        assert_eq!(pins.client, hex::encode(key));
        assert_eq!(pins.hub, hex::encode(public([2; 32])?));
        input.revision = Uuid::new_v4();
        assert!(active_keys(&state, &input).is_err());
        let signature = prove_binding(&state, &headers, login, &challenge)?;
        client.verify(&challenge.message(), &signature)?;
        assert_eq!(
            relay(revision, admin.clone(), RelayChoice::Default)
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(read::<Device>(&path)?.token()?, device.token()?);
        assert!(state.session_grant(&session).is_some());
        challenge.nonce[0] ^= 1;
        assert!(client.verify(&challenge.message(), &signature).is_err());
        challenge.origin = "https://other.tail.ts.net:9443".into();
        assert!(prove_binding(&state, &headers, login, &challenge).is_err());
        challenge.origin = origin.into();
        state
            .pairing
            .register_bound(&source, "different-token", "", |_| Ok(()))?;
        assert!(prove_binding(&state, &headers, login, &challenge).is_err());
        assert_eq!(change(revision).await.status(), StatusCode::CONFLICT);
        assert_eq!(
            relay(revision, admin.clone(), only()).await.status(),
            StatusCode::CONFLICT
        );
        assert!(!rx.has_changed()?);
        Ok(())
    }

    #[test]
    fn delegated_page_hint_is_a_single_virtual_host() {
        let mut h = HeaderMap::new();
        let host = format!("{}.pages.orqella.invalid", "a".repeat(48));
        for invalid in [
            "localhost",
            "bad.pages.orqella.invalid",
            &format!("{host}:9477"),
        ] {
            h.insert("x-orqella-page-host", invalid.parse().unwrap());
            assert!(!valid_page_host(&h));
        }
        h.insert("x-orqella-page-host", host.parse().unwrap());
        assert!(valid_page_host(&h));
        h.append("x-orqella-page-host", host.parse().unwrap());
        assert!(!valid_page_host(&h));
    }

    #[tokio::test]
    async fn private_settings_limit_wire_bytes_before_json_decoding() -> Result<()> {
        let home = tempfile::tempdir()?;
        let state = AppState::new(Paths::from_root(home.path())?, Default::default()).await?;
        let app = http::router(state.clone());
        for (route, limit) in [
            ("mailbox-keys", 1024),
            ("approve", 8192),
            ("network", 65536),
        ] {
            for size in [limit, limit + 1] {
                let request = HttpRequest::post(format!("/api/v1/private/{route}"))
                    .header("host", "orqella.localhost:9477")
                    .header("x-orqella-admin-token", state.admin_token.as_str())
                    .header("content-type", "application/json")
                    .header("x-orqella", "1")
                    .body(Body::from(vec![b' '; size]))?;
                let expected = if size == limit {
                    StatusCode::BAD_REQUEST
                } else {
                    StatusCode::PAYLOAD_TOO_LARGE
                };
                assert_eq!(
                    app.clone().oneshot(request).await?.status(),
                    expected,
                    "{route}"
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn only_owner_may_manage_network_and_credentials_are_write_only() -> Result<()> {
        let home = tempfile::tempdir()?;
        let state = AppState::new(Paths::from_root(home.path())?, Default::default()).await?;
        let local = state.issue_session(None);
        let remote = state.issue_serve_session("test@example.invalid");
        let config = || {
            serde_json::from_value::<rtc::Network>(serde_json::json!({
                "port":7509,"relay_only":true,
                "ice_servers":[{"urls":["turn:relay.example:3478?transport=udp"],
                "username":"hidden_user","credential":"hidden_credential"}]
            }))
            .unwrap()
        };
        for token in ["", &remote] {
            let access = state.session_grant(token);
            REQUEST_ACCESS
                .scope(access, async {
                    assert_eq!(
                        network(State(state.clone())).await.status(),
                        StatusCode::FORBIDDEN
                    );
                    assert_eq!(
                        save_network(State(state.clone()), Json(config()))
                            .await
                            .status(),
                        StatusCode::FORBIDDEN
                    );
                })
                .await;
        }
        let access = state.session_grant(&local);
        REQUEST_ACCESS
            .scope(access, async {
                assert_eq!(
                    save_network(State(state.clone()), Json(config()))
                        .await
                        .status(),
                    StatusCode::OK
                );
                let response = network(State(state.clone())).await;
                assert_eq!(response.status(), StatusCode::OK);
                let bytes = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                let text = std::str::from_utf8(&bytes).unwrap();
                assert!(text.contains("relay.example") && !text.contains("hidden_"));
                let mut bad = config();
                bad.ice_servers.clear();
                assert_eq!(
                    save_network(State(state.clone()), Json(bad)).await.status(),
                    StatusCode::BAD_REQUEST
                );
                assert!(rtc::Network::load(&state.paths).unwrap().relay_only);
                let input = Enrollment {
                    request: Request {
                        key: "00".into(),
                        expires: 1,
                    },
                    name: "fixture".into(),
                    kind: None,
                    hub_origin: None,
                    pair_relay: None,
                    fingerprint: "wrong".into(),
                };
                assert_eq!(
                    approve(State(state.clone()), HeaderMap::new(), Json(input))
                        .await
                        .status(),
                    StatusCode::FORBIDDEN
                );
            })
            .await;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Device {
    seed: [u8; 32],
    remote: String,
    secret: [u8; 32],
}

// Keep the identity serialization (and therefore the journal token) stable.
// A legacy daemon cannot open a relay-only record as a direct connection.
#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum StoredDevice {
    Relayed {
        device: Device,
        pair_relay: PairRelay,
    },
    Original(Device),
}

impl StoredDevice {
    fn new(device: Device, relay: Option<PairRelay>) -> Self {
        match relay {
            Some(pair_relay) => Self::Relayed { device, pair_relay },
            None => Self::Original(device),
        }
    }
    fn identity(self) -> Device {
        match self {
            Self::Relayed { device, .. } | Self::Original(device) => device,
        }
    }
    fn network(self, token: &str, default: &rtc::Network) -> Result<rtc::Network> {
        match self {
            Self::Relayed { device, pair_relay } => {
                ensure!(device.token()? == token);
                pair_relay.network(default.port, "hub")
            }
            Self::Original(device) => {
                ensure!(device.token()? == token);
                Ok(default.clone())
            }
        }
    }
}

impl Device {
    // Only the hub holds this token. Bind the whole record to the pairing
    // journal so replacing a file never authorizes a different public key.
    fn token(&self) -> Result<String> {
        Ok(fingerprint(&serde_json::to_vec(self)?))
    }
}

// Called only after fresh Serve authorization, using the verified whois
// identity. A proof cannot create a session, pairing or offer.
fn prove_binding(
    state: &AppState,
    headers: &HeaderMap,
    verified_login: &str,
    challenge: &selection::Challenge,
) -> Result<Vec<u8>> {
    let login = headers
        .get("tailscale-user-login")
        .context("login")?
        .to_str()?
        .trim()
        .to_ascii_lowercase();
    let config = state.config();
    ensure!(
        config.server.dashboard
            && crate::tailnet::browser_identity_allowed(&config.tailnet, &login)
            && login.eq_ignore_ascii_case(verified_login.trim())
    );
    let host = headers
        .get("host")
        .context("host")?
        .to_str()?
        .to_ascii_lowercase();
    ensure!(
        challenge.origin == format!("https://{host}")
            && state.tailnet_origin_allowed(&challenge.origin)
    );
    let device_id = format!("rtc-{}", &hex::encode(challenge.device)[..32]);
    let device = read::<StoredDevice>(&root(&state.paths)?.join(&device_id))?.identity();
    let lease = state
        .pairing
        .private_lease(&device.token()?)
        .context("withdrawn")?;
    ensure!(lease.private_route && lease.machine_id == device_id && lease.valid());
    let remote = hex::decode(device.remote)?;
    ensure!(fingerprint(&remote) == hex::encode(challenge.device));
    let link = Link::new(device.seed, remote, device.secret)?;
    link.sign(&challenge.message())
}

pub(crate) fn binding(
    state: &AppState,
    headers: &HeaderMap,
    verified_login: &str,
    challenge: &selection::Challenge,
) -> Response {
    match prove_binding(state, headers, verified_login, challenge) {
        Ok(signature) => (
            [
                ("cache-control", "no-store"),
                ("content-type", "application/octet-stream"),
            ],
            signature,
        )
            .into_response(),
        Err(_) => StatusCode::FORBIDDEN.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MailboxRequest {
    machine_id: String,
    revision: Uuid,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MailboxKeys {
    client: String,
    hub: String,
}

// Only export pinned verification keys. Generate the independent mailbox
// credential in the CLI so it never enters a dashboard response or audit.
fn active_keys(state: &AppState, input: &MailboxRequest) -> Result<MailboxKeys> {
    let _guard = state.pairing_lock.lock().expect("pairing operation");
    pinned_keys(state, input)
}

fn pinned_keys(state: &AppState, input: &MailboxRequest) -> Result<MailboxKeys> {
    let device = active_device(state, input)?;
    Ok(MailboxKeys {
        client: device.remote,
        hub: hex::encode(public(device.seed)?),
    })
}

fn active_device(state: &AppState, input: &MailboxRequest) -> Result<Device> {
    let id = &input.machine_id;
    ensure!(
        id.len() == 36
            && id
                .strip_prefix("rtc-")
                .is_some_and(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
    );
    let device = read::<StoredDevice>(&root(&state.paths)?.join(id))?.identity();
    let lease = state
        .pairing
        .private_lease(&device.token()?)
        .context("withdrawn")?;
    ensure!(
        lease.private_route
            && lease.machine_id == *id
            && lease.id == input.revision
            && lease.valid()
    );
    Ok(device)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub(crate) enum RelayChoice {
    Default,
    Only(PairRelay),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RelayRequest {
    pairing: MailboxRequest,
    choice: RelayChoice,
}

pub(crate) async fn set_relay(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<RelayRequest>,
) -> Response {
    if !administrator(&state, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let relay = match input.choice {
        RelayChoice::Default => None,
        RelayChoice::Only(relay) if relay.validate().is_ok() => Some(relay),
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let _guard = state.pairing_lock.lock().expect("pairing operation");
    let Ok(device) = active_device(&state, &input.pairing) else {
        return (
            StatusCode::CONFLICT,
            "Check the active device and revision with private status.",
        )
            .into_response();
    };
    let id = &input.pairing.machine_id;
    let enabled = relay.is_some();
    let save = || -> Result<()> {
        let dir = root(&state.paths)?;
        util::write_atomic(
            &dir.join(id),
            &serde_json::to_vec(&StoredDevice::new(device, relay))?,
        )?;
        util::sync_dir(&dir)
    };
    if save().is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    state.audit(
        "private.relay",
        serde_json::json!({"machine_id":id,"override":enabled}),
    );
    Json(serde_json::json!({"saved":true})).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DiscoveryRequest {
    pairing: MailboxRequest,
    destination: String,
}

pub(crate) async fn set_discovery(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<DiscoveryRequest>,
) -> Response {
    if !administrator(&state, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(route) = discovery::Route::new(&input.destination) else {
        return (
            StatusCode::BAD_REQUEST,
            "Use a canonical HTTPS DNS origin or local with orqella-freenet installed.",
        )
            .into_response();
    };
    let _guard = state.pairing_lock.lock().expect("pairing operation");
    let Ok(keys) = pinned_keys(&state, &input.pairing) else {
        return (
            StatusCode::CONFLICT,
            "Check the active device and revision with private status.",
        )
            .into_response();
    };
    let listeners = state.private_listeners.lock().expect("private listeners");
    let Some(tx) = listeners.get(&input.pairing.revision) else {
        return (
            StatusCode::CONFLICT,
            "Check private network settings and restart the hub.",
        )
            .into_response();
    };
    let id = &input.pairing.machine_id;
    let key = hex::decode(keys.hub).expect("encoded hub key");
    if route.save(&state.paths, id, &key).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    tx.send_replace(Some(route));
    state.audit(
        "private.discovery",
        serde_json::json!({"machine_id":id,"https":input.destination!="local"}),
    );
    Json(serde_json::json!({"saved":true})).into_response()
}

pub(crate) async fn mailbox_keys(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<MailboxRequest>,
) -> Response {
    if !administrator(&state, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match active_keys(&state, &input) {
        Ok(keys) => ([("cache-control", "no-store")], Json(keys)).into_response(),
        Err(_) => (
            StatusCode::CONFLICT,
            "Check the active device and revision with private status",
        )
            .into_response(),
    }
}

pub fn provision_mailbox(dir: &Path, id: &str, value: serde_json::Value) -> Result<()> {
    let keys: MailboxKeys = serde_json::from_value(value)?;
    let client = hex::decode(keys.client)?;
    let hub = hex::decode(keys.hub)?;
    let size = signature::ML_DSA_65_SIGNING.public_key_len();
    ensure!(client.len() == size && hub.len() == size && client != hub);
    ensure!(id == format!("rtc-{}", &fingerprint(&client)[..32]));
    ensure!(
        cfg!(unix),
        "mailbox provisioning requires Unix file permissions"
    );
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .context("choose a new directory in a trusted location")?;
    util::write_atomic(&dir.join("client.pub"), &client)?;
    util::write_atomic(&dir.join("hub.pub"), &hub)?;
    // Write last: an incomplete directory cannot start accepting requests.
    util::write_atomic(
        &dir.join("token"),
        hex::encode(rand::random::<[u8; 32]>()).as_bytes(),
    )?;
    util::sync_dir(dir)?;
    util::sync_dir(
        dir.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )
}

pub(crate) async fn approve(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<Enrollment>,
) -> Response {
    let local = input.hub_origin.is_none()
        && input.pair_relay.is_none()
        && owner(&state)
        && serde_json::to_vec(&input.request)
            .is_ok_and(|bytes| fingerprint(&bytes) == input.fingerprint);
    if !local && !administrator(&state, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match enroll(&state, input) {
        Ok(approval) => ([("cache-control", "no-store")], Json(approval)).into_response(),
        Err(_) => (
            StatusCode::BAD_REQUEST,
            "Approval failed. Check the request, clock, helper, network settings and storage. \
             Use a fresh request for each device.",
        )
            .into_response(),
    }
}

fn enroll(state: &Arc<AppState>, input: Enrollment) -> Result<Approval> {
    let _guard = state.pairing_lock.lock().expect("pairing operation");
    let now = now()?;
    let request = input.request;
    ensure!(request.expires > now && request.expires <= now + 600);
    ensure!(
        !input.name.trim().is_empty()
            && input.name.len() <= 80
            && !input.name.contains(char::is_control)
    );
    let remote = hex::decode(&request.key)?;
    ensure!(remote.len() == signature::ML_DSA_65_SIGNING.public_key_len());
    let id = format!("rtc-{}", &fingerprint(&remote)[..32]);
    ensure!(!state.pairing.list().iter().any(|d| d.machine_id == id));
    let dir = root(&state.paths)?;
    let net = rtc::Network::load(&state.paths)?;
    if let Some(origin) = &input.hub_origin {
        invite::check_origin(origin)?;
    }
    if let Some(relay) = &input.pair_relay {
        relay.validate()?;
    }
    let route = discovery::Route::new(input.hub_origin.as_deref().unwrap_or("local"))?;
    let device = Device {
        seed: rand::random(),
        remote: request.key,
        secret: rand::random(),
    };
    let config = state.config();
    ensure!(config.server.dashboard, "dashboard disabled");
    let approval = Approval {
        device: fingerprint(&remote),
        key: hex::encode(public(device.seed)?),
        secret: device.secret,
        expires: now + 600,
        host: config.canonical_host().into(),
        port: config.server.port,
    };
    let kind = input.kind.unwrap_or_else(|| "desktop".into());
    ensure!(matches!(kind.as_str(), "desktop" | "mobile" | "browser"));
    let source = PairingSource {
        machine_id: id.clone(),
        name: input.name,
        kind,
        url: None,
        transport: "webrtc".into(),
    };
    create(&dir.join(format!("{id}.seq")), &0u64)?;
    let record = StoredDevice::new(device, input.pair_relay);
    create(&dir.join(&id), &record)?;
    let device = record.identity();
    if input.hub_origin.is_some() {
        route.save(&state.paths, &id, &public(device.seed)?)?;
    }
    state
        .pairing
        .register_bound(&source, &device.token()?, "", |_| Ok(()))?;
    listen(state, &id, device, net)?;
    state.audit("private.approve", serde_json::json!({"machine_id":id}));
    Ok(approval)
}

pub(crate) fn resume(state: &Arc<AppState>) {
    for device in state
        .pairing
        .list()
        .into_iter()
        .filter(|d| d.transport == "webrtc" && !d.revoked)
    {
        let id = device.machine_id;
        let start = || -> Result<()> {
            ensure!(
                id.len() == 36
                    && id
                        .strip_prefix("rtc-")
                        .is_some_and(|v| v.bytes().all(|b| b.is_ascii_hexdigit()))
            );
            let record = read::<StoredDevice>(&root(&state.paths)?.join(&id))?.identity();
            listen(state, &id, record, rtc::Network::load(&state.paths)?)
        };
        if start().is_err() {
            tracing::warn!(
                "private route unavailable; check local device state and network settings"
            );
        }
    }
}

fn listen(state: &Arc<AppState>, id: &str, device: Device, net: rtc::Network) -> Result<()> {
    let token = device.token()?;
    let record = root(&state.paths)?.join(id);
    let lease = state
        .pairing
        .private_lease(&token)
        .filter(|p| p.private_route && p.machine_id == id)
        .context("pair withdrawn")?;
    let link = Arc::new(Link::new(
        device.seed,
        hex::decode(device.remote)?,
        device.secret,
    )?);
    let path = root(&state.paths)?.join(format!("{id}.seq"));
    let mut floor = read(&path)?;
    let route = discovery::Route::load(&state.paths, id, link.key.public_key().as_ref()).ok();
    if route.is_none() {
        tracing::warn!(
            "private discovery paused; check the helper or use private discovery to select a destination"
        );
    }
    let (tx, mut updates) = tokio::sync::watch::channel(route);
    state
        .private_listeners
        .lock()
        .expect("private listeners")
        .insert(lease.id, tx);
    let state = state.clone();
    tokio::spawn(async move {
        let mut calls = JoinSet::new();
        let revoked = lease.clone().revoked();
        tokio::pin!(revoked);
        loop {
            let route = updates.borrow_and_update().clone();
            let offer = async {
                match &route {
                    Some(r) => r.offer(&link, net.port, floor).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                _=&mut revoked=>break,
                changed=updates.changed()=>{ if changed.is_err() {break;} },
                _=calls.join_next(),if !calls.is_empty()=>{},
                (seq,offer)=offer=>{
                    if advance(&path,seq).is_err(){
                        tracing::warn!("private route suspended: could not save negotiation sequence");
                        break;
                    }
                    floor=seq;
                    // Only one native profile per enrollment. Replacement
                    // terminates old streams; no queued request is carried over.
                    calls.abort_all();
                    let state=state.clone();
                    let lease=lease.clone();
                    let link=link.clone();
                    // Snapshot the relay policy once per new offer. A damaged
                    // record cannot fall back to direct or another operator.
                    let Ok(net)=read::<StoredDevice>(&record).and_then(|r|r.network(&token,&net)) else {
                        tracing::warn!("private negotiation paused: check device relay settings");
                        continue;
                    };
                    let route=route.expect("active discovery");
                    calls.spawn(async move {
                        if serve(state,lease,link,net,route,seq,offer).await.is_err(){
                            tracing::warn!("private negotiation ended without a usable route");
                        }
                    });
                }
            }
        }
        state
            .private_listeners
            .lock()
            .expect("private listeners")
            .remove(&lease.id);
    });
    Ok(())
}

async fn serve(
    state: Arc<AppState>,
    lease: PairLease,
    link: Arc<Link>,
    net: rtc::Network,
    route: discovery::Route,
    seq: u64,
    offer: signal::Signal,
) -> Result<()> {
    let nonce = offer.nonce;
    let (pc, incoming, tls, publication) = timeout(Duration::from_secs(30), async {
        let pc = rtc::Peer::new(&net).await?;
        let incoming = pc.incoming();
        let (tls, certificate) = rtc::server()?;
        let sdp = pc.local(Some(offer.sdp)).await?;
        ensure!(offer.expires > now()? && lease.valid());
        let publication = route
            .answer(
                &link,
                net.port,
                seq,
                signal::Signal {
                    nonce,
                    expires: now()? + 60,
                    sdp,
                    certificate: Some(certificate),
                },
            )
            .await?;
        Ok::<_, anyhow::Error>((pc, incoming, tls, publication))
    })
    .await??;
    let authenticate = async {
        let first = timeout(Duration::from_secs(40), incoming)
            .await?
            .context("ICE unavailable")?;
        timeout(
            Duration::from_secs(10),
            rtc::accept(first, &tls, &link, nonce),
        )
        .await?
    };
    let mut control = match publication {
        signal::Publication::Confirmed => {
            tracing::debug!("published private answer");
            authenticate.await?
        }
        signal::Publication::Silent => {
            // A delivered answer can open this channel before the writer
            // times out. Only the original nonce-bound mutual proof counts.
            // No other negotiation, discovery request or activation here.
            ensure!(offer.expires > now()? && lease.valid());
            tracing::debug!("waiting for private proof after unconfirmed answer");
            let control = timeout(Duration::from_secs(15), authenticate).await??;
            ensure!(offer.expires > now()?);
            tracing::debug!("authenticated original client after unconfirmed answer");
            control
        }
    };
    ensure!(lease.valid() && state.config().server.dashboard);
    control.write_u128(lease.id.as_u128()).await?;
    match timeout(Duration::from_secs(5), control.read_u8()).await?? {
        1 if lease.valid() => {
            let code = state.pairing.native_for(lease.clone()).code;
            control.write_u16(code.len().try_into()?).await?;
            control.write_all(code.as_bytes()).await?;
        }
        0 if lease.valid() => control.write_u16(0).await?,
        _ => bail!("invalid activation"),
    }
    control.flush().await?;
    let mut mux = rtc::multiplex(control, yamux::Mode::Server);
    let app = http::router(state.clone());
    let mut streams = JoinSet::new();
    loop {
        tokio::select! {
            _=streams.join_next(),if !streams.is_empty()=>{},
            _=tokio::time::sleep(Duration::from_secs(5))=>if pc.ended(){break;},
            next=std::future::poll_fn(|cx|mux.poll_next_inbound(cx))=>{
                let Some(Ok(stream))=next else {break};
                if streams.len()>=64 {continue;}
                let (app,state,lease)=(app.clone(),state.clone(),lease.clone());
                streams.spawn(async move {
                    let io=stream.compat();
                    let handler=hyper::service::service_fn(move |req| {
                        let state=state.clone();
                        let app=app.clone();
                        let lease=lease.clone();
                        async move {
                            let response=authenticated_dispatch(state,app,lease,req).await;
                            Ok::<_,std::convert::Infallible>(response)
                        }
                    });
                    let _=hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(io),handler).with_upgrades().await;
                });
            }
        }
    }
    Ok(())
}

// The native page proxy sends the dashboard authority and a virtual host.
// pages::resolve independently validates the live grant and pairing generation.
fn valid_page_host(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all("x-orqella-page-host").iter();
    let Some(host) = values.next() else {
        return true;
    };
    values.next().is_none()
        && host
            .to_str()
            .ok()
            .and_then(|v| v.strip_suffix(".pages.orqella.invalid"))
            .is_some_and(|v| {
                v.len() == 48 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
}

pub(crate) async fn authenticated_dispatch(
    state: Arc<AppState>,
    app: Router,
    lease: PairLease,
    req: HttpRequest<hyper::body::Incoming>,
) -> Response {
    AUTHENTICATED
        .scope(lease.id, dispatch(state, app, lease, req))
        .await
}

async fn dispatch(
    state: Arc<AppState>,
    app: Router,
    lease: PairLease,
    req: HttpRequest<hyper::body::Incoming>,
) -> Response {
    let mut req = req.map(Body::new);
    if !lease.valid()
        || !state.config().server.dashboard
        || req.uri().authority().is_some()
        || req.method() == axum::http::Method::CONNECT
        || !valid_page_host(req.headers())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    for key in [
        "x-orqella-admin-token",
        "x-orqella-bootstrap",
        "x-orqella-peer-token",
        "x-orqella-home",
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-proto",
        "x-forwarded-host",
    ] {
        req.headers_mut().remove(key);
    }
    if req
        .headers()
        .keys()
        .any(|key| key.as_str().starts_with("tailscale-"))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let target_header = "x-orqella-private-target";
    if req.headers().get_all(target_header).iter().nth(1).is_some() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let condition = req.headers_mut().remove(target_header);
    if let Some((mount, node)) = http::app_route_for_state(&state, req.headers()) {
        if req.headers().contains_key("x-orqella-page-host") {
            return StatusCode::FORBIDDEN.into_response();
        }
        if let (Some(node), Some(expected)) = (&node, &condition) {
            let Some(target) = http::peer_apps::check(&state, node, &mount, expected) else {
                return StatusCode::PRECONDITION_FAILED.into_response();
            };
            req.extensions_mut().insert(target);
        } else if let Some(expected) = condition {
            let Some(target) = state.config().proxy(&mount).and_then(app_target) else {
                return StatusCode::PRECONDITION_FAILED.into_response();
            };
            if expected != target.as_str() {
                return StatusCode::PRECONDITION_FAILED.into_response();
            }
            req.extensions_mut().insert(AppTarget(target));
        }
        let prefix = node.map(|node| format!("/n/{node}")).unwrap_or_default();
        let Ok(uri) = format!("{prefix}/p/{mount}{}", req.uri()).parse() else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        *req.uri_mut() = uri;
    } else {
        let config = state.config();
        let expected = format!("{}:{}", config.canonical_host(), config.server.port);
        let path = req.uri().path();
        if condition.is_some()
            || req
                .headers()
                .get("host")
                .is_none_or(|v| v != expected.as_str())
            || path.starts_with("/api/v1/peer/")
            || path.starts_with("/api/v1/private/")
            || matches!(
                path,
                "/api/v1/pairing/claim"
                    | "/api/v1/pairing/native/start"
                    | "/__orqella/tailnet-session"
                    | "/__orqella/private-binding"
                    | "/__orqella/local"
                    | "/__orqella/probe"
                    | "/__orqella/bootstrap"
                    | "/mcp"
            )
        {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    app.oneshot(req).await.expect("infallible router")
}
