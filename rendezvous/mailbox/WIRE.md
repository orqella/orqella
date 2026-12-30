# Lightweight mailbox v1 — client contract

One optional, operator-selected **HTTPS origin**. Provision a separate bearer
per client/hub pair over a trusted channel. The bridge pins the client's
offer verification key and the hub's answer verification key (raw ML-DSA-65,
1,952 bytes each). No keys or port in a signaling request. The hub uses its
own local node by default. The optional hub interface has separate authorization.

Both operations are POST, no query or trailing slash. Send exactly:

```
Authorization: Bearer <64 lowercase hex characters encoding 32 random bytes>
Content-Type: application/octet-stream
```

* `/v1/offer` — body = one **raw signed, sealed register v2 record** from
  `signal::seal`, zero selector, positive sequence, max 16,384 bytes.
  **204** empty = helper acknowledged publication. No delivery guarantee.
  An unencoded **504** leaves delivery uncertain. A client may ignore
  its body and poll `/v1/answer` for the original attempt only, for up
  to 15 seconds within the negotiation deadline. Never resend the offer.
  Only a fully verified answer permits negotiation to continue.
* `/v1/answer` — body = **32 raw bytes** of SHA-256(attempt nonce), nonzero.
  **200** `application/octet-stream` = one raw signed, sealed v2 record from
  the pinned hub for this selector, max 16,384 bytes. **204** empty = no
  answer yet. This adapter waits up to 1.5 s on the helper, leaving
  3.5 s of the client's five-second budget for connection setup and
  transfer. Older adapters may wait up to 3 s. A matching explicit
  `NotFound` and an elapsed poll both return 204. A helper failure returns
  **502**. Stop on 502. Upgrade older helpers that also returned this for
  a miss before updating clients. Repeat *reads only* after 204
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
Native clients require TLS 1.3 with X25519MLKEM768. Serve uncompressed
responses with a single Content-Type on data, including through proxies.
Browsers use their platform TLS stack.
Browser: configure the exact HTTPS frontend Origin for CORS; preflight
OPTIONS requires no bearer. Native: omit Origin. HTTP loopback is for
isolated tests and the private proxy hop only.

Integration launch (Linux): `oq-mailbox LISTEN_PORT NODE_PORT PAIR_DIR [WEB_ORIGIN] [--hub-origin HTTPS_ORIGIN [--offer-reader SECOND_NODE_PORT]]`.
`LISTEN_PORT=0` selects a free loopback port; stdout prints
`listening 127.0.0.1:<port>`. Place trusted `orqella-freenet` next to the
bridge. `PAIR_DIR` (0700) contains `token` (0600, 64 lowercase hex characters,
optional final LF), `client.pub` and `hub.pub` (raw bytes). One process per
pair. Omit WEB_ORIGIN to disable browser origins, or supply for example
`https://client.example` (no trailing slash).

## Optional HTTPS discovery for the hub

Append `--hub-origin https://mail.example` to enable three additional
paths. Use the exact externally visible lowercase DNS origin, excluding
default port 443 and any path. This is independent of the browser CORS
origin. In `--invite` mode these paths start working only after `finish`
installs the pins. Include the same `--hub-origin` on each subsequent start.
Require the proxy to verify the incoming hostname, support TLS 1.3 with
X25519MLKEM768, accept up to 19,725 bytes and allow 20 seconds per request.
Disable redirects and retries at every layer. Never expose a general node API.

**Optional second offer reader (experimental).** If a local node repeatedly
serves an old offer, an operator running two independent nodes on the same
overlay may append `--offer-reader SECOND_NODE_PORT` after `--hub-origin
HTTPS_ORIGIN`. Supply a distinct, nonzero, canonical decimal loopback API
port on each start, including `--invite` when used. The operator must
control both nodes. This shares the client's public register identifier
and polling activity with another node and can double the number of live
subscription helpers per poll. A failed second helper can fail the poll.
Omit the option to keep one node. This setting is local to the process;
no peer or HTTP request can choose a port.

Only an authenticated `/v1/hub/poll` can start this extra subscription.
It starts once after two seconds pending or immediately on an explicit
primary miss. Both readers use the same pinned key, zero selector,
sequence floor and shared 15-second deadline. A miss leaves the other
read active. The first verified record above the floor finishes the poll;
this is not a freshness quorum. An observed error (including an invalid
record) returns 502. Outstanding helpers are cancelled when the poll ends.
All publications and phone answer reads still use `NODE_PORT` only.
No new listener, service, enrollment step or credential is required.

After restarting the hub-side node, check the two directions separately.
The client may receive 204 for a new offer while that node keeps returning
the old record. Two reciprocal connection lists do not rule this out.
With a second reader enabled, a successful exchange can also leave the
primary's copy stale. Before removing the extra reader, test repeated
fresh logins on a disposable pair using only the primary. Include a
pair used before the restart: a new register can miss this failure.
Keep the existing sequence floors, credentials and grants intact.

If a poll returns 200 but `/v1/hub/publish` times out, check the primary
node's path to its neighbors. A second reader can deliver the offer even
when the primary has lost its only connection. Both endpoints can still
report a peer through `wait-peer`. Use `orqella-freenet check-ring PORT`
on the local node to compare transport and ring entries after a restart.
Even a match on both nodes cannot confirm a publication. Compare local
connection views where you control both nodes. A missing answer on another node leaves the
original publication uncertain. Never replay the answer through either
node. Restore connectivity and use a new negotiation.

All requests: POST, `Content-Type: application/octet-stream`, exact path
without query. No Authorization, Cookie, Origin or Content-Encoding. Data
responses use 200 with the same content type. Empty success uses 204.

1. `/v1/hub/challenge`: empty body. Returns 32 random bytes N, valid for
   15 seconds on this adapter instance. At most 32 challenges outstanding.
2. `/v1/hub/poll`: body `N || signature || payload`. Payload is the
   hub's persisted u64 offer sequence floor in big-endian order. Return
   the first pinned, signed zero-selector client register above this floor,
   or 204 for an explicit miss or elapsed 15-second poll. Helper errors
   return 502. Core still authenticates, decrypts, checks expiry and advances
   its floor durably before responding. If this same adapter acknowledges
   a newer signed offer while the poll is waiting, it can replace the
   waiting subscription with one fresh GET under the original deadline.
   The adapter tracks only the highest acknowledged sequence in memory
   for this hint. The GET still needs a pinned, signed record above the
   hub's floor. No offer or answer is republished. Separate operators
   and local hub subscriptions receive no such hint.
3. `/v1/hub/publish`: same framing with a **fresh** challenge. Payload is
   a complete sealed register v2 answer signed by the pinned hub key, with
   positive sequence and nonzero selector. Return 204 on acknowledgement,
   502 on helper failure or 504 on nine-second timeout. **Never retry**.
   After an unencoded 504 on this final operation only, the hub may wait
   up to 15 seconds for the original client's nonce-bound mutual proof
   on the existing WebRTC channel. Ignore the response body and require
   a current offer and valid grant. The 504 itself confirms nothing.

The 3,309-byte ML-DSA-65 signature uses the paired hub signing key over
the concatenation below. `00` and `op` denote individual bytes.

```
ASCII("orqella/mailbox-hub/1") || 00 || ASCII(HTTPS_ORIGIN) || 00 ||
client.pub || N || op || payload
```

`op` is 1 for poll or 2 for publish. The adapter consumes N before
verifying the signature. Invalid or expired proofs return 403. No bearer
is accepted for these operations. The hub pool permits three concurrent
requests, burst 16 replenished at eight per second, with a two-second
body timeout. Rate-limit challenges at the proxy. This operator can observe
the hub address and polling schedule and can deny discovery to a pair.

## Prepare one phone offline

For a dedicated Linux operator with one native phone, the reviewed
`operator-review` folder includes `prepare-phone`. Verify both operator
and optional relay builds separately. Run as an unprivileged operator
inside a trusted, owned 0700 directory outside backups:

```sh
bash /path/to/operator-review/prepare-phone phone1 mail.example \
  --https-discovery --relay /path/to/relay-build/oq-relay
```

Use the actual DNS name, without `https://` or a port. This template
assumes HTTPS on 9445 and an adapter on loopback port 9450. Choose a
new name for every attempt. Omit `--https-discovery` if the hub runs
its own node. Omit `--relay` to prepare only the mailbox. For separate
operators, different ports or browser access, use the manual steps below.

The script creates `phone1/mailbox` and, if requested, `phone1/relay`.
It uses the services' own initializers. It never prints the credentials,
starts a process listening on the network or changes the system proxy.
Use the relay's separate instructions to serve it and deliver its two
role passwords. Relay authorization expires 24 hours after preparation.

Review **both** `invite.conf` and `active.conf` using the [nginx checklist](#example-one-nginx-listener).
They remain on loopback until you explicitly set a listener and certificate.
Use only one include at a time. Follow the printed commands with your local
node port and reviewed binaries. Replace `invite.conf` with `active.conf`
once the phone has received and verified the approval. Switching earlier
blocks the one-time `receive` request. If login fails **after** verified
approval, first [check for a saved pairing](../../docs/PRIVATE_ROUTES.md#if-the-first-login-fails).
Keep the active mailbox for a verified saved pairing. For incomplete
setup or an abandoned grant, check for a partial directory, retire
initialized services and start fresh. Retire a relay
with `oq-relay retire phone1/relay` and the mailbox with
`oq-mailbox retire phone1/mailbox`. Revoke the grant separately on the hub.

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
account. Allow only the two client paths plus any explicitly enabled hub
and temporary enrollment paths through a trusted TLS reverse proxy.
Validate the hostname, preserve method, path, Origin, preflight headers,
Authorization, content type and raw bytes. Reject requests with cookies.
The adapter also rejects them, including on browser preflights. Disable retries,
redirects, compression, caching and sensitive request logging. Bound headers,
body size, connection counts and duration. Do not expose the node API or
daemon. The client interface allows two concurrent operations per process and a
burst of twelve replenished at four per second; enforce network limits at
the proxy too. Only one client and hub key pair is allowed per process.

Use [Core's credential-free checks](../../docs/PRIVATE_ROUTES.md#check-mailbox-forwarding-before-sharing-credentials)
to check TLS and forwarding. Preserve `Cache-Control: no-store`, including on
errors. Browser checks expect the adapter's exact CORS headers and status
codes. The hub check takes one challenge slot until expiry.

### Example: one nginx listener

`nginx.conf.example` beside this file is an `http {}` include for a
**dedicated** nginx instance, one address/port and one pair. It listens
only on loopback as supplied. It requires the SSL, connection limit and
request limit modules and a TLS library supporting `X25519MLKEM768`.
Use a maintained build. The example requires that group for browsers too.
An incompatible browser will fail the handshake.

1. Keep the node API, helper and adapter private. Use `127.0.0.1:9450`
   for the adapter or change `proxy_pass` to its exact loopback port.
   Forward only to a trusted local process. Do not share the host with
   untrusted local users who could claim a stopped adapter's port.
2. Review both `listen` directives, `server_name`, `$http_host` comparison,
   certificate chain and private key locations. Use the canonical DNS name;
   omit `:443` from the Host comparison on the standard HTTPS port.
   Keep the TLS policy on **both** servers: group negotiation can use the
   default server's configuration before selecting the named server.
   Keep the rejecting default server and do not add other virtual hosts.
3. The default map enables only client POSTs and preflights. Uncomment
   the hub line only for `--hub-origin`, and the setup line only while
   running `--invite`. Remove the setup line after enrollment. The adapter
   owns CORS; do not add a second policy. Keep the original raw URI check.
4. Check the complete configuration with `nginx -t` in the isolated
   instance. Test the intended listener modes with `private check-mailbox`
   and verify a fresh login. Avoid shared proxy defaults, body capture,
   request tracing, redirects, retries and extra TLS termination. The sample
   disables request and error logs for both servers; monitor process health
   and aggregate status separately. Rate and concurrency limits are per
   source IP; account for shared NAT. The read and write timeouts bound
   inactivity, so also bound overall connection lifetimes and resources
   at the deployment boundary.

The example does not install a service, configure DNS, obtain certificates
or expose any ports automatically. Keep reviewed copies separate from the
build output. Never put real keys or pair files in a source tree.

The operator can correlate key identities, selectors, addresses, timestamps
and traffic volume, deny access and retain sealed records. The bearer controls
use of this adapter. It confers no approval or dashboard authority. Retire the
process and its credentials when a device is revoked or replaced.
