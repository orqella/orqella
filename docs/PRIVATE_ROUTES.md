# Private routes: Freenet rendezvous and WebRTC

This opt-in source build lets an explicitly approved Linux client open an
Orqella dashboard in a local browser. It requires a reachable Freenet overlay
and a working UDP path between the devices or through a TURN relay. It has
no Orqella-operated service, Iroh dependency, account or default ICE provider.
Running nodes and relaying traffic can still cost bandwidth and money.

**A private approval grants full dashboard access outside Tailscale ACLs.**
Only approve devices you trust with that authority. The existing local,
Tailscale, direct and fleet paths keep their existing authorization rules.
This build adds a CLI browser gateway and owner controls. The Desktop
machine picker and hosted Connect gateway keep their existing transports.
Separate Mobile and standalone browser previews can use a restricted
mailbox for signaling. They need their own builds and explicit enrollment.

## Build and prepare both machines

Use an isolated test installation. The tested combination is Linux x86-64,
Rust 1.100.1 with `wasm32-unknown-unknown`, the pinned `web` submodule,
Freenet Core 1.0.0 and Chromium. From the Core root:

```sh
bash rendezvous/build-local debug
target/debug/orqella private --help
```

The script checks the contract digest, builds `orqella-freenet` and builds
Core with `--features private-route`. Keep the executables together in a
trusted directory. The debug build reads assets from the checkout. `release`
is the optimized build option. See the [adapter protocol and distribution
notes](../rendezvous/README.md) before sharing builds. A normal Core build
does not start the adapter or serve the enrollment endpoint.

Use separate `ORQELLA_HOME` directories for test installations. Start a local
Freenet node on each device on the same overlay; restrict the native WebSocket
API to loopback. The default port is 7509. The helper never starts a node or
joins a network on your behalf. Start the hub with `orqella serve` and leave
the dashboard enabled. The client only needs the `private` command.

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
`stun:HOST:PORT`, and empty strings for `username` and `credential`. For an
independently operated relay use `turn:HOST:PORT?transport=udp` and its
username and credential. These are literal JSON fields; substitute real values
locally. Restrict the file to its owner. Restart the hub and reconnect after
changes. `relay_only: true` requires a configured TURN server and applies to
the endpoint on which it is set. **UDP-blocked networks are unsupported.**
ICE chooses a usable candidate automatically within the authorized route.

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
supports one UDP TURN server; use the file for multiple servers or STUN.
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

## Operation and recovery

- The terminal reports `direct` or `TURN` after mutual authentication. The
  first negotiation has a 55-second deadline. Check node availability, the
  helper beside each executable, clock, approval, matching contract digest,
  UDP reachability and ICE settings on failure.
- An established connection can outlive both Freenet nodes. After a loss the
  gateway renegotiates with backoff. This needs Freenet again. It keeps the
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
  failed transfers. A disconnected client cannot distinguish revocation from
  an unreachable hub. Stop it with Ctrl-C.
- `<data_dir>/private-route/` contains signing seeds, signaling secrets,
  counters and origin assignments. Protect it as a credential. Never clone it,
  reset the counters or roll it back. Ordinary backups omit these files and
  the ICE configuration. Pairing history alone cannot recreate the route.
  Revoke and re-enroll after loss, interrupted enrollment or a canonical
  host/port change. A stale file alone cannot revive revoked access.

## Protocol and trust boundaries

Each enrollment has independent ML-DSA-65 keys at both ends and a random
256-bit signaling secret. Freenet carries signed AES-256-GCM envelopes
in bounded 16 KiB registers. The offer address is stable for subscriptions;
each answer has a fresh nonce-derived address. Each sender publishes to its
own register. Core verifies the sender, direction, sequence, expiry and answer
nonce independently of the node and WASM. The client persists its sequence
before publication; the hub persists its floor before answering.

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

1. Manual enrollment and two locally managed Freenet nodes are acceptable.
2. Users can opt into an independently operated UDP relay where needed.
3. A separate, privileged browser profile is the initial client experience.
   Existing saved routes never switch to this identity implicitly.
4. A trusted single-user Linux machine can dedicate loopback addresses to
   this installation. Do not share a browser profile between portable roots.
5. The helper and contract require separate licensing and release review.
   Public overlay behavior, long idle periods, actual carrier networks,
   mobile suspension, macOS loopback differences and Windows remain unverified.
