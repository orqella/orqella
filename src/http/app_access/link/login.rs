//! Continuity for the setup-created OpenCode app only. A receipt is a
//! comparison digest, never a credential. Mobile must still supply the
//! current native login over a fresh authorized grant. All receipt changes
//! serialize with registration and disconnect under the app access lock.
use super::*;
use std::fs;

fn slot(state: &AppState, origin: &str, owner: &[u8; 32], login: &str) -> std::path::PathBuf {
    let id = fingerprint(&json!([origin, owner, login.to_ascii_lowercase()]).to_string());
    state
        .paths
        .data_dir
        .join("home-logins")
        .join(hex::encode(id))
}

pub(super) fn forget(state: &AppState, origin: &str, owner: &[u8; 32], login: &str) -> Option<()> {
    match fs::remove_file(slot(state, origin, owner, login)) {
        Ok(()) => Some(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(()),
        Err(_) => None,
    }
}

pub(super) fn session(cookies: &[String]) -> Option<&String> {
    let mut candidates = cookies
        .iter()
        .filter(|s| s.starts_with("opencode_session_"));
    let pair = candidates.next()?;
    let (port, value) = pair.strip_prefix("opencode_session_")?.split_once('=')?;
    (candidates.next().is_none()
        && port.parse::<u16>().ok()? != 0
        && !value.is_empty()
        && !value.contains(';'))
    .then_some(pair)
}

pub(super) fn reviewed(
    state: &AppState,
    origin: &str,
    link: &Link,
    principal: [u8; 32],
    pair: &str,
    replace: bool,
) -> bool {
    let path = slot(state, origin, &link.owner, &link.login);
    let digest = fingerprint(
        &json!([
            "opencode-v1",
            origin,
            link.owner,
            link.login.to_ascii_lowercase(),
            link.native,
            principal,
            link.binding,
            link.key,
            pair,
        ])
        .to_string(),
    );
    if replace {
        // The old receipt was removed before replacement. Bound storage even
        // if Mobile is reinstalled repeatedly without disconnecting first.
        if fs::read_dir(path.parent().expect("receipt directory"))
            .is_ok_and(|mut files| files.nth(511).is_some())
        {
            return false;
        }
        util::write_atomic(&path, &digest).is_ok()
    } else {
        fs::read(path).is_ok_and(|saved| constant_time_eq(&saved, &digest))
    }
}

// A logout, rotation or rejected session must not be undone by a later
// restore. Never let a late response revoke a replacement approval.
pub(super) fn observe(
    state: &AppState,
    origin: &str,
    lease: &AccessLease,
    res: &Response,
) -> Option<()> {
    if res.status() == StatusCode::UNAUTHORIZED
        || res
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|v| v.as_bytes().starts_with(b"opencode_session_"))
    {
        let access = state.app_access.lock().expect("app grants");
        let link = access.links.get(origin)?;
        if link.generation != lease.id() || !lease.valid() {
            return None;
        }
        forget(state, origin, &link.owner, &link.login)?;
    }
    Some(())
}
