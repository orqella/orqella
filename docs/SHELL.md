# Shell bundles

The dashboard shell is a static browser application. It lives in its own
repository, [`orqella-shell`](https://github.com/orqella/orqella-shell), and is
served by the daemon from the daemon's origin.

There are three ways the daemon can serve it:

| Source | When | Signed |
| --- | --- | --- |
| `directory` | `ORQELLA_WEB_DIR` or `[server] web_dir` points at a complete development tree | no — development/hotfix only |
| `bundle` | `<data>/shell/current.json` names a complete, compatible installed bundle | yes, for remote installs |
| `embedded` | fallback; the `web/` submodule pinned at build time | part of the signed daemon binary |

`GET /api/v1/info` reports the current source and version. The daemon tries
these sources in order for each new document. A missing asset or incompatible
API range disqualifies the **whole** source. If the shell cannot boot, run
`orqella shell status` and `orqella shell update` on the hub. Remove a broken
development override before trying a replacement bundle.

## Home

Shell 0.3.0 calls the built-in launcher **Home**. Welcome and an empty Home
link to Feed, Files and System in the catalog. Home shows up to three recent
destinations from the hub. **Apps** lists pinned apps first and can filter by
machine. **By machine** groups apps by computer. This preference is local to
the device. Pins and recents remain shared through the existing APIs below.

## Dashboard API 1.1

This shell requires HTTP API `1.1`. Routes remain under `/api/v1`, and the
module manifest, SDK and broker protocols remain at `1`. The daemon skips
bundles targeting only `1`. A previously open tab may still read after
authorization, but must reload before it can safely edit dashboards or pins.

Use a privileged session and `X-Orqella: 1` for writes. The serving hub owns
the shared document, regardless of the machine selected for module actions.

First launch is hub-wide. `GET /api/v1/info` reports `onboarding.completed`.
`POST /api/v1/onboarding/complete` only dismisses the welcome screen. A new
hub has an empty `config.agent.command` and Direct disabled. During setup,
built-in `config.agent_presets` may include `detected` and a resolved launch
command. Detection checks executable files, not credentials. Only explicit
choices write `/config/agent`, `/setup/opencode` or `/tailnet/enable` under
`/api/v1`. Check `serve_configured`, `running` and `error` before reporting
remote access ready. Module installs still use the catalog review flow.

| Endpoint | Contract |
| --- | --- |
| `GET /api/v1/dashboards` | Returns `dashboards`, `revision`, `layouts` and `layoutRevisions`. A fresh hub seeds a deletable Dashboard. |
| `PUT /api/v1/dashboards` | Send `{revision, dashboards}` based on the document read. Omitting an ID removes it and its layouts. |
| `PUT /api/v1/dashboards/{id}/layout/{profile}` | Send `{revision, layout}` using `layoutRevisions[id][profile]` (zero if absent). Profiles are `desktop` and `mobile`. A saved profile advances the document revision. |
| `POST /api/v1/dashboards/{id}/sync` | Best-effort push of one dashboard and both layout profiles to every paired or discovered machine. Returns `{local, peers}`; each peer result has `ok`, any `omitted` modules, and an `error` on failure. |
| `GET /api/v1/ecosystem/pins` | Returns `pins` and `patch: true`. Home and Search share these favorites. |
| `PUT /api/v1/ecosystem/pins` | Send only `changes`, e.g. `{"changes":{"local\u0000system":1740000000000}}`. Use `null` to unpin. Keys are machine ID, NUL, module ID. |

Missing revisions or a legacy pin replacement return **428**. A stale
revision returns **409**. Read again and merge from the original base before
retrying. Never just replace the revision on a stale list. Identical layout
retries are acknowledged. The shell queues local changes, preserves a copy
on conflicting edits and pauses a deletion if another device changed the
dashboard. Pending work is scoped to the hub on clients that reuse an origin.

**Sync** best-effort pushes one dashboard to other machines through
`POST /api/v1/peer/dashboards/sync`, authenticated like other peer routes.
Remote card keys are normalized to module IDs so each machine applies the
dashboard to its own local modules. A target omits modules it does not have
from visibility and both layout profiles, replaces an existing dashboard with
the same ID or name, preserves its other dashboards, and advances its own
revision and layout revisions. Offline machines and older daemons that return
404 are reported per machine without blocking the others.

**Search** (Ctrl/⌘ K) resolves destinations from current inventories and
build records. `POST /api/v1/recents` accepts `{kind, node, id}` for a
`module`, `dashboard` or `build`. `GET` returns the latest 20 distinct
destinations with hub timestamps in milliseconds. `DELETE` clears them
for everyone on this hub. These records share `dashboards.json` but don't
advance the dashboard revision. No prompt, app path or private URL is saved.

`GET /api/v1/history` projects up to 200 recent local changes from the hub's
available audit, build, module, backup and update records. Unrecorded actors
remain unknown. Recovery actions use the [module lifecycle](MODULE_REPOS.md)
on the selected machine; the history endpoint itself is read-only.

Recipes use `orqella.dashboard-recipe` version `1`. They contain anonymous
machine slots with module IDs and release versions, plus layout profiles.
Import maps slots to machines and creates a new dashboard. It doesn't install
code, transfer data or change grants.

## Bundle layout

```text
<data>/shell/
├── current.json
├── update-status.json
└── bundles/<version>[~<generation>]/
    ├── manifest.json
    └── web/
        ├── index.html
        ├── app.js
        ├── js/*.js
        ├── styles.css
        ├── ecosystem.css
        ├── module.css
        ├── theme.css
        ├── themes/*.css
        └── logo.png
```

`manifest.json`:

```json
{
  "schema": 1,
  "version": "0.2.0",
  "api_min": "1.1",
  "api_max": "1.1",
  "built_at": "2026-01-01T00:00:00Z",
  "tree_sha256": "<sha256 of web/>"
}
```

`tree_sha256` uses the same deterministic algorithm as module packages
(`orqella::modules::signing::digest_tree`). The release script in the shell
repository produces it; the daemon recomputes it before activating a bundle.
The daemon verifies the staged copy before switching `current.json`. A
reinstall can publish a new directory with a unique `generation` in the
pointer, even at the same version. Existing version-only pointers still work.
An invalid install leaves the previous pointer and files intact.

## Page consistency

Use literal root-relative URLs such as `src="/assets/js/store.js?v=1"` and
`href="/assets/styles.css"` in `index.html`. Each referenced path, including
the base `theme.css` when linked, must be a readable file in that same `web/`
tree. Queries and fragments are preserved. Do not rely on unlisted imports
or dynamically constructed URLs for boot assets. The index, referenced files
and built-in theme styles together are limited to 32 MiB. Tests, dotfiles,
the manifest and `sdk.js` are not shell assets. The SDK and module-origin
bridge remain daemon-owned.

For each page load the daemon resolves the source and rewrites asset URLs to
`/assets/_shell/<digest>/…`. A release build can reuse its immutable embedded
snapshot after checking for external sources. A running page still gets its own
scripts and styles if an update, repair or development edit happens between requests.
Reload to pick up changes. The daemon retains the last eight distinct page
snapshots in memory. An expired or unknown URL returns 404; reload after a
restart or eviction. Unversioned `/assets/…` requests (for example from
modules) use the currently selected source, with no per-file fallback.
Theme selection and private CSS overrides are applied at request time;
private CSS is never part of the public snapshot.

The digest covers the index and each captured filename and its bytes. Browsers
can reuse pinned static assets across launches for up to a year (`private`,
`immutable`, `Vary: Origin`). Editing an asset changes the snapshot URL even
if its version string stays the same. The shell document and ordinary mutable
asset URLs require revalidation; `theme.css` (including its pinned URL) and
session responses use `no-store`. Snapshot reuse never authenticates a client.

A development directory points directly at the files, without a `web/`
wrapper. It needs no manifest; if present, `manifest.json` must be valid
and compatible. Edits do not require re-signing or restarting the daemon.

## CLI

```bash
orqella shell status                 # active version, source, last check
orqella shell check                  # query the release repository
orqella shell update                 # download, verify, install the latest
orqella shell install ./bundle-dir   # install a local directory
orqella shell install ./bundle.tar.gz
```

A CLI install writes the pointer atomically. The next page load uses the new
bundle without a restart, unless a development directory takes precedence.

## HTTP and fleet

| Route | Purpose |
| --- | --- |
| `GET /api/v1/shell/status` | local active shell, update status, config |
| `GET /api/v1/shell/peer-status` | peer statuses (fleet card) |
| `POST /api/v1/shell/check` | check the release repository now |
| `POST /api/v1/shell/apply` | apply locally and on every reachable peer |
| `POST /api/v1/shell/apply/{node}` | apply on one machine (`local` or a peer id) |
| `GET /api/v1/peer/shell/status` | peer-facing status |
| `POST /api/v1/peer/shell/apply` | peer-facing apply |

`POST` routes are privileged. Peers authenticate with the existing peer token or
verified Tailscale fleet identity.

## Configuration

```toml
[shell]
auto_check = true      # background check every six hours
auto_apply = false     # never enabled by default
repository = "orqella/orqella-shell"
public_key = ""        # empty uses [update] public_key, then the built-in key

[server]
# web_dir = "~/dev/orqella-shell"   # development only
```

The build embeds the official release public key from
`release/orqella-update.pub`, so an untouched install or a source build verifies
official bundles without any user setup. Users never have to copy a signing key
into their configuration. A fork that publishes its own shell sets
`[shell] public_key` (or `[update] public_key`); a non-empty value always
overrides the built-in key.

`auto_check` is safe: it only reads release metadata and writes
`update-status.json`. `auto_apply` installs a compatible bundle into the
privileged shell origin and should be enabled deliberately.

The updater selects the newest release whose manifest covers this daemon's API
range. A newer release that targets a different API range is skipped in favour
of an older compatible one; a release whose signature does not verify aborts
the update instead of silently downgrading. Active checks and the apply path
use the same signature requirement, so a bundle that cannot be installed is
never reported as an available update.

`orqella backup create` includes `<data>/shell/` (bundles, `current.json`, and
the last update status), and `orqella backup restore` reinstates it.

The MCP gateway exposes `orqella_shell` in the read profile and
`orqella_shell_update` in the dev profile; applying requires `confirm: true`.

## Security

The shell runs with the privileged session cookie and can install modules,
grant `backend`, and drive sidecars as the user. Treat shell bytes as trusted
code:

- Remote bundles require a minisign signature over the manifest. The daemon
  checks the archive checksum separately, matches the archive manifest to
  the signed manifest and verifies its tree digest. The official public key is
  compiled into the daemon, so users do not configure it.
- The secret key stays offline, like `[update] public_key`.
- The bundle directory is daemon-owned under the data directory. Do not point
  `web_dir` or the bundle store at a module, sidecar, or sync-writable tree.
- A bundle cannot change the serving origin, so cookies, CSP, `localStorage`,
  the module broker, downloads, and app framing are unchanged.
