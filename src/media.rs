//! Short-lived, module-scoped capabilities for same-origin media streaming.
//!
//! A module page cannot present the sidecar token to `<video>`/`<img>`, and its
//! sandboxed frame must not receive it. Instead the daemon mints an opaque,
//! expiring capability bound to one module. The page builds URLs under
//! `/m/<id>/media/<token>/…`; the media route verifies the capability and
//! proxies GET/HEAD to that module's own sidecar with the real sidecar token,
//! streaming the body (and Range) through unchanged.
//!
//! The capability grants exactly the authority the module already has through
//! `backend.request` — access to its own sidecar — and nothing else. It is
//! signed with an in-memory per-process key, so it cannot be forged and simply
//! becomes invalid on restart.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

type HmacSha256 = Hmac<Sha256>;

fn secret() -> &'static [u8; 32] {
    static SECRET: OnceLock<[u8; 32]> = OnceLock::new();
    SECRET.get_or_init(rand::random)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn sign(payload: &str) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(secret()).expect("hmac accepts any key length");
    mac.update(payload.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// Issue a capability token scoped to `module` for `ttl_secs`.
pub fn issue(module: &str, ttl_secs: u64) -> String {
    issue_for(module, ttl_secs, "")
}

pub(crate) fn issue_for(scope: &str, ttl_secs: u64, forwarded: &str) -> String {
    let expires = now_secs().saturating_add(ttl_secs);
    let owner = crate::pairing::current_access().map(|p| p.id());
    let payload = serde_json::to_string(&(scope, expires, owner, forwarded)).expect("media grant");
    let encoded_payload = URL_SAFE_NO_PAD.encode(payload.as_bytes());
    let encoded_sig = URL_SAFE_NO_PAD.encode(sign(&payload));
    format!("{encoded_payload}.{encoded_sig}")
}

/// Verify that `token` was issued for `module` and has not expired.
fn verify(token: &str, scope: &str) -> Option<(Option<uuid::Uuid>, String)> {
    let (payload_b64, sig_b64) = token.split_once('.')?;
    let payload = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let expected_sig = URL_SAFE_NO_PAD.decode(sig_b64).ok()?;
    let mut mac = HmacSha256::new_from_slice(secret()).expect("hmac accepts any key length");
    mac.update(&payload);
    mac.verify_slice(&expected_sig).ok()?;
    let (bound, exp, owner, forwarded): (String, u64, Option<uuid::Uuid>, String) =
        serde_json::from_slice(&payload).ok()?;
    (bound == scope && exp >= now_secs()).then_some((owner, forwarded))
}

pub(crate) fn authorize(
    resolve: impl FnOnce(uuid::Uuid) -> Option<crate::pairing::AccessLease>,
    token: &str,
    scope: &str,
) -> Option<(Option<crate::pairing::AccessLease>, String)> {
    let (owner, forwarded) = verify(token, scope)?;
    let pair = match owner {
        Some(id) => Some(resolve(id)?),
        None => None,
    };
    #[cfg(feature = "private-route")]
    if !crate::private_route::permits(pair.as_ref()) {
        return None;
    }
    Some((pair, forwarded))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_for_the_same_module() {
        let token = issue("com.example.media", 60);
        assert!(verify(&token, "com.example.media").is_some());
    }

    #[test]
    fn rejects_other_modules_and_tampering() {
        let token = issue("com.example.media", 60);
        assert!(verify(&token, "com.example.other").is_none());
        assert!(verify("garbage", "com.example.media").is_none());
        assert!(verify("a.b", "com.example.media").is_none());

        let (payload, sig) = token.split_once('.').expect("token parts");
        let tampered = format!("{payload}x.{sig}");
        assert!(verify(&tampered, "com.example.media").is_none());
    }

    #[test]
    fn rejects_expired() {
        let token = issue("com.example.media", 0);
        // exp == now is treated as expired only once the second ticks over; not
        // worth sleeping in a unit test, so just confirm a clearly past token.
        let payload = r#"["com.example.media",1,null,""]"#.to_string();
        let encoded_payload = URL_SAFE_NO_PAD.encode(payload.as_bytes());
        let encoded_sig = URL_SAFE_NO_PAD.encode(sign(&payload));
        let expired = format!("{encoded_payload}.{encoded_sig}");
        assert!(verify(&expired, "com.example.media").is_none());
        // A zero-TTL token is still accepted within the same second; ensure the
        // normal token path itself works.
        let _ = token;
    }
}
