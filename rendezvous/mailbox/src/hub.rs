//! Optional, independently authenticated access for the responding hub.
//! A phone bearer never authorizes a poll or answer publication.
use super::*;
use std::collections::HashMap;
use tokio::sync::watch;

const PROOF: &[u8] = b"orqella/mailbox-hub/1\0";
const CHALLENGE: usize = 32;

pub(super) fn valid_origin(origin: &str) -> bool {
    let Some(authority) = origin.strip_prefix("https://") else {
        return false;
    };
    if origin.len() > 280 || parse_origin(origin).is_none() {
        return false;
    }
    let host = if let Some((host, port)) = authority.split_once(':') {
        if !port
            .parse::<u16>()
            .is_ok_and(|p| p != 0 && p != 443 && p.to_string() == port)
        {
            return false;
        }
        host
    } else {
        authority
    };
    let last = host.rsplit('.').next().unwrap_or_default();
    host.len() <= 253
        && !last.bytes().all(|b| b.is_ascii_digit())
        && !last
            .strip_prefix("0x")
            .is_some_and(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
        && host.split('.').all(|s| {
            (1..=63).contains(&s.len())
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

pub(super) struct Discovery {
    origin: String,
    slots: Semaphore,
    budget: Mutex<Instant>,
    challenges: Mutex<HashMap<[u8; CHALLENGE], Instant>>,
    confirmed: watch::Sender<u64>,
}

impl Discovery {
    pub(super) fn new(origin: String) -> Self {
        Self {
            origin,
            slots: Semaphore::new(3),
            budget: Mutex::new(Instant::now()),
            challenges: Mutex::default(),
            confirmed: watch::Sender::new(0),
        }
    }

    pub(super) fn confirmed_offer(&self, sequence: u64) {
        self.confirmed.send_if_modified(|last| {
            if sequence <= *last {
                return false;
            }
            *last = sequence;
            true
        });
    }

    // A live subscription may miss an update. After a newer local PUT is
    // acknowledged, allow one fresh GET within this same authenticated poll.
    // A hint never supplies a record, advances the floor or retries a write.
    async fn poll<F: Future<Output = io::Result<Option<Vec<u8>>>>>(
        &self,
        floor: u64,
        mut read: impl FnMut() -> F,
    ) -> io::Result<Option<Vec<u8>>> {
        let mut updates = self.confirmed.subscribe();
        let prior = *updates.borrow_and_update();
        tokio::select! {
            biased;
            result = read() => return result,
            _ = updates.wait_for(|seq| *seq > floor.max(prior)) => {}
        }
        // Drop the previous read (and its kill-on-drop helper) first.
        read().await
    }

    fn issue(&self) -> Result<[u8; CHALLENGE], Status> {
        let mut challenges = self.challenges.lock().unwrap();
        let now = Instant::now();
        challenges.retain(|_, until| *until > now);
        if challenges.len() >= 32 {
            return Err(Status::TOO_MANY_REQUESTS);
        }
        let mut nonce = [0; CHALLENGE];
        aws_lc_rs::rand::fill(&mut nonce).map_err(|_| Status::INTERNAL_SERVER_ERROR)?;
        challenges.insert(nonce, now + Duration::from_secs(15));
        Ok(nonce)
    }

    fn authenticate<'a>(
        &self,
        bridge: &Bridge,
        op: u8,
        body: &'a [u8],
    ) -> Result<&'a [u8], Status> {
        if body.len() < CHALLENGE + SIG {
            return Err(Status::BAD_REQUEST);
        }
        let (nonce, rest) = body.split_at(CHALLENGE);
        let (sig, payload) = rest.split_at(SIG);
        let until = self
            .challenges
            .lock()
            .unwrap()
            .remove(nonce)
            .ok_or(Status::FORBIDDEN)?;
        if until <= Instant::now() {
            return Err(Status::FORBIDDEN);
        }
        let message = [
            PROOF,
            self.origin.as_bytes(),
            &[0],
            &bridge.client,
            nonce,
            &[op],
            payload,
        ]
        .concat();
        UnparsedPublicKey::new(&ML_DSA_65, &bridge.hub)
            .verify(&message, sig)
            .map_err(|_| Status::FORBIDDEN)?;
        Ok(payload)
    }
}

pub(super) async fn dispatch(bridge: &Bridge, req: Request) -> Result<Response, Status> {
    let hub = bridge.discovery.as_ref().ok_or(Status::NOT_FOUND)?;
    let op = match req.uri().path_and_query().map(|p| p.as_str()) {
        Some("/v1/hub/challenge") => 0,
        Some("/v1/hub/poll") => 1,
        Some("/v1/hub/publish") => 2,
        _ => return Err(Status::NOT_FOUND),
    };
    let h = req.headers();
    if req.method() != Method::POST
        || [COOKIE, AUTHORIZATION, ORIGIN, CONTENT_ENCODING]
            .iter()
            .any(|k| h.contains_key(k))
        || !single(h, CONTENT_TYPE).is_some_and(|v| v == "application/octet-stream")
    {
        return Err(Status::BAD_REQUEST);
    }
    let _slot = hub
        .slots
        .try_acquire()
        .map_err(|_| Status::TOO_MANY_REQUESTS)?;
    {
        let mut next = hub.budget.lock().unwrap();
        let now = Instant::now();
        let reserved = now.max(*next) + Duration::from_millis(125);
        if reserved > now + Duration::from_secs(2) {
            return Err(Status::TOO_MANY_REQUESTS);
        }
        *next = reserved;
    }
    let limit = match op {
        0 => 0,
        1 => CHALLENGE + SIG + 8,
        _ => CHALLENGE + SIG + MAX,
    };
    let body = timeout(Duration::from_secs(2), to_bytes(req.into_body(), limit))
        .await
        .map_err(|_| Status::REQUEST_TIMEOUT)?
        .map_err(|_| Status::PAYLOAD_TOO_LARGE)?;
    if op == 0 {
        if !body.is_empty() {
            return Err(Status::BAD_REQUEST);
        }
        return Ok(hub.issue()?.to_vec().into_response());
    }
    let payload = hub.authenticate(bridge, op, &body)?;
    if op == 1 {
        let floor = u64::from_be_bytes(payload.try_into().map_err(|_| Status::BAD_REQUEST)?);
        let read = hub.poll(floor, || {
            mailbox(bridge, &bridge.client, &ZERO, &[], Some(floor))
        });
        return match timeout(Duration::from_secs(15), read).await {
            Ok(Ok(Some(record))) => Ok(record.into_response()),
            Ok(Ok(None)) | Err(_) => Ok(Status::NO_CONTENT.into_response()),
            Ok(Err(_)) => Err(Status::BAD_GATEWAY),
        };
    }
    let selector = payload.get(HEAD - 32..HEAD).ok_or(Status::BAD_REQUEST)?;
    if selector == ZERO {
        return Err(Status::BAD_REQUEST);
    }
    verify(&bridge.hub, selector, payload)?;
    let write = mailbox(bridge, &bridge.hub, selector, payload, None);
    match timeout(Duration::from_secs(9), write).await {
        Ok(Ok(None)) => Ok(Status::NO_CONTENT.into_response()),
        Err(_) => Err(Status::GATEWAY_TIMEOUT),
        _ => Err(Status::BAD_GATEWAY),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::signature::{KeyPair, ML_DSA_65_SIGNING, PqdsaKeyPair};
    use axum::body::Body;

    const ORIGIN_URL: &str = "https://box.example:9445";

    fn bridge() -> (Bridge, PqdsaKeyPair) {
        let key = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &[1; 32]).unwrap();
        let bridge = Bridge {
            helper: PathBuf::new(),
            port: 7509,
            client: [7; 1952],
            hub: key.public_key().as_ref().try_into().unwrap(),
            bearer: "Bearer test".into(),
            origin: None,
            slots: Semaphore::new(2),
            budget: Mutex::new(Instant::now()),
            discovery: Some(Discovery::new(ORIGIN_URL.into())),
        };
        (bridge, key)
    }

    #[test]
    fn canonical_dns_and_single_use_hub_proofs() {
        assert!(valid_origin(ORIGIN_URL));
        for bad in [
            "https://box.example:443",
            "https://box.example:0",
            "https://box.example:044",
            "https://127.0.0.1",
            "https://Box.example",
            "https://box.example/",
            "https://user@box.example",
        ] {
            assert!(!valid_origin(bad));
        }
        let (bridge, key) = bridge();
        let d = bridge.discovery.as_ref().unwrap();
        let payload = 2u64.to_be_bytes();
        for case in 0..7 {
            let nonce = d.issue().unwrap();
            let mut body = nonce.to_vec();
            let origin = if case == 1 {
                "https://other.example"
            } else {
                ORIGIN_URL
            };
            let client = if case == 2 {
                &[8; 1952]
            } else {
                &bridge.client
            };
            let msg = [
                PROOF,
                origin.as_bytes(),
                &[0],
                client,
                &nonce,
                &[1],
                &payload,
            ]
            .concat();
            let mut sig = vec![0; SIG];
            key.sign(&msg, &mut sig).unwrap();
            body.extend(sig);
            body.extend(payload);
            match case {
                3 => body[CHALLENGE] ^= 1,
                4 => *body.last_mut().unwrap() ^= 1,
                5 => {
                    d.challenges.lock().unwrap().insert(nonce, Instant::now());
                }
                _ => {}
            }
            let result = d.authenticate(&bridge, if case == 6 { 2 } else { 1 }, &body);
            if case == 0 {
                assert_eq!(result.unwrap(), payload);
            } else {
                assert_eq!(result, Err(Status::FORBIDDEN));
            }
            assert_eq!(d.authenticate(&bridge, 1, &body), Err(Status::FORBIDDEN));
        }
        for _ in 0..32 {
            d.issue().unwrap();
        }
        assert_eq!(d.issue(), Err(Status::TOO_MANY_REQUESTS));
    }

    #[tokio::test]
    async fn confirmed_offer_refreshes_a_waiting_poll_only_once() {
        let (bridge, _) = bridge();
        let d = bridge.discovery.as_ref().unwrap();
        let active = Arc::new(());
        let mut reads = 0;
        let poll = d.poll(4, || {
            reads += 1;
            let n = reads;
            assert_eq!(Arc::strong_count(&active), 1);
            let guard = active.clone();
            async move {
                let _guard = guard;
                d.confirmed_offer(4 + n);
                if n == 1 {
                    std::future::pending::<()>().await;
                }
                tokio::task::yield_now().await;
                Ok(Some(vec![7]))
            }
        });
        assert_eq!(
            timeout(Duration::from_secs(1), poll)
                .await
                .unwrap()
                .unwrap(),
            Some(vec![7])
        );
        assert_eq!(reads, 2);
        assert_eq!(Arc::strong_count(&active), 1);
    }

    #[tokio::test]
    async fn ignore_prior_duplicate_stale_and_other_pair_notifications() {
        let d = Discovery::new(ORIGIN_URL.into());
        let other = Discovery::new(ORIGIN_URL.into());
        d.confirmed_offer(3);
        for floor in [1, 4] {
            let mut reads = 0;
            let result = d
                .poll(floor, || {
                    reads += 1;
                    async {
                        other.confirmed_offer(floor + 10);
                        d.confirmed_offer(2);
                        d.confirmed_offer(3);
                        d.confirmed_offer(floor);
                        tokio::task::yield_now().await;
                        Ok(None)
                    }
                })
                .await;
            assert!(result.unwrap().is_none());
            assert_eq!(reads, 1);
        }
    }

    #[tokio::test]
    async fn ready_helper_error_wins_over_a_racing_notification() {
        let d = Discovery::new(ORIGIN_URL.into());
        let mut reads = 0;
        let result = d
            .poll(0, || {
                reads += 1;
                d.confirmed_offer(1);
                std::future::ready(Err(io::Error::other("invalid output")))
            })
            .await;
        assert!(result.is_err());
        assert_eq!(reads, 1);
    }

    #[tokio::test]
    async fn refused_or_unconfirmed_offer_cannot_wake_a_poll() {
        let (mut bridge, _) = bridge();
        let client = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &[2; 32]).unwrap();
        bridge.client = client.public_key().as_ref().try_into().unwrap();
        let mut record = vec![0; HEAD + 28 + SIG];
        record[..DOMAIN.len()].copy_from_slice(DOMAIN);
        record[DOMAIN.len() + 7] = 1;
        let (message, sig) = record.split_at_mut(HEAD + 28);
        client.sign(message, sig).unwrap();
        let mut corrupt = record.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        let updates = bridge.discovery.as_ref().unwrap().confirmed.subscribe();
        // The valid request reaches a deliberately absent helper.
        for (auth, body, expected) in [
            ("Bearer other", record.clone(), Status::UNAUTHORIZED),
            ("Bearer test", corrupt, Status::FORBIDDEN),
            ("Bearer test", record, Status::BAD_GATEWAY),
        ] {
            let req = Request::post("/v1/offer")
                .header(CONTENT_TYPE, "application/octet-stream")
                .header(AUTHORIZATION, auth)
                .body(Body::from(body))
                .unwrap();
            assert_eq!(
                crate::dispatch(&bridge, req, false).await.unwrap_err(),
                expected
            );
            assert!(!updates.has_changed().unwrap());
        }
    }

    #[tokio::test]
    async fn hub_access_is_opt_in_and_separate_from_browser_and_phone() {
        let (mut bridge, _) = bridge();
        let req =
            || Request::post("/v1/hub/challenge").header(CONTENT_TYPE, "application/octet-stream");
        for header in [AUTHORIZATION, ORIGIN, COOKIE, CONTENT_ENCODING] {
            let request = req()
                .header(header, "Bearer test")
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                dispatch(&bridge, request).await.unwrap_err(),
                Status::BAD_REQUEST
            );
        }
        let request = || req().body(Body::empty()).unwrap();
        assert_eq!(
            dispatch(&bridge, request()).await.unwrap().status(),
            Status::OK
        );
        bridge.discovery = None;
        assert_eq!(
            dispatch(&bridge, request()).await.unwrap_err(),
            Status::NOT_FOUND
        );
    }
}
