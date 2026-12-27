# Lightweight mailbox v1 — client contract

One optional, operator-selected **HTTPS origin**. Provision a separate bearer
per client/hub pair over a trusted channel. The bridge pins the client's
offer verification key and the hub's answer verification key (raw ML-DSA-65,
1,952 bytes each). No keys or port in a request. The hub keeps using its
own local node. This interface only serves the initiating side.

Both operations are POST, no query or trailing slash. Send exactly:

```
Authorization: Bearer <64 lowercase hex characters encoding 32 random bytes>
Content-Type: application/octet-stream
```

* `/v1/offer` — body = one **raw signed, sealed register v2 record** from
  `signal::seal`, zero selector, positive sequence, max 16,384 bytes.
  **204** empty = helper acknowledged publication. No delivery guarantee.
* `/v1/answer` — body = **32 raw bytes** of SHA-256(attempt nonce), nonzero.
  **200** `application/octet-stream` = one raw signed, sealed v2 record from
  the pinned hub for this selector, max 16,384 bytes. **204** empty = no
  answer yet. Short poll with up to 3 s server wait. A matching explicit
  `NotFound` and an elapsed poll both return 204. A helper failure returns
  **502**; older helpers can also return this for a miss. Retry *reads only*
  with 250 ms → 500 ms → 1 s capped backoff,
  within the existing negotiation deadline; allow 5 s per read, 12 s per
  offer. No OQR2 magic, port, length prefix, JSON or base64 on HTTP.

Reject unexpected status, invalid length or content type. 400 malformed,
401 bad bearer, 403 disallowed browser origin or invalid offer signature,
404/405 unknown operation, 413 too large, 415 wrong content type, 429
busy/rate limited, 502/504 upstream failure/timeout. Never retry an
ambiguous publication automatically. A failed request can still have
published. Start a fresh negotiation with a new nonce and counter if needed.

Clients MUST still authenticate, decrypt and validate direction, sequence,
nonce, expiry and certificate per Core `signal::open`. Treat the bridge as
untrusted for session security. Do not send enrollment files, seeds, link
secret, plaintext SDP, cookies or application data. Use certificate validation,
no redirects, no credentials from ambient storage, no caching or logging.
Browser: configure the exact HTTPS frontend Origin for CORS; preflight
OPTIONS requires no bearer. Native: omit Origin. HTTP loopback is for
isolated tests and the private proxy hop only.

Integration launch (Linux): `oq-mailbox LISTEN_PORT NODE_PORT PAIR_DIR [WEB_ORIGIN]`.
`LISTEN_PORT=0` selects a free loopback port; stdout prints
`listening 127.0.0.1:<port>`. Place trusted `orqella-freenet` next to the
bridge. `PAIR_DIR` (0700) contains `token` (0600, 64 lowercase hex characters,
optional final LF), `client.pub` and `hub.pub` (raw bytes). One process per
pair. Omit WEB_ORIGIN to disable browser origins, or supply for example
`https://client.example` (no trailing slash).

## Operator boundary

Keep both executables, the loopback ports and configuration under a trusted
account. Allow only the two exact paths through a trusted TLS reverse proxy.
Validate the hostname, preserve method, path, Origin, preflight headers,
Authorization, content type and raw bytes. Strip cookies. Disable retries,
redirects, compression, caching and sensitive request logging. Bound headers,
body size, connection counts and duration. Do not expose the node API or
daemon. The adapter allows two concurrent operations per process and a
burst of twelve replenished at four per second; enforce network limits at
the proxy too. Only one client and hub key pair is allowed per process.

The operator can correlate key identities, selectors, addresses, timestamps
and traffic volume, deny access and retain sealed records. The bearer controls
use of this adapter. It confers no approval or dashboard authority. Retire the
process and its credentials when a device is revoked or replaced.
