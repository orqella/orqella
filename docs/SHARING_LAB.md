# Disconnected sharing lab

This experiment runs outside the daemon. It uses an inert module and
disposable participants. It has no installer, public overlay, catalog
entry, hub endpoint or persistent credential. No pairing grants room
access, and room membership grants no dashboard or module permissions.

## Run the checks

Use Linux, a clean recursive checkout, Node 26.13.1, `zip`, Bubblewrap,
`ip`, `setpriv` and the [private build tools](PRIVATE_ROUTES.md#check-compatibility-before-sharing-a-build).
From the Core root:

```sh
node --test tests/private/sharing/protocol.test.mjs
cargo build --locked --bin orqella --example review_mirror
bin="${CARGO_TARGET_DIR:-target}/debug"
bash tests/private/sharing/run "$bin"
```

The last command requires unprivileged namespaces and enough memory for a
63 MiB payload and multiple copies. It uses a memory register and temporary
directories for the large-object mirror comparison. Every participant's
database and package is discarded when the namespace exits. A separate
test exits a writer process during a publication and reopens its journal.

For a real isolated four-node run, supply the already reviewed **lab**
Freenet 1.0.0 executable and optimized `orqella-freenet` helper:

```sh
bash tests/private/sharing/run "$bin" "$LAB_NODE" "$REVIEWED_HELPER"
```

The [launcher](../tests/private/sharing/run) checks the exact Linux
binary digests. Rebuilds require a new review before changing either pin.
The network namespace starts with only loopback. The launcher creates
a dummy interface there, drops capabilities and runs one gateway and
three leaves. The nodes have no external connectivity. Release metadata,
small mirror parts, membership and edits use those nodes. The lost-reply
fixture always uses a memory transport so it can force a specific outcome.
Neither mode uses existing nodes or an installed Orqella profile.

## Reading a release

1. Pin the module ID, Core publisher fingerprint and separate distributor
   public key. Provision the feed secret privately. Use a new journal only
   for explicit enrollment. Each release occupies one signed, encrypted
   register bound to the feed and the next integer revision.
2. The [feed](../tests/private/sharing/distribution.mjs) checks the previous
   record hash, strictly increasing numeric `major.minor.patch` version,
   ZIP digest and size (at most 64 MiB), encrypted object digest and
   one-use object key. The key stays inside the encrypted manifest.
3. Configure up to four readers locally. A mirror receives only the opaque
   object. The small Freenet mirror uses a separate signing identity and
   up to 16 parts. Its outer framing key is the object address; confidentiality
   rests on the inner encryption. The manifest cannot supply a URL or path.
   A damaged copy allows a read from the next mirror.
4. The [review adapter](../examples/review_mirror.rs) imports the ZIP into
   a temporary directory with Core's package reader. It checks covered
   filenames, verifies the publisher's ML-DSA-65 tree signature against the
   pin, validates the manifest and returns the ID, version, backend kind,
   permissions, fingerprint and ZIP digest. Only a fully verified release
   advances the reader's local floor.
5. `resume` fetches the same reviewed release after restart. `exportReviewed`
   requires its exact receipt, verifies the ZIP again and writes exclusively
   to a new quarantine file. The scenario simulates that explicit decision,
   then invokes `orqella module verify` under an empty profile. The expected
   result is a valid signature from an untrusted publisher. The normal
   [installation trust policy](SIGNING.md) remains independent.

## Sharing a task list

The [room](../tests/private/sharing/room.mjs) has a random identifier
and a pinned owner. Each membership revision (epoch) names writer and
reader key fingerprints and holds a signed checkpoint. Give a fresh
secret only to retained or newly approved members over a separate trusted
channel. The fixture supplies it in memory. New members joining after the
initial epoch also need the verified epoch number and record hash.

Each writer has an independent sequence and hash chain. An edit names
the task, `[title, done]` or a deletion, and all versions the writer
reviewed. The recipient must have seen those parents for that task.
Missing dependencies require reading the relevant writer first.
Concurrent edits survive as separate versions, including a deletion
that raced an edit. Resolve a conflict explicitly against the displayed
parent set. A stale local draft fails without publishing. `list()` hides
settled deletions, retains conflicts and flags unconfirmed local work.

Before rotation, synchronize accepted edits. Existing members verify
the prior roster, complete writer tips and task versions before accepting
the new checkpoint. A mismatched replica stops. The next addresses bind
the new roster and epoch. Removed writers cannot submit current edits;
old members can retain old plaintext and exchange old-epoch data.
Revocation takes effect on a replica when it accepts the new roster.

## Failure boundaries

The [register layer](../tests/private/sharing/register.mjs) uses the
existing OQR2 helper. The selector separates membership, edit, release
and mirror contracts. An ML-DSA-65 signature covers the header and
AES-256-GCM ciphertext. Envelope size is capped at 16 KiB. Payloads
use bounded arrays. Room limits are 16 members, 32 live versions including
tombstones, 9,000 serialized bytes of versions, and 256 remembered
operation IDs per epoch. Synchronize and rotate before exhausting space.

The private SQLite journal commits the next state and pending record
digest before publishing a release, roster or edit. On uncertainty,
`reconcile` can only read the exact bytes back. A missing or different
record leaves publication blocked. Discard an interrupted disposable
mirror copy; never retry an uncertain PUT. Acknowledgement does not
guarantee later availability.

This assumes a trusted local filesystem, a single author per signing
key and verified enrollment material. Journals contain private task data.
The experiment cannot detect restoration of the entire local disk to an
older snapshot, guarantee freshness on first enrollment, reconcile a
malicious signer presenting different histories to different readers,
or recover permanently missing records. Traffic metadata remains visible.
Production key delivery, storage protection, quotas, peer availability,
independent review and user-facing approval remain outside this lab.
