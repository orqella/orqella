# Lightweight mailbox v1 — client contract

One optional, operator-selected **HTTPS origin**. Provision a separate bearer
per client/hub pair over a trusted channel. The bridge pins the client's
offer verification key and the hub's answer verification key (raw ML-DSA-65,
1,952 bytes each). No keys or port in a signaling request. The hub keeps using its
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

## One-time phone setup

Run `oq-mailbox init PAIR_DIR` inside a trusted private parent directory on
a local filesystem. This exclusively creates a 0700 directory and writes
a random 32-byte setup credential as 64 hex characters in `owner` (0600).
It never prints the credential. On failure, check for a partial directory
and use a new name. Never share the directory between devices.

`oq-mailbox LISTEN_PORT NODE_PORT PAIR_DIR --invite` explicitly enables
native setup for an unused directory containing only `owner` (same format
and permissions as `token`). Normal mode has no enrollment routes. The
hub CLI gets a private copy of `owner`. It can use it directly or stage it
once in the local daemon for the Settings workflow. The dashboard cannot
supply a credential file path or change the staged origin. Both workflows
use this same wire protocol. The operator must allow five extra
exact paths during enrollment. No CORS, Origin, cookies, compression,
automatic retries or redirects. Use the above POST headers and TLS 1.3
with X25519MLKEM768. Successful writes and empty polls return 204; data
returns 200 with `application/octet-stream`. Poll at one-second intervals.
Bound each request to eight seconds and 16,384 bytes. The setup handler
admits four concurrent bodies, burst 16, replenished at eight per second.

The QR encodes `OQ1 ORIGIN EXPIRES SECRET` as ASCII, single spaces, no
newline. ORIGIN is an exact canonical HTTPS DNS origin. EXPIRES is decimal
Unix seconds, at most 300 seconds ahead. SECRET is a fresh 32-byte AES key
in lowercase hex. `phone` is lowercase hex SHA-256 of the entire QR string.
`seal(key, aad, data)` is AES-256-GCM with a fresh random 12-byte nonce
prepended and 16-byte tag appended. AAD strings use ASCII.

| Path under `/v1/pair/` | Bearer | Body and behavior |
| --- | --- | --- |
| `begin` | owner | 64 ASCII bytes of `phone`. Create `started` exclusively, start a monotonic 300-second deadline. |
| `request` | phone | One `seal(SECRET, "request:" + phone, R)` where R is the raw 1,952-byte device ML-DSA-65 key followed by a fresh 1,184-byte ML-KEM-768 encapsulation key. |
| `read` | owner | Empty. Poll for the encrypted request. |
| `finish` | owner | Once after explicit approval: 64 ASCII bytes of the new independent signaling bearer, raw device and hub verification keys in that order, then the encrypted response below. Pin both keys, activate signaling and close owner access. |
| `receive` | phone | Empty. Poll for the encrypted response; take it once and close phone access. A lost reply requires fresh setup. |

Compare lowercase hex SHA-256 of R on both devices **before** approving.
The hub encapsulates to the phone's ML-KEM key, obtaining ciphertext C
(1,088 bytes) and shared secret K. Let A be `approval:` + phone + `:` +
the compared request digest. The response is
`seal(SECRET, A, C || seal(K, A, bearer || approval))`, where `||` means
concatenation. The canonical Core approval has the invitation's expiry or
earlier. Compare its lowercase hex SHA-256 before first login. The bearer
is the same 64 ASCII bytes as the prefix of `finish`. The operator sees the
two public signing keys and bearer during provisioning. The QR key, K,
plaintext approval and device private keys stay with the endpoints.

Only the signaling files persist beyond setup, along with `started` and
the operator-supplied `owner` file. Retire the setup credential, remove
the five setup routes from the proxy and restart in normal mode when
needed. Failures can leave partial files or a live hub grant. See the
[hub recovery steps](../../docs/PRIVATE_ROUTES.md#invite-a-phone-by-qr-linux-hub-preview).

## Stop and retire a mailbox

Stop forwarding the public paths, then run `oq-mailbox retire PAIR_DIR`.
This works with invitation directories and manually exported pairs. It
creates a durable `retired` marker, leaves existing files intact and waits
up to two seconds for the local directory lock. This version takes an
exclusive lock for the life of the adapter. It checks the directory identity,
permissions and marker every 250 ms and stops if any check fails. Both
startup modes reject a retired directory. Use a local filesystem with
directory locking, and stop older versions manually before upgrading;
they do not honor the lock or marker. Never move a running directory or
remove the marker. Retrying retirement after a timeout is safe.

Retirement cannot retract a published record or stop a connected session.
Revoke the pairing on the hub to end access. Keep the old directory private
until disposing of its credential files and backups. Use a fresh directory
and credentials for a replacement. A separate operator must retire any
other copies of the mailbox.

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
