# Shell bundles

The dashboard shell is a static browser application. It lives in its own
repository, [`orqella-shell`](https://github.com/orqella/orqella-shell), and is
served by the daemon from the daemon's origin.

There are three ways the daemon can serve it:

| Source | When | Signed |
| --- | --- | --- |
| `directory` | `ORQELLA_WEB_DIR` or `[server] web_dir` points at a directory with `index.html` | no — development/hotfix only |
| `bundle` | `<data>/shell/current.json` names a compatible installed bundle | yes, for remote installs |
| `embedded` | fallback; the `web/` submodule pinned at build time | part of the signed daemon binary |

`GET /api/v1/info` reports the active source and version. A bundle whose
declared API range does not cover the daemon is ignored and the embedded shell
is served, with a warning in the log and in Settings → General → Shell.

## Bundle layout

```text
<data>/shell/
├── current.json
├── update-status.json
└── bundles/<version>/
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
  "api_min": "1",
  "api_max": "1",
  "built_at": "2026-01-01T00:00:00Z",
  "tree_sha256": "<sha256 of web/>"
}
```

`tree_sha256` uses the same deterministic algorithm as module packages
(`orqella::modules::signing::digest_tree`). The release script in the shell
repository produces it; the daemon recomputes it before activating a bundle.
`web/tests/` is never served, and `sdk.js` and the module-origin bridge are
daemon-owned even if a bundle contains copies.

## CLI

```bash
orqella shell status                 # active version, source, last check
orqella shell check                  # query the release repository
orqella shell update                 # download, verify, install the latest
orqella shell install ./bundle-dir   # install a local directory
orqella shell install ./bundle.tar.gz
```

A CLI install writes the pointer atomically. The running daemon resolves the
active shell per request, so the next page load uses the new bundle without a
restart.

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
range. A newer release that targets a different API major is skipped in favour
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

- Remote bundles require a minisign signature over the manifest; the manifest
  pins the tree digest and the archive checksum. The official public key is
  compiled into the daemon, so users do not configure it.
- The secret key stays offline, like `[update] public_key`.
- The bundle directory is daemon-owned under the data directory. Do not point
  `web_dir` or the bundle store at a module, sidecar, or sync-writable tree.
- A bundle cannot change the serving origin, so cookies, CSP, `localStorage`,
  the module broker, downloads, and app framing are unchanged.
