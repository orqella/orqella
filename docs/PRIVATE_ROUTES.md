# Private routes: Freenet rendezvous and WebRTC

This opt-in source build lets an explicitly approved Linux client open an
Orqella dashboard in a local browser. It requires a reachable Freenet overlay
and a direct UDP path or a working TURN configuration. It has
no Orqella-operated service, Iroh dependency, account or default ICE provider.
Running nodes and relaying traffic can still cost bandwidth and money.

**A private approval grants full dashboard access outside Tailscale ACLs.**
Only approve devices you trust with that authority. The existing local,
Tailscale, direct and fleet paths keep their existing authorization rules.
This build adds a CLI browser gateway and owner controls. An optional Linux
Desktop picker can launch it. Hosted Connect keeps its existing transport.
Separate Mobile and standalone browser previews can use a restricted
mailbox for signaling. They need their own builds and explicit enrollment.

## Build and prepare both machines

Use an isolated test installation. The tested combination is Linux x86-64,
Rust 1.100.1 with `rust-src` and `wasm32-unknown-unknown`, the pinned `web` submodule,
Freenet Core 1.0.0 and Chromium. From the Core root:

```sh
export RUSTUP_TOOLCHAIN=1.100.1
bash rendezvous/build-local debug
target/debug/orqella private --help
```

Keep the toolchain override for the checks below. The repository normally
selects rolling stable. Installing the pinned compiler as the default alone
does not override that selection. Omitting `rust-src` changes embedded paths.
The script checks the contract digest, builds `orqella-freenet` and builds
Core with `--features private-route`. Keep the executables together in a
trusted directory. The debug build reads assets from the checkout. `release`
is the optimized build option. See the [adapter protocol and distribution
notes](../rendezvous/README.md) before sharing builds. A normal Core build
does not start the adapter or serve the enrollment endpoint.

When upgrading the preview, update the Freenet helpers on both ends of
discovery together. The [new contract build](../rendezvous/README.md)
removes machine-specific paths and changes mailbox addresses. Old helpers
cannot discover new ones. Keep saved pairings and their sequence counters.

### Check compatibility before sharing a build

The [Linux compatibility check](../tests/private/check) uses the Core
checkout, its exact Shell gitlink, and the Mobile and website revisions in
[`clients.json`](../tests/private/clients.json). These pins are independent
of the clients' production platform and release workflows. Use clean client
checkouts, Rust and the WASM target above, Go 1.27.5, Node 22 or newer,
`jq`, OpenSSL, Playwright 1.64.1 and Chromium. On a disposable Linux test host:

```sh
PLAYWRIGHT_MODULE=/absolute/path/to/node_modules/playwright/index.mjs \
CHROMIUM_PATH=/absolute/path/to/chromium \
  bash tests/private/check /path/to/mobile /path/to/orqella.io
```

Mobile and the website are private repositories. The public pull request
workflow runs `bash tests/private/check --public-only` with Core and its
pinned Dashboard. Never give a public PR access to private checkouts.
Before release, run the full command above in a trusted environment with
reviewed code and record all four revisions with the result.

The full check builds and tests the helper, contract, mailbox, relay, daemon and browser
client. It verifies the contract digest and native notices. A disposable
owner approves the browser through Settings. The test checks failed
publication, a failed answer poll without retry, explicit login after reload, direct WebRTC authentication,
mailbox replacement, explicit reconnect, restore before and after revocation,
login after a hub restart,
temporary dashboard selection, recovery, retirement, revocation and forget.
HTTPS fronts bind loopback. The test
uses a file register in place of Freenet; it needs a usable local network
interface for ICE. Run separate real-overlay, relay and physical-device
tests before release. The [workflow](../.github/workflows/private.yml)
also checks the Linux Desktop picker and validates the private settings
schema against a disposable feature build. To repeat the latter with
Python `jsonschema==4.25.1` available after the compatibility check:

```sh
ORQELLA_TEST_DAEMON="$PWD/target/debug/orqella" \
  node --test shell-kit/conformance/check-http.mjs
```

The workflow uses throwaway keys to exercise signature verification and
the operator packaging rehearsal. It has no production signing credentials
and cannot deploy. The separate sharing lab exercises signed module mirrors
and encrypted task lists with disposable identities. Enrolling a device
does not join a room or trust a module publisher. See `docs/LICENSING.md`
and `docs/SHARING_LAB.md` in the Core checkout.

Optionally set `OQ_TEST_NGINX` to an absolute path to a trusted nginx
executable to run the browser test through the sample mailbox proxy.
Run as a non-root user with Node, Chromium and nginx builds supporting
X25519MLKEM768. This mode uses temporary certificates, loopback ports and
a private nginx prefix. It checks that the default listener rejects
classical-only TLS and unknown server names before starting a login.

### Configure the test installations

Use separate `ORQELLA_HOME` directories for test installations. By default,
start a local Freenet node on each Linux machine on the same overlay; restrict the native WebSocket
API to loopback. The default port is 7509. Either endpoint can instead
choose HTTPS discovery independently. Only the operator then needs a node
and helper for that endpoint. The helper never starts a node or joins a
network on your behalf. Start the hub with `orqella serve` and leave
the dashboard enabled. The client only needs the `private` command.

If you start network nodes on demand, check each local node before the
first login. Run `orqella-freenet wait-peer 7509 </dev/null` with the
configured port and check for exit status 0. A node can open its loopback
port before it joins the overlay. This optional check waits up to 25
seconds for a peer and sends no offers. Success means the local node
lists at least one peer. Its neighbor may already have dropped the
connection. Skip this check on endpoints using HTTPS discovery.

After a restart, the node may list a transport connection before it
has a corresponding entry in the routing ring. On a network node,
`orqella-freenet check-ring 7509 </dev/null` checks once for a neighbor
with the same ID and address in both local views. Use your configured
loopback port. Exit 0 means a match, 2 means no match and 1 means the
check failed. It takes up to two seconds and prints no peer information.
If the only neighbor is missing from the ring, give the node time to
rejoin and repeat the read-only check. Keep its data and keys intact.
This optional [diagnostic](../rendezvous/README.md#adapter-protocol)
does not test delivery or start a login.

If offers stop arriving or answer writes time out, check the discovery
nodes before changing ICE settings. On a private overlay where you
operate both ends of a link, compare their connection lists locally.
For a node with only one route through a gateway, check that the gateway
still lists that node too. Restore a working path in both directions
before starting a fresh login. Never forward the node API, publish
peer lists, or resend a write whose result is unknown.

Even with several connected peers, a node can choose the same unresponsive
gateway for a full record after a probe times out. A reply that no holder
was found can also reflect a timeout farther along the route. Check the
offer and answer paths separately. A write acknowledgment alone cannot
confirm that the other endpoint received the new record. Keep a working
session open while investigating discovery.

After a gateway restart, a private network can show stale connections
even when the gateway kept its identity. If you operate the whole network,
pause new logins and let pending negotiations finish or expire. Compare
both connection lists again. If the gateway still has no neighbors while
the dependent nodes list it, check reachability and the configured gateway
identity first. In a maintenance window you can restart the affected
Freenet nodes with their existing data directories and keys. Leave
Orqella pairings and mailbox credentials in place. Confirm that each link
appears at both ends on successive checks before starting a fresh login.
On a shared network, coordinate with the node operators. An established
WebRTC session can continue while discovery is unavailable.

A restarted node can still serve an older offer even when both connection
lists agree. Check delivery with a fresh login from a disposable test
pairing. Leave working sessions connected. If the client sees an offer
acknowledgment but the hub keeps getting empty polls, check the hub's
discovery node. Do not reset the pairing, lower its sequence floor or
repeat the offer. For HTTPS hub discovery, operators who already control
another node on the same overlay can evaluate the
[second offer reader](../rendezvous/mailbox/WIRE.md#optional-https-discovery-for-the-hub).
It can supply a newer signed offer while the primary still serves an
old one. The primary must still be able to publish the answer.

Optional `<config_dir>/private-network.json` (portable: `config/`):

```json
{
  "port": 7509,
  "ice_servers": [],
  "relay_only": false
}
```

Without ICE servers only directly reachable candidates are available. For
networks that need address discovery, add an object with `urls` containing
`stun:HOST:PORT`, and empty strings for `username` and `credential`. For a
relay, enter its URL and separate `username` and `credential` fields. Keep
the file private to its owner. Restart the hub and reconnect after changes.

| URL | Endpoint to operator-controlled relay |
| --- | --- |
| `turns:HOST:PORT?transport=tcp` | TLS over TCP. Core requires a certificate trusted by the OS for `HOST` and TLS 1.3 with `X25519MLKEM768`. |
| `turn:HOST:PORT?transport=tcp` | Plain TCP. Use only where unencrypted relay control traffic is acceptable. |
| `turn:HOST:PORT?transport=udp` | Plain UDP. Existing `turn:HOST:PORT` settings also select UDP. |

Use a DNS name or an IP address (bracket IPv6). Prefer TLS. Neither plain
transport hides relay authentication exchanges, addresses or traffic timing.
The inner authenticated tunnel remains mandatory on all paths. Use separate
short-lived credentials for each endpoint. Configuring several servers or
allowing direct connections permits ICE to choose any usable configured path.
For TLS-only operation, set `relay_only: true` and list only `turns:` URLs.
Relay-only applies to this endpoint's private connection. A missing relay
stops publication. Auto can still independently select Tailscale.

For external TURN, when both endpoints lack direct UDP, configure a reachable TCP or TLS relay
on **each**. Each relay needs onward UDP reachability to the other relay's
allocated address and permission to send there. With one server, verify
that it permits traffic between its allocations. These settings affect
WebRTC only. The Freenet nodes still need their own network path; a firewall
blocking Freenet can prevent signaling before ICE starts. A hub can instead
reach an operator's node over HTTPS as described below.

### Relay one pair on a trusted machine

The optional [oq-relay companion](../rendezvous/relay/README.md) connects
two relay-only endpoints through the same TLS listener. It needs no onward
UDP. An operator issues distinct passwords for a single hub and client for
24 hours. Use `private relay MACHINE_ID REVISION URL HUB_PASSWORD_FILE`
on the hub, or append `--pair-relay URL --relay-password-file FILE` to
`private approve`, `private invite`, `private stage-invite` or the client's
`private connect`. Use the appropriate role's file on each machine.
The client flags last for the gateway process. The hub override persists
per device; `private relay MACHINE_ID REVISION default` removes it for
future offers. Existing tunnels stay up. Retire the relay independently.
Keep password files and device backups private.

### Use HTTPS discovery on a restricted hub

Choose this per device when outbound UDP is unavailable or you want to
run the node elsewhere. The hub needs no local node or `orqella-freenet`
companion for these pairings. The operator still needs both. Linux, Mobile
and browser clients can use the same operator or an independent mailbox
on the same overlay.

1. On the operator machine, append `--hub-origin https://mail.example` to
   the mailbox command, after any browser origin or `--invite`. Keep it
   on subsequent starts. Use a dedicated origin per pair. Forward only
   the [specified paths](../rendezvous/mailbox/WIRE.md#optional-https-discovery-for-the-hub)
   through a trusted certificate and a TLS 1.3 proxy with X25519MLKEM768.
   The operator learns the hub's address, public identifiers, connection
   timing and polling activity, and can interrupt discovery. A shared
   operator can correlate both endpoints. If an operator already runs
   two local nodes on the same overlay and sees stale offers, see the
   [experimental second offer reader](../rendezvous/mailbox/WIRE.md#optional-https-discovery-for-the-hub).
   It is off by default and only affects signed hub polls. Both nodes can
   observe polling activity. The phone needs no changes.
2. For a new phone, append `--https-discovery` to the `stage-invite` or
   `invite` command below. This explicitly selects the invitation origin
   for ongoing hub discovery. For manual CLI approval use `--hub-origin
   https://mail.example`, then provision the mailbox using `private mailbox`.
   The hub will poll before the operator has pins; expect failures until
   provisioning finishes. Neither the client nor the mailbox can set
   this address through the invitation.
3. For an existing pairing, obtain the current revision on the hub and
   select the operator explicitly:

   ```sh
   orqella private status
   orqella private discovery MACHINE_ID REVISION https://mail.example
   ```

   To return to the local companion, use `orqella private discovery
   MACHINE_ID REVISION local`. The change affects future offers immediately.
   Active sessions stay up. An offer already accepted uses its original
   path for one answer. No automatic switch between discovery paths occurs.
   Success confirms the setting was saved. Test a new login to verify it.

The daemon stores the destination and hub public-key fingerprint beside
the pairing. It signs each operation with the existing per-pair identity;
no extra bearer is stored. A damaged setting pauses discovery. Repair it
with `private discovery` and the current revision. If the mailbox is
unavailable, check its exact external origin, certificate, enabled paths,
pins and node. Start a new login after an uncertain publication. Never
replay the old one. Revoke a lost device on the hub and retire every
operator copy of its mailbox.

## Approve from the hub dashboard

Open this hub locally with `orqella open`. In **Settings → General →
Private network**, choose **Pair a device**. Name the device, choose its
type, paste the complete request, and check the entire fingerprint against
the requesting device. Approve only after that comparison. The grant is
live immediately. Return the secret privately, verify the approval fingerprint
independently, then clear the approval. Use **Review or revoke** if delivery
fails, if a client loses its keys, or when a preview session ends.

The shell requires API 1 and `private.enrollment`. A local owner session is
required for `/api/v1/private/network` and dashboard approval. A Serve login
or a paired dashboard session cannot grant this access. The CLI retains
its separate local admin-token approval path.

**Discovery & relay settings** replaces the entire network file. The UI
supports one TURN server; use the file for multiple servers or STUN. The
transport selector requires the `private.turn.tcp` capability. Use the
matching shell before editing a TCP or TLS configuration.
The dashboard shows configured URLs only. Re-enter credentials when saving.
Restart the hub for existing paired listeners to use new settings. These
settings apply to the hub; they do not configure the client's ICE policy or
give it access to a mailbox.

## Pair once from the CLI

The commands below use the feature-enabled executable. Choose unused file
paths and a new profile name. Each request and approval expires in ten
minutes; keep the clocks synchronized. Compare the complete printed SHA-256
fingerprints over a separate authenticated channel, for example in person.
Never take a fingerprint from the same untrusted transfer as the file.

If a newly created request or approval is rejected, check the time on
both devices. Even a small clock difference can make the file appear to
have more than ten minutes left. Do not edit the expiry or resubmit an
approval. Check `orqella private status` on the hub and revoke any
abandoned grant before starting over with a fresh request.

1. On the client, `orqella private request request.json`. Send the request
   file to the operator and verify its fingerprint independently.
2. On the hub, `orqella private approve request.json REQUEST_FINGERPRINT laptop approval.json`.
   This immediately creates a live pairing. Transfer the **confidential**
   approval file to the intended client and independently verify its fingerprint.
3. On the requesting client, `orqella private import desk approval.json APPROVAL_FINGERPRINT`.
   Remove exchange files from both machines after verification and import.
   The device signing keys stay local. Make a separate request for each device.
4. Run `orqella private profiles` to list imported names and
   `orqella private connect desk` to open the browser. Leave the command
   running. Ctrl-C disconnects the gateway. It does not revoke the grant.
   For automation, `--url-file PATH` writes a one-use URL as a JSON string
   to a new private file. Open it promptly and delete it. Never log it.

### Use HTTPS discovery on a Linux client

After import, [prepare a mailbox](#prepare-a-lightweight-mailbox-manually-linux-preview)
for this device. Verify the exact operator origin independently **before**
giving it a bearer. Use the canonical HTTPS DNS origin without a trailing
slash, path, query or fragment. The operator sees your IP address, public
pins, timing and sealed records. It can interrupt discovery. The HTTPS
endpoint must support TLS 1.3 with X25519MLKEM768 and a trusted certificate.

```sh
orqella private connect desk --mailbox-origin https://mail.example \
  --mailbox-token-file /private/token
```

Supply only the pair's `token` (64 lowercase hex characters, optional final
newline) in an owner-only regular file outside the profile and backups.
Use a separate secret for TURN. Never pass a secret on the command line.
The gateway reads the file once for private access, keeps the bearer in
memory for reconnects, and saves neither the bearer nor the mailbox address.
The caller manages the file. Start a new invocation to use a rotated token.

These flags replace the local discovery helper for this run only. They
work with `--auto` and the dedicated relay flags, and conflict with
`--tailscale`. The optional [Linux Desktop picker](#desktop-private-route-options)
can pass the same settings to its supervised gateway.
Neither the hub's discovery setting nor the client's ICE policy changes.
If both ends lack UDP, configure HTTPS discovery and a reachable TLS relay
at **both** ends. An established session can continue after discovery stops.

The client reserves a new sequence before publication. It sends one offer
and polls only for that offer's answer. It follows no redirects. If the
mailbox returns an unencoded HTTP 504 on the offer, the hub may still
receive it. The gateway checks for the same signed answer for up to 15
seconds within the original negotiation deadline. Only an empty answer
204 permits another read. Other mailbox errors or an unanswered timeout
stop the gateway, including during reconnect. Check the
origin, credential, operator and hub settings before starting a new login.
An unconfirmed offer may have reached the hub. Never reuse an activation.
With local discovery, if the helper receives the entire offer but sends
no bytes before the 12-second publication deadline, the gateway checks
only that offer's answer for up to 15 seconds within the original 55 seconds.
Each read gets at most five seconds. Only an explicit, clean register miss
permits another read. An invalid answer, partial acknowledgement, early
EOF, helper failure or unresolved timeout stops the gateway, including on
reconnect. No offer is repeated or alternate route selected on uncertainty.

The hub publishes an answer once. If the local helper received the entire
answer but sent no bytes within 12 seconds, or the final HTTPS publish
returned an unencoded 504, the client may already have the answer. The
hub allows up to 15 seconds for that same client to complete mutual
authentication on the original channel. The offer must still be current
and the grant valid. A failed challenge, transport error, malformed reply
or other HTTP error ends the attempt. Check both nodes and their connection
lists before starting a fresh login.

## Link the same hub for Auto (Linux preview)

After private import, use the exact HTTPS Serve origin of a hub that also
allows your Tailscale browser login:

```sh
orqella private link-tailnet desk https://hub.example.ts.net:9443
orqella private connect desk --auto
```

The client pins the unique Tailscale node ID and origin. A cookie-free
`POST /__orqella/private-binding` uses the same fresh Serve identity and
browser policy checks as login, without allocating a dashboard session.
It requests a fresh ML-DSA-65 signature for this origin,
device fingerprint and nonce from the active private pairing. It checks the
node again after verification. Every linked Serve launch repeats these
checks. Only the origin goes to the browser, which needs its own login.
The mapping cannot overwrite an existing binding. Re-enroll under a new
profile if the hub identity or Serve address changes.

Auto starts with private access and remembers the last authenticated route
for this linked profile. It tries the other route once if the pinned node
is offline, the local Freenet port is unreachable, or the data channel
times out after a verified answer. Missing peers, refused logins, bad proofs,
ambiguous publication, missing answers and failed mutual authentication
stop the attempt. A missing helper is a configuration error for local
discovery only. Mailbox failures never trigger a route change. No open
session, pending operation, handoff or cookie changes transport.
`private connect desk` stays private. `--tailscale` requires the link and
uses only Serve. Revoking the private pairing disables linked launches;
ordinary independently authorized Tailscale access remains separate.

### Desktop private route options

For the optional Linux Desktop launcher build `orqella-desktop` with
`--features private-picker` from `client/`. Place the feature-enabled
`orqella` and `orqella-freenet` beside the Desktop executable in a trusted
directory. Use the same OS owner and disallow group and other writes.
In Desktop settings choose **Private network → Show paired hubs**. The
launcher opens the system browser, leaves the current Desktop dashboard
and startup settings intact, and supervises one private gateway. Stop it
from settings or exit Desktop. A Serve browser tab runs independently.

By default the picker uses local Freenet discovery and the configured ICE
policy. To choose an HTTPS mailbox, a dedicated TLS relay, or both, quit
Desktop completely and start a new instance with the exact imported profile
name. Supply each address with its own **absolute** private credential file
path. Omit both flags for an option you do not need. For example:

```sh
orqella-desktop --settings --private-profile desk \
  --mailbox-origin https://mail.example --mailbox-token-file /private/token \
  --pair-relay 'turns:relay.example:443?transport=tcp' \
  --relay-password-file /private/client.password
```

Use lowercase DNS names. Keep the files in a trusted private directory
outside the profile and backups. Other local processes may see the command
line, including the **paths**. Never put credential values in arguments.
The private picker lists only the named profile for that Desktop process.
Verify the displayed addresses before choosing **Private** or **Auto**.
Only the private route uses those settings. A preferred and verified
Tailscale launch reads neither file. The Core gateway checks the files
when it needs private access. The settings page receives neither paths
nor credentials. No private connection starts just from passing flags.

Start a new gateway to read rotated credentials. Quit Desktop to clear
the options or change the profile, addresses or paths. A second launch
can open settings on the existing instance but cannot change its options.
Check the addresses again if Desktop was already running.

## Check mailbox forwarding before sharing credentials

For an example proxy configuration and deployment checks, see
[one nginx listener](../rendezvous/mailbox/WIRE.md#example-one-nginx-listener).

Use the private-route build on a Linux machine that should reach the operator.
Verify the operator's DNS name independently. Run only the check for the
listener you configured. An operator may expose different origins for the
client and hub.

```sh
# Before starting a QR invitation, with --invite on the adapter:
orqella private check-mailbox https://mail.example --invite
# Check both listeners from this machine before accepting any password:
orqella private check-mailbox https://mail.example --invite \
  --pair-relay 'turns:relay.example:5349?transport=tcp'
# After provisioning, check the active client interface:
orqella private check-mailbox https://mail.example
# If browser access is enabled, use the pairing page's exact origin:
orqella private check-mailbox https://mail.example --web-origin https://pair.example
# With active pins and --hub-origin on the adapter:
orqella private check-mailbox https://mail.example --hub
```

Each check uses the native TLS 1.3 policy with X25519MLKEM768 and a
five-second timeout per request. It bypasses environment proxies and stops
on redirects. The invitation and client checks send an empty, unauthenticated
POST to `/v1/pair/read` or `/v1/answer` and expect 401. Browser mode also
checks the exact CORS response on that 401 and sends OPTIONS for both client
paths. Forward the adapter's headers and status unchanged, including `no-store`,
204 for the allowed site and 403 for `null` and unrelated origins. Hub mode
requests one challenge and discards it. It occupies one slot for 15 seconds.

No local profile or daemon is required. These commands never start an
invitation, publish a record, use the helper, authenticate a device or
check end-to-end reachability. The operator sees the checking machine's
address and, in browser mode, the supplied site. A proxy can synthesize
responses. Check the pairing fingerprints and test a real login separately.

With `--pair-relay`, the command validates both addresses before contacting
either operator. After the mailbox check succeeds it connects to the exact
relay over TCP and verifies its TLS certificate and key exchange, with a
separate five-second limit. It sends no TURN request or credential. Any TLS
listener with a matching certificate can pass this step. Check the service,
role passwords and connectivity from the phone with an actual login.

## Invite a phone by QR (Linux hub preview)

Use a private screen on the hub. The invitation lasts five minutes,
including both comparisons. Keep clocks in sync. The mobile app needs a
camera; the computer only displays a code. Manual enrollment stays available.

**If your operator already provided an invitation and a dedicated relay:**
check the two addresses first. Keep the `owner` file and `hub.password`
on the hub, mode 0600. Of the relay files, give only `client.password`
to the phone owner. Later logins also need the mailbox `token` (step 4).
For a hub using HTTPS discovery through this same operator, run:

```sh
orqella private stage-invite https://mail.example /private/owner \
  --check --https-discovery --pair-relay 'turns:relay.example:5349?transport=tcp' \
  --relay-password-file /private/hub.password
```

Omit `--https-discovery` for the hub's local Freenet node. Omit **both**
relay flags to keep the hub's existing ICE policy. In Settings, check the
mailbox and any relay, then follow the fingerprint steps below. In the
Android or iOS preview, choose **Use an Orqella pair relay**, enter
`relay.example:5349` and verify the displayed TLS address before selecting
**Choose client.password**. This requires the relay for this login. The
relay password and mailbox token are separate; neither is saved with the
pairing. A private grant gives full dashboard access independently of
Tailscale ACLs.

`--check` is optional for both `stage-invite` and `invite`. It performs the
credential-free checks above before staging or beginning enrollment. A
failed check leaves the setup credential unused. Without `--check`, staging
contacts only the local daemon. Once enrollment starts, follow the
[recovery steps](#if-the-first-login-fails) if the dashboard does not open.

1. Operators can [prepare one phone offline](../rendezvous/mailbox/WIRE.md#prepare-one-phone-offline)
   or build the mailbox and place its companion as described below. Use a
   **new directory and new setup credential per attempt**. On the trusted
   mailbox host, in a private directory outside backups:

   ```sh
   oq-mailbox init phone-inbox
   oq-mailbox LISTEN_PORT NODE_PORT phone-inbox --invite
   ```

   Stop if directory creation or credential generation failed. Expose only
   the [specified paths](../rendezvous/mailbox/WIRE.md#one-time-phone-setup)
   via an operator-controlled HTTPS proxy supporting TLS 1.3 with
   X25519MLKEM768. Run `private check-mailbox HTTPS_ORIGIN --invite`
   before transferring `owner` privately to the hub (mode 0600).
   This is a single-use mailbox setup credential. Keep it separate from
   Orqella's administrator token and the eventual phone credential.
2. On the hub, supply the exact lowercase HTTPS DNS origin with no path or
   trailing slash. Omit port 443. Choose one of the following:

   **Settings** (Linux, `/usr/bin/qrencode` and a compatible Shell):

   ```sh
   orqella private stage-invite https://mail.example /private/path/owner
   orqella open
   ```

   The command stages one setup credential in daemon memory for five
   minutes. In **Settings → General →
   Private network → Invite a phone**, compare the displayed origin with the
   operator's address, name the phone and select **Show QR code**. This
   starts a new five-minute timer. Keep this page open. Only the local
   owner session that started this invitation can finish it. The Shell
   receives a sensitive QR image and fingerprints. It never receives the
   mailbox credentials or plaintext approval in this flow. Use a trusted
   Shell and browser profile. Closing the page can leave the invitation
   pending until expiry. Never reuse a mailbox after starting an attempt.

   **Terminal** (interactive, unrecorded, with `qrencode` in a trusted
   `PATH`): `orqella private invite "My phone" https://mail.example /private/path/owner`.
3. In Mobile choose **Private network → Scan hub invitation**. Check the
   mailbox address before sending. Compare the **whole request fingerprint**
   on both devices. Only if it matches, enter `APPROVE` followed by a space
   and the final eight characters from the phone. This creates a full
   dashboard grant immediately.
4. Compare the **whole approval fingerprint** the hub displays with the
   value on the phone. Confirm on the phone to connect. Saving the pairing
   is optional. The first login receives a fresh mailbox credential with
   the encrypted approval. Future private logins require the value of
   `phone-inbox/token`; deliver that separately through a trusted channel.

The adapter now serves that pair. Retire both copies of `owner` and stop
forwarding the temporary setup paths. For a restart, use the same directory
without `--invite`. Never remove the `started` marker to reuse an invitation.

### If the first login fails

Approval and login are separate. Cancelling on the phone cannot withdraw
a grant. Never reuse the QR code, request or approval.

* **Both fingerprints matched and the phone verified the approval:**
  close the invitation paths. If you chose **Remember on this device**,
  wait for the connection attempt to finish, unlock the phone and check
  **Private network → Saved pairing**. Confirm it is the intended hub.
  If storage is locked or unavailable, check again after unlocking.
  For a matching saved pairing, keep the active mailbox, supply its
  current token and any required relay settings, then select **Connect to
  saved hub**. This starts a fresh login.
* **Approval was incomplete, either fingerprint differed, or there is no
  saved pairing:** check `orqella private status` on the hub. Identify and
  [revoke the abandoned grant](#rotate-credentials-or-respond-to-a-lost-device)
  if one exists. Stop forwarding the mailbox and run
  `oq-mailbox retire phone-inbox` on its host. Retire any dedicated relay
  too. Start with a new invitation and new credentials. This also applies
  to temporary pairings after the keys are lost.

## Prepare a lightweight mailbox manually (Linux preview)

After approving the Linux client, phone or browser, run on the hub:

```sh
orqella private status
orqella private mailbox MACHINE_ID REVISION NEW_DIRECTORY
```

Use the exact active revision and a new directory under a private parent
outside your backup tree. The CLI retrieves only the two public keys via
the local administrator API and creates a fresh random bearer locally.
It refuses an existing directory. It neither starts a service nor installs
a proxy. Send the three files privately to the mailbox operator. Deliver
only the mailbox origin and `token` to the client in addition to its
separately verified approval. Never give the operator an approval file.

On a trusted mailbox host with a loopback-only node on the same overlay:

```sh
cargo build --locked --manifest-path rendezvous/mailbox/Cargo.toml
```

Place `orqella-freenet` beside the resulting `oq-mailbox`. Run
`oq-mailbox LISTEN_PORT NODE_PORT PAIR_DIR [WEB_ORIGIN]` behind your own
HTTPS proxy. Follow the [wire and deployment contract](../rendezvous/mailbox/WIRE.md).
Use a fresh directory for each replacement.
Revocation on the hub ends dashboard access even if the adapter remains
online. Disable forwarding and run `oq-mailbox retire PAIR_DIR` separately.
This stops a running adapter of this version and prevents restart, leaving
its private files intact. Older versions must be stopped manually. See the
[retirement procedure](../rendezvous/mailbox/WIRE.md#stop-and-retire-a-mailbox).

## Rotate credentials or respond to a lost device

**Lost device or exposed pairing keys:** revoke the grant first. On the hub
run `orqella private status`, match the device ID and use its current revision
with `orqella private revoke MACHINE_ID REVISION`. A restart changes revisions.
Check the inventory again if the revision is stale. Confirm the device
is no longer authorized. A revoked entry can remain in the list; check
its `revoked` flag. Treat `revocation_pending` as incomplete.
Retire every mailbox and dedicated relay for the device on their respective
hosts. Rotate any shared external TURN credentials separately. Review the
device's independent Tailscale access and any signed-in app accounts too.
Pair the replacement as a new device. Forgetting a profile or changing a
mailbox credential alone leaves the device grant active.

**Restoring a backup:** review active grants before restoring data to a
hub. Current private approvals stay with the installation, including any
approved since the backup. Portable backups cannot recover lost pairing
keys or authorize another hub. See [Private devices](RECOVERY.md#private-devices).

**Only the mailbox credential changed:** keep the same verified pairing
and exact HTTPS origin. Prepare a new directory with `private mailbox`
and the same public pins from the current grant. Never copy an old `token`, `owner`
or invitation marker. Disable forwarding, retire the old directory and
confirm the old process stopped. Start the replacement on the same overlay
with the original browser origin and hub discovery options, without
`--invite`. Restore forwarding to that adapter only. Send the new `token`
privately to the device owner. An established tunnel can continue throughout;
check a new connection before relying on the change. If a key, approval or
device may also have been exposed, follow the lost-device procedure above.
For relay password replacement see [Rotation and loss](../rendezvous/relay/README.md#rotation-and-loss).

## Operation and recovery

- The terminal reports `direct` or `TURN` after mutual authentication. The
  first negotiation has a 55-second deadline. Check node availability, the
  helper beside each executable, clock, approval, matching contract digest,
  discovery reachability and ICE settings on failure. For “No usable relay”,
  check the endpoint's TURN port, credentials, protocol, TLS certificate
  and key exchange support. Use a fresh login after correcting the settings.
- An established connection can outlive both Freenet nodes. After a loss the
  gateway renegotiates with backoff. This needs discovery again, through
  the original path. Mailbox failures stop the gateway as described above.
  During a successful reconnect it keeps the
  same origin and existing valid session, discards failed requests and never
  replays a POST, socket message or handoff. A lost reply leaves the result
  unknown: check the destination before submitting again.
- A restarted hub has a new pairing generation. Run `private connect` again
  for a fresh one-use activation. Do the same after browser sign-out or an
  expired login. The gateway refuses concurrent use of one profile and fails
  if its saved port is occupied. Preserve the profile's browser storage.
- On the hub, `orqella private status` lists pairings and their revisions.
  It is an authorization inventory, not a live connection indicator.
  Use `orqella private revoke MACHINE_ID REVISION` to withdraw a grant and
  terminate live access. Do this for lost devices, abandoned approvals, or
  failed transfers. The hub stops serving the revoked session immediately
  and requests an SCTP stream reset before tearing down the transport. If
  the reset is lost, the client may continue to show the old connection
  until its network timeout. A disconnected client cannot distinguish
  revocation from an unreachable hub. Stop it with Ctrl-C.
- `<data_dir>/private-route/` contains signing seeds, signaling secrets,
  counters and origin assignments. Protect it as a credential. Never clone it,
  reset the counters or roll it back. Ordinary backups omit these files and
  the ICE configuration. Pairing history alone cannot recreate the route.
  Revoke and re-enroll after loss, interrupted enrollment or a canonical
  host/port change. A stale file alone cannot revive revoked access.

## Standalone browser app preview

The default standalone build lists machines. A separate optional build
uses an operator-controlled HTTPS wildcard for the pairing document,
app dashboard and per-app origins. Installing a new eligible local web app
requires no new DNS or certificate entry. The dashboard lists configured
mounts with a dedicated host. Matching builds support same-frame GET links,
root-relative GET redirects within one app, bounded media ranges, selected
WebSocket apps and two server-sent event streams (8 MiB and five minutes
each). No redirect on POST, range or single-use sign-in. Including Core's web client
files also enables the hub dashboard, isolated modules and single-use cookie
handoffs to local or verified peer apps. The app picker remains local.
For setup-managed OpenCode handoffs, update the destination daemon too.
Older receipts omit the mount marker and the private client refuses the
login. Start a new handoff after updating; never reuse a pairing path.
The matching private browser permits WebAssembly compilation in an app
frame if the app's own policy also allows it. One full GET at a time can
receive a 200 `application/wasm` response up to 40 MiB after decompression.
Full app GETs with a path ending in `.wasm` have a 60-second deadline on
the matching worker and bridge. The suffix alone never raises the byte
limit. Other app responses retain the 8 MiB limit. JavaScript string evaluation
and app-created workers remain blocked. Features requiring workers may
be unavailable even when the workspace opens.

The browser allows eight concurrent app requests. It can hold up to 256
reads before dispatch. Script, style, font and image loads can wait up to 30
seconds for a slot. Fetch and XHR reads can wait up to 15 seconds.
Submissions, sign-in handoffs, navigations, streams and range reads do
not enter this queue. Disconnecting or navigating discards waiting reads.

JavaScript form handlers can now cancel a submission and use the request
bridge. Before upgrading, set `form-action 'none'` on the module bootstrap
host and deploy the private build's matching module worker. This blocks
native GET and POST submissions while allowing validation and submit events.
**Shells and recovery** can open the embedded dashboard or an eligible
installation once, including a retained known-good version. This chooser
does not change preferences or defaults. Switching from an open dashboard
requires confirmation and closes that view. Copy any drafts first.
Use the hub locally for repairs and administration.
When the browser reports a frozen tab, the pairing page interrupts app
requests, launches, sockets and downloads. Check pending actions after
returning. A surviving connection accepts new requests. A disconnected
session still requires explicit reconnection. Save drafts before leaving
the tab; the browser may discard it entirely.
Local module `download.prepare` requests require a separate file choice
in the pairing tab and a browser with `showSaveFilePicker`. The client
streams one verified attachment at a time (256 MiB and five minutes maximum).
Keep app bootstrap files and workers off the pairing origin. Follow the
website checkout's `private/README.md` for the exact host and file split.

After a tunnel loss the pairing tab offers **Reconnect**. Enter the mailbox
credential again. The client uses its original mailbox address and ICE policy
and verifies the generation before sending the existing session cookie.
The replacement connection serves future requests only. No activation,
handoff, socket or application request is repeated. A hub restart requires
a fresh login. Losing the tab or a worker binding can require reopening apps.
The pairing tab checks existing worker bindings when visible. A lost binding
never transfers to another document. Copy unsaved work before closing a view
that has stopped responding.

Inside a private tunnel, `GET /api/v1/services` adds `private_target` for
eligible mounts without URL userinfo, query or fragment. The value identifies
the configured ID, host, upstream URL and proxy options. It is public and
conveys no access. The preview requires the value, rechecks the catalog at
launch and sends `X-Orqella-Private-Target` when redeeming an app code and
using the app grant. Core consumes the condition before proxying, requires
a matching local mount and checks the actual configuration snapshot before
dialing. A changed destination stops the request. Other clients can still
use the existing app grant flow. Never reuse an identical mount and upstream
address for an unrelated application: configuration alone cannot detect
a different process listening at that address.

For a module's `app.open` on another machine, the trusted tab checks
`POST /api/v1/apps/target` at resolution and again before requesting the
grant. Both daemons must include `private-route`. The paired hub sees
the app traffic. It uses the selected, independently authorized HTTPS
peer route with certificate verification and hybrid TLS. A LAN HTTP URL,
ambiguous machine, unsupported destination or denied request fails closed.
There is no automatic route change. Use the actual machine ID and a
dedicated host. The peer's frame policy must permit the hub's shell origin.

Only the hub sends peer credentials. It asks `GET /api/v1/peer/app-target/{mount}`
for the machine ID and configuration fingerprint without app cookies or a
sign-in URL. The resulting `private_target` binds the route, including the
pair generation when present, and the peer's machine and mount. Pass it to
`POST /api/v1/apps/access` and on redemption, HTTP and socket requests.
The grant rejects omission or substitution. The peer authenticates the hub
again on `/api/v1/peer/checked/{pin}/p/{mount}/…` and verifies the pin against
the same immutable configuration it uses to dial. An older peer cannot
interpret the request as an ordinary proxy operation. After a change, check
pending actions and request a fresh launch. Peer downloads remain disabled.

## Protocol and trust boundaries

Each enrollment has independent ML-DSA-65 keys at both ends and a random
256-bit signaling secret. Freenet carries signed AES-256-GCM envelopes
in bounded 16 KiB registers. The offer address is stable for subscriptions;
each answer has a fresh nonce-derived address. Each sender publishes to its
own register. Core verifies the sender, direction, sequence, expiry and answer
nonce independently of the node and WASM. The client persists its sequence
before publication; the hub persists its floor before answering.

When using a local node, the hub renews its offer subscription after
15 seconds without a usable offer, with backoff from 250 ms to five
seconds. This gives a fresh read of the register if the node missed a
notification. Each read checks the same saved sequence floor. It cannot
recover a write the node never received. Renewal starts a new local
helper, including for idle pairings. It never resubmits the offer or
extends the client's 55-second negotiation deadline.

The signed answer pins an ephemeral TLS certificate. WebRTC provides ICE,
DTLS and an ordered SCTP data channel. Inside it Core requires TLS 1.3 with
`X25519MLKEM768` and mutual role-specific ML-DSA-65 signatures over a TLS
exporter bound to the attempt nonce. The outer DTLS and ephemeral certificate
use conventional algorithms. The independent device proofs are mandatory.
Yamux multiplexes up to 64 logical streams with a 32 MiB connection receive
window. Sharing a reliable channel can delay unrelated streams during loss.

The hub dispatches directly through the normal HTTP router, strips local
credentials and forwarding headers, and rejects Tailscale identity headers,
peer endpoints and local activation routes. The approved generation scopes
native activation, sessions, app grants, media and module sockets. The client
binds the shell to `127.<profile>.1.3` and apps to `127.<profile>.<slot>.4`.
These loopback listeners are client-side. The daemon retains one HTTP listener.
The browser adapter exposes only app resolution and frame registration.

Treat the local executables, OS user account and browser profile as trusted.
The helper receives public parameters and encrypted records over pipes. It
runs as the same OS user; process separation does not sandbox it. Relays,
nodes and observers can disrupt connections and infer metadata including
timing, sizes, public keys, sequence numbers and usage patterns. The approved
peer may learn candidate addresses. Stored records may persist after expiry;
later compromise of the signaling secret can expose historical descriptions.
Revocation ends future access and cannot undo an operation already accepted.

## Assumptions to review before broader deployment

1. Explicit enrollment and independently operated Freenet nodes or
   pair-scoped HTTPS mailboxes are acceptable.
2. Users can opt into independently operated TURN servers with onward UDP
   reachability or a dedicated pair relay selected by both endpoints.
3. A separate, privileged browser profile is the initial client experience.
   Existing saved routes never switch to this identity implicitly.
4. A trusted single-user Linux machine can dedicate loopback addresses to
   this installation. Do not share a browser profile between portable roots.
5. The helper and contract require separate licensing and release review.
   Public overlay behavior, long idle periods, actual carrier networks,
   mobile suspension, macOS loopback differences and Windows remain unverified.
