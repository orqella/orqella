//! One administrator-staged mailbox per hub. Only a local owner can start
//! the exchange. Bind the next steps to that session and a new random ID.
use super::*;
use crate::http::AppState;
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode as Status},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::process::Stdio;
use tokio::{io::AsyncWriteExt, process::Command, time::Instant};

const LIFETIME: Duration = Duration::from_secs(300);
const ENCODER: &str = "/usr/bin/qrencode";

pub(crate) struct Pending {
    id: Uuid,
    deadline: Instant,
    expires: u64,
    phase: Phase,
}

enum Phase {
    Ready(invite::Setup),
    Scanning {
        session: Uuid,
        name: String,
        exchange: Invitation,
        received: bool,
    },
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Action {
    Review,
    Begin {
        id: Uuid,
        origin: String,
        name: String,
        relay: Option<String>,
    },
    Read {
        id: Uuid,
    },
    Cancel {
        id: Uuid,
    },
    Approve {
        id: Uuid,
        fingerprint: String,
        confirmation: String,
    },
}

impl Pending {
    fn new(state: &Arc<AppState>, phase: Phase, expires: u64) -> Self {
        let id = Uuid::new_v4();
        let deadline = Instant::now() + LIFETIME;
        let weak = Arc::downgrade(state);
        tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            if let Some(state) = weak.upgrade() {
                let mut slot = state.phone_invitation.lock().await;
                if slot.as_ref().is_some_and(|p| p.id == id) {
                    *slot = None;
                }
            }
        });
        Self {
            id,
            deadline,
            expires,
            phase,
        }
    }

    fn expired(&self) -> bool {
        self.deadline <= Instant::now() || !now().is_ok_and(|time| time < self.expires)
    }

    fn matches(&self, id: Uuid, caller: Uuid) -> bool {
        self.id == id
            && match &self.phase {
                Phase::Ready(_) => true,
                Phase::Scanning { session, .. } => *session == caller,
            }
    }
}

fn reply(value: Value) -> Response {
    ([("cache-control", "no-store")], Json(value)).into_response()
}

pub(crate) async fn stage(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(setup): Json<invite::Setup>,
) -> Response {
    if !hub::administrator(&state, &headers) {
        return Status::FORBIDDEN.into_response();
    }
    if setup.validate().is_err() {
        return Status::BAD_REQUEST.into_response();
    }
    if !cfg!(target_os = "linux")
        || !Path::new(ENCODER).is_file()
        || (!setup.https_discovery && signal::helper().is_err())
        || !state.config().server.dashboard
    {
        return (
            Status::SERVICE_UNAVAILABLE,
            "Use a Linux dashboard hub with /usr/bin/qrencode. Local discovery also needs orqella-freenet.",
        )
            .into_response();
    }
    let Ok(mut slot) = state.phone_invitation.try_lock() else {
        return Status::CONFLICT.into_response();
    };
    if slot.as_ref().is_some_and(|p| !p.expired()) {
        return (
            Status::CONFLICT,
            "Another invitation is pending. Cancel it in Settings or wait for expiry.",
        )
            .into_response();
    }
    let Ok(time) = now() else {
        return Status::INTERNAL_SERVER_ERROR.into_response();
    };
    *slot = Some(Pending::new(
        &state,
        Phase::Ready(setup),
        time + LIFETIME.as_secs(),
    ));
    reply(json!({"staged":true}))
}

async fn render(qr: &str) -> Result<String> {
    let mut encoder = Command::new(ENCODER)
        .args(["-t", "PNG", "-l", "M", "-s", "6", "-o", "-"])
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    encoder
        .stdin
        .take()
        .context("missing encoder input")?
        .write_all(qr.as_bytes())
        .await?;
    let output = encoder.wait_with_output().await?;
    ensure!(
        output.status.success()
            && output.stdout.starts_with(b"\x89PNG\r\n\x1a\n")
            && output.stdout.len() <= 65536
    );
    Ok(STANDARD.encode(output.stdout))
}

pub(crate) async fn invitation(
    State(state): State<Arc<AppState>>,
    Json(action): Json<Action>,
) -> Response {
    let Some(caller) = hub::owner_session(&state) else {
        return Status::FORBIDDEN.into_response();
    };
    // No queuing a second mutation behind an in-flight operation. Taking
    // the pending state before network I/O makes cancellation fail closed.
    let mut slot = if matches!(action, Action::Cancel { .. }) {
        // A user can cancel while a read is waiting for the mailbox. Wait
        // only for that bounded request, then recheck the exact handle.
        state.phone_invitation.lock().await
    } else {
        let Ok(slot) = state.phone_invitation.try_lock() else {
            return Status::CONFLICT.into_response();
        };
        slot
    };
    if slot.as_ref().is_some_and(Pending::expired) {
        *slot = None;
    }
    let Some(pending) = slot.as_ref() else {
        return Status::GONE.into_response();
    };
    let id = match &action {
        Action::Review => {
            return match &pending.phase {
                Phase::Ready(setup) => {
                    let mut info = json!({"id":pending.id,"origin":setup.origin,"expires":pending.expires,"https_discovery":setup.https_discovery});
                    if let Some(relay) = &setup.pair_relay {
                        info["relay"] = json!(relay.url);
                    }
                    reply(info)
                }
                _ => Status::CONFLICT.into_response(),
            };
        }
        Action::Begin { id, .. }
        | Action::Read { id }
        | Action::Cancel { id }
        | Action::Approve { id, .. } => *id,
    };
    if !pending.matches(id, caller) {
        return Status::CONFLICT.into_response();
    }
    if matches!(action, Action::Cancel { .. }) {
        *slot = None;
        return reply(json!({"cancelled":true}));
    }
    let allowed = matches!(
        (&pending.phase, &action),
        (Phase::Ready(_), Action::Begin { .. })
            | (
                Phase::Scanning {
                    received: false,
                    ..
                },
                Action::Read { .. }
            )
            | (
                Phase::Scanning { received: true, .. },
                Action::Approve { .. }
            )
    );
    if !allowed {
        return Status::CONFLICT.into_response();
    }
    let mut pending = slot.take().expect("checked invitation");
    match action {
        Action::Begin {
            origin,
            name,
            relay,
            ..
        } => {
            let Phase::Ready(setup) = pending.phase else {
                unreachable!()
            };
            if origin != setup.origin
                || relay.as_ref() != setup.pair_relay.as_ref().map(|r| &r.url)
                || name.trim().is_empty()
                || name.len() > 80
                || name.contains(char::is_control)
            {
                return Status::BAD_REQUEST.into_response();
            }
            let Ok((exchange, qr)) = Invitation::prepare(setup) else {
                return Status::INTERNAL_SERVER_ERROR.into_response();
            };
            let Ok(Ok(image)) = timeout(Duration::from_secs(3), render(&qr)).await else {
                return Status::SERVICE_UNAVAILABLE.into_response();
            };
            if hub::owner_session(&state) != Some(caller) || exchange.begin().await.is_err() {
                return Status::BAD_GATEWAY.into_response();
            }
            if hub::owner_session(&state) != Some(caller) {
                return Status::GONE.into_response();
            }
            let expires = exchange.expires;
            let active = Pending::new(
                &state,
                Phase::Scanning {
                    session: caller,
                    name,
                    exchange,
                    received: false,
                },
                expires,
            );
            let response = reply(json!({"id":active.id,"expires":expires,"image":image}));
            *slot = Some(active);
            response
        }
        Action::Read { .. } => {
            let Phase::Scanning {
                exchange, received, ..
            } = &mut pending.phase
            else {
                unreachable!()
            };
            let Ok(digest) = exchange.receive().await else {
                return Status::BAD_GATEWAY.into_response();
            };
            *received = digest.is_some();
            if pending.expired() || hub::owner_session(&state) != Some(caller) {
                return Status::GONE.into_response();
            }
            *slot = Some(pending);
            reply(json!({"fingerprint":digest}))
        }
        Action::Approve {
            fingerprint,
            confirmation,
            ..
        } => {
            let Phase::Scanning { exchange, name, .. } = pending.phase else {
                unreachable!()
            };
            let Ok(request) = exchange.checked_request(&fingerprint, &confirmation) else {
                return Status::BAD_REQUEST.into_response();
            };
            let origin = exchange.https_discovery.then(|| exchange.origin.clone());
            let Ok(approval) =
                hub::enroll_phone(&state, name, request, origin, exchange.pair_relay.clone())
            else {
                return Status::CONFLICT.into_response();
            };
            let Ok(value) = serde_json::to_value(approval) else {
                return Status::INTERNAL_SERVER_ERROR.into_response();
            };
            match exchange.publish(value).await {
                Ok(digest) => reply(json!({"fingerprint":digest})),
                Err(_) => Status::BAD_GATEWAY.into_response(),
            }
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairing::REQUEST_ACCESS;

    fn setup() -> invite::Setup {
        serde_json::from_value(json!({
            "origin":"https://mail.example", "owner":"c".repeat(64),
        }))
        .unwrap()
    }

    async fn call(state: &Arc<AppState>, login: &str, action: Action) -> Response {
        REQUEST_ACCESS
            .scope(
                state.session_grant(login),
                invitation(State(state.clone()), Json(action)),
            )
            .await
    }

    #[tokio::test]
    async fn relay_review_requires_exact_url_and_keeps_password_private() -> Result<()> {
        let home = tempfile::tempdir()?;
        let state = AppState::new(Paths::from_root(home.path())?, Default::default()).await?;
        let login = state.issue_session(None);
        let url = "turns:relay.example:5349?transport=tcp";
        let mut staged = setup();
        let secret = "a".repeat(64);
        staged.pair_relay = Some(PairRelay {
            url: url.into(),
            password: secret.clone(),
        });
        staged.validate()?;
        let pending = Pending::new(&state, Phase::Ready(staged), now()? + 300);
        let id = pending.id;
        *state.phone_invitation.lock().await = Some(pending);
        let reply = call(&state, &login, Action::Review).await;
        let bytes = axum::body::to_bytes(reply.into_body(), 1024).await?;
        let data: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(data["relay"], url);
        assert!(!data.to_string().contains(&secret));
        let action = Action::Begin {
            id,
            origin: "https://mail.example".into(),
            name: "phone".into(),
            relay: None,
        };
        assert_eq!(
            call(&state, &login, action).await.status(),
            Status::BAD_REQUEST
        );
        Ok(())
    }

    #[tokio::test]
    async fn staging_is_admin_only_and_review_returns_no_credential() -> Result<()> {
        let home = tempfile::tempdir()?;
        let state = AppState::new(Paths::from_root(home.path())?, Default::default()).await?;
        let login = state.issue_session(None);
        let serve = state.issue_serve_session("owner@example.invalid");
        let mut headers = HeaderMap::new();
        for key in [None, Some("origin"), Some("cookie")] {
            if let Some(key) = key {
                headers.insert("x-orqella-admin-token", state.admin_token.parse()?);
                headers.insert(key, "test".parse()?);
            }
            assert_eq!(
                stage(State(state.clone()), headers.clone(), Json(setup()))
                    .await
                    .status(),
                Status::FORBIDDEN
            );
            headers.clear();
        }
        let pending = Pending::new(&state, Phase::Ready(setup()), now()? + 300);
        let id = pending.id;
        *state.phone_invitation.lock().await = Some(pending);
        for token in ["", &serve] {
            assert_eq!(
                call(&state, token, Action::Review).await.status(),
                Status::FORBIDDEN
            );
            assert_eq!(
                call(&state, token, Action::Cancel { id }).await.status(),
                Status::FORBIDDEN
            );
        }
        let review = call(&state, &login, Action::Review).await;
        assert_eq!(review.headers()["cache-control"], "no-store");
        let bytes = axum::body::to_bytes(review.into_body(), 1024).await?;
        let fields: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(fields.as_object().unwrap().len(), 4);
        assert_eq!(fields["https_discovery"], false);
        assert_eq!(fields["origin"], "https://mail.example");
        assert_eq!(fields["id"], id.to_string());
        assert!(fields["expires"].is_u64());
        let wrong = Action::Begin {
            id,
            relay: None,
            origin: "https://other.example".into(),
            name: "phone".into(),
        };
        assert_eq!(
            call(&state, &login, wrong).await.status(),
            Status::BAD_REQUEST
        );
        assert_eq!(
            call(&state, &login, Action::Review).await.status(),
            Status::GONE
        );
        Ok(())
    }

    #[tokio::test]
    async fn session_and_phase_are_bound_and_expiry_or_cancel_consumes_setup() -> Result<()> {
        let home = tempfile::tempdir()?;
        let state = AppState::new(Paths::from_root(home.path())?, Default::default()).await?;
        let login = state.issue_session(None);
        let other = state.issue_session(None);
        let AccessLease::Session { id: session, .. } = state.session_grant(&login).unwrap() else {
            unreachable!()
        };
        let (exchange, _) = Invitation::prepare(setup())?;
        let pending = Pending::new(
            &state,
            Phase::Scanning {
                session,
                name: "phone".into(),
                exchange,
                received: false,
            },
            now()? + 300,
        );
        let id = pending.id;
        *state.phone_invitation.lock().await = Some(pending);
        assert_eq!(
            call(&state, &other, Action::Cancel { id }).await.status(),
            Status::CONFLICT
        );
        assert_eq!(
            call(&state, &other, Action::Read { id }).await.status(),
            Status::CONFLICT
        );
        assert_eq!(
            call(&state, &login, Action::Review).await.status(),
            Status::CONFLICT
        );
        let premature = Action::Approve {
            id,
            fingerprint: "".into(),
            confirmation: "".into(),
        };
        assert_eq!(
            call(&state, &login, premature).await.status(),
            Status::CONFLICT
        );
        assert_eq!(
            call(&state, &login, Action::Cancel { id }).await.status(),
            Status::OK
        );
        assert_eq!(
            call(&state, &login, Action::Cancel { id }).await.status(),
            Status::GONE
        );
        for wall_clock in [true, false] {
            let mut next = Pending::new(&state, Phase::Ready(setup()), now()? + 300);
            if wall_clock {
                next.expires = now()?;
            } else {
                next.deadline = Instant::now();
            }
            *state.phone_invitation.lock().await = Some(next);
            assert_eq!(
                call(&state, &login, Action::Review).await.status(),
                Status::GONE
            );
            assert!(state.phone_invitation.lock().await.is_none());
        }
        assert!(state.pairing.list().is_empty());
        Ok(())
    }
}
