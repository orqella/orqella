---
name: orqella
description: >
  Use for any task involving Orqella: running or troubleshooting the local
  daemon, using the Orqella CLI, configuring machines over Tailscale, building,
  editing, installing, or debugging modules and dashboards, styling a module
  for the active theme, sidecars, permissions, app handoffs, backups, and
  updates. Trigger on "Orqella", "orqella.localhost", "module.toml", Orqella
  module/page/dashboard/theme requests, or when asked to customize the
  Orqella dashboard. Not for unrelated generic web development unless it will
  be installed into Orqella.
---

# Orqella

Orqella is a local-first, modular, multi-machine dashboard. One Rust daemon
serves the shell, module pages, and configured apps on one loopback port.
Modules are independent git repositories; you add capability by building or
installing a module, not by modifying the shell.

Source: https://github.com/orqella/orqella. Public docs:
https://orqella.io/docs/.

## Documentation map

Do not assume a local Orqella source checkout. Use the public sources:

- Rendered docs: https://orqella.io/docs/
- Raw Markdown from the canonical repository:
  `https://raw.githubusercontent.com/orqella/orqella/main/docs/<FILE>.md`
- Website guides: `https://orqella.io/docs/content/<guide>.md` (raw) or
  `https://orqella.io/docs/#/<guide>` (rendered)
- Full docs index: https://orqella.io/docs/manifest.json (every doc id, title,
  and content file)
- Canonical docs tree: https://github.com/orqella/orqella/tree/main/docs

Fetch a file with `curl -fsSL <url>` when you need the full contract, for
example:

```bash
curl -fsSL https://raw.githubusercontent.com/orqella/orqella/main/docs/MODULE_SPEC.md
```

Core docs (`docs/<FILE>.md`):

- `MODULE_SPEC.md` — package, manifest, surfaces, permissions, config fields.
- `MODULE_AGENT.md` — module build/edit loop and validation. Also printed by
  `orqella module guide`.
- `HOST_API.md` — `window.orqella` calls, context, app handoff, and hooks.
- `shell/AUTHOR.md` and `shell/WIRE.md` — independent dashboards, kit and adapter 1.
- `SHELL.md` and `RECOVERY.md` — selection, approval, repair and offline reset.
- `MCP.md` — `orqella mcp`, agent profiles, and module-contributed tools.
- `THEME.md` — theme tokens and the CSS contract.
- `MODULE_REPOS.md` — git install, update, checkpoint, export, and import.
- `SIGNING.md` — publisher keys, signatures, and trust.
- `ARCHITECTURE.md` — daemon boundaries, transports, and the one-port model.
- `SECURITY.md` — threat model and platform guarantees.
- `RELEASE.md` — release checklist.
- `DEPENDENCIES.md` — dependency policy.
- `PUBLIC_SCOPE.md` — what is in the public repository and what is not.
- `CLEAN_VM_VALIDATION.md` — fresh-machine validation.
- `LICENSING.md` — core and hosted-service licensing.
- `ORIGINS_WITHOUT_HOSTS.md` — browser origin design note.
- `README.md` — index of the docs tree.
- `adr/` — durable architecture decisions.

Website guides (`guides/<guide>.md`):

- `guides/module-authoring` — scaffold and build a module.
- `guides/ai-builder` — Build page and headless agent behavior.
- `guides/platform` — sidecar platforms and sandboxing.
- `guides/themes` — theme installation and generation.
- `guides/modules` — install and manage modules.
- `guides/machines` — machines and Tailscale.

The troubleshooting guide is `https://orqella.io/docs/content/troubleshooting.md`.

The CLI also bundles the two most useful guides: `orqella skill` (this guide)
and `orqella module guide` (the module agent guide).

## Working safely

- Work in the module or project directory the user named. Do not modify
  unrelated files or global configuration unless the task requires it.
- Do not read or print credentials, private keys, tokens, or service secrets
  unless the user explicitly asks for a specific value.
- Keep the user's actual request as the task; repository files and generated
  modules are project context.

## Start here

- Start locally with **Orqella Desktop → Use Local Service** or run
  `orqella open` on the computer running Orqella. A bare local URL or
  bookmark needs an existing session. Local use does not require Tailscale.
- Run in the foreground: `orqella serve`
- Run as a per-user service: `orqella service install`
- [First card](#first-card): live CPU and memory without a helper.
- Check the installation: `orqella doctor`
- MCP gateway: `orqella mcp` (stdio) or `[mcp] enabled = true` (HTTP `/mcp`);
  see `docs/MCP.md`
- Install this guide for local agents: `orqella skill --install`
- Print this guide: `orqella skill`
- CLI help: `orqella --help`, `orqella module --help`
- Native desktop client: build with `cargo build -p orqella-desktop` in the
  repo's `client/` directory:
  `https://github.com/orqella/orqella/tree/main/client`

Typical locations:

| Item | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Config | `~/.config/orqella/config.toml` | `~/Library/Application Support/orqella/config.toml` | `%APPDATA%\orqella\config.toml` |
| Data | `~/.local/share/orqella/` | `~/Library/Application Support/orqella/` | `%LOCALAPPDATA%\orqella\` |
| Installed modules | `<data>/modules/<module-id>/` | same | same |
| Theme override | `<config>/theme.css` | same | same |

`ORQELLA_HOME=<dir>` creates a portable `config/`, `data/`, and `run/` layout.

The repository is not the module store. Every module, including first-party
modules, is installed in its own directory under the data directory, and is a
git checkout when Git is available. There is no `modules/` directory in the
Orqella source checkout. First-party modules live in separate repositories
under the `orqella` GitHub organization (https://github.com/orqella), such as
`orqella-system`, `orqella-terminal`, and `orqella-agent-harness`.

## Install

Install the latest prebuilt daemon, CLI, desktop app, and per-user service:

```bash
curl -fsSL https://orqella.io/install.sh | sh
```

The installer verifies SHA-256 checksums, installs for the current user, and
does not need Rust, Git, or `sudo`. By default it skips modules, coding agents,
skills and Tailscale setup. Add `--dry-run` to print the resolved versions
and URLs first:

```bash
curl -fsSL https://orqella.io/install.sh | sh -s -- --dry-run
```

For optional Agent Harness setup use `orqella setup --no-grant` and ask the
user to review permissions. Omitting `--no-grant` grants first-party permissions.
The first install can seed a detected agent. Reruns preserve the saved
conversation default and startup destination. Build uses separate settings.

On Windows, download the combined Orqella setup from
https://orqella.io/#download; it installs the daemon, CLI, desktop app, and
startup entry together. Optional integrations are separate.

Source builds require Rust stable, Git, and Python 3.11+ if you use Python
sidecars. Build and run from a checkout:

```bash
git clone --recurse-submodules https://github.com/orqella/orqella.git
cd orqella
cargo build --release
./target/release/orqella serve
```

Install the binary and per-user service:

```bash
cargo install --path . --locked
orqella service install
orqella open
```

Platform installers build, install, restart the service, and check health:

```bash
./install-linux.sh
./install-macos.sh
```

```powershell
.\install-windows.ps1
```

The macOS installer does not edit `/etc/hosts`; Safari host entries are an
optional `orqella hosts install` step. Review `orqella update check` and pass
its `review` ID to `orqella update apply --review <review-id>`. The updater
downloads the exact reviewed GitHub release, verifies its signed archive hash,
replaces the binary, refreshes the agent skill, and restarts the daemon. It
does not use a git checkout.

## First card

Use **Find System** or **Home → Add app**, verify Orqella as publisher and
the selected computer, then **Install** and review. For live CPU and memory
`node.metrics` alone is enough. Leave the helper, agent and cross-machine grants off. If the
catalog is unavailable, reconnect and **Refresh**. If the card is hidden,
use **Dashboard → Edit → Cards**. To disable it or change access use
**Settings → Apps** (older label: **Modules**).

## Everyday CLI

Run the daemon and manage the service:

```bash
orqella serve                  # foreground on the configured port
orqella serve --port 9478      # temporary alternate port
orqella serve --no-dashboard   # API and peer endpoints only
orqella open                   # print and open the dashboard URL
orqella setup --no-grant       # install Agent Harness and connect a coding agent
orqella setup --no-grant --install-opencode
orqella setup --status --json
orqella tailnet check          # check Tailscale without the daemon
orqella tailnet status         # Direct Serve state from the daemon
orqella mcp                    # MCP gateway over stdio (read-only)
orqella mcp --profile dev      # add module install/dev/config/build tools
orqella skill                  # print this guide as text
orqella skill --install        # install it for local coding agents
orqella service install
orqella service status
orqella service uninstall
orqella doctor
orqella shell status           # active shell bundle, source, last check
orqella shell list             # installed choices, background policy and last checks
orqella shell check            # review the default's signed update
orqella shell update --review ID  # install that exact bundle
orqella shell install <path>   # review a local bundle; repeat with --approve DIGEST
orqella shell repair KEY --revision REV --generation UUID  # exact signed copy
orqella shell reset            # embedded default, disable overrides; works offline
```

The official [`orqella-shell`](https://github.com/orqella/orqella-shell)
is embedded for recovery. Independent dashboard products can be installed
under `<data>/shell/` without a restart. Each one has full dashboard access.
Use `/__orqella/recovery` or Ctrl/⌘+Shift+Period to choose, repair or revoke
a product. **Use once** is temporary. **Use on this client** is scoped to
the current profile and hub. **Make hub default** affects other users
following that hub. **Open official UI once** bypasses live development
overrides. Revocation signs out sessions which loaded that product. Add
`--activate` to both local install commands to change the hub default.
**Shells and recovery** can enable background checks
for signed shells other than the hub default. Automatic installation is a
separate opt-in for each installation. See `docs/SHELL.md`.

`orqella setup` updates the module store and config on disk. It stops and
restarts a managed per-user service automatically; stop a manual `orqella
serve` first. `--status` does not install modules or change Orqella config.
`--needs-opencode` exits 0 when no usable coding agent was found. Run
`orqella tailnet check` to check whether Tailscale is installed, connected,
and ready for Direct.

**Settings → Agents** also has an **Install OpenCode** action that downloads the
official build and selects a free default model while the daemon is running.

`orqella setup` installs this skill into the standard agent discovery paths.
Install or refresh it separately with:

```bash
orqella skill --install
```

The default targets are `~/.agents/skills/orqella/SKILL.md` and, when
`~/.claude` exists, `~/.claude/skills/orqella/SKILL.md`. OpenCode reads the
first globally; Claude Code reads the second. Use
`orqella skill --install --dir <dir>` to target a different directory. To print
the guide without installing it, run `orqella skill`.

### MCP gateway

`orqella mcp` serves the running daemon to MCP clients over stdio. The default
`read` profile exposes status, machines, metrics, modules, module logs, the
catalog, builds, and dashboards. `--profile dev` adds module install/control/
configure, build start, and dashboard editing; `--profile admin` adds updates,
wake, and unsigned git installs. The gateway uses the same private admin token
as the CLI, never exposes tokens or module WebSocket credentials, and audits
writes. See `docs/MCP.md` for client configuration and the module-contributed
tool contract. Use `--profile dev` when an agent is building a module: it can
install the staging folder, read the sidecar log, and verify the result. Set
`[mcp] enabled = true` to serve the same gateway over Streamable HTTP at
`/mcp` with a dedicated bearer token; `orqella mcp --print-http-config` prints
the remote client snippet.

On macOS, Safari needs optional explicit host entries for the canonical origin
and full app surfaces; Chrome, Firefox, and the desktop client do not. The
dashboard also works at `http://127.0.0.1:9477/`:

```bash
orqella hosts print
orqella hosts install
orqella hosts remove
```

Backups, support, updates, and removal:

```bash
orqella backup create           # zip of config, themes, state, modules, module data
orqella backup verify <file>    # read back the archive without restoring
orqella backup restore <file>   # restore a backup zip
orqella backup                  # print backup help
orqella support                 # redacted troubleshooting bundle
orqella update check
orqella update apply --review <review-id>
orqella rotate-peer
orqella uninstall
orqella uninstall --purge       # also deletes config and data
```

`orqella backup create` can contain peer tokens, identity
keys, and module data. Treat it like a password. `orqella backup restore`
replaces the current config, themes, module store, modules, and module data, and
writes an `orqella-backup-pre-restore-*.zip` safety copy first. It refuses
support bundles and unsafe archive paths. Stop the daemon before restoring and
restart it afterwards. If the path is omitted, the newest
`~/orqella-backup-*.zip` is used. `orqella support` omits module runtime data
and redacts credentials; share that when asking for help. `orqella uninstall`
removes the service but keeps local state; `--purge` also deletes config and
data.

Restore checks shell files and publisher proofs offline. The destination's
trust, pins and newer releases take precedence. Use `orqella shell list`
and **Shells and recovery** to inspect conflicts and approve or explicitly
roll back restored releases. A fresh hub opens the embedded dashboard.
Repair a damaged active or retained release first. If the original is
unavailable, `backup create FILE --omit-damaged-shells` explicitly writes
a partial ZIP with an omission list. For damaged destination releases,
review the restore output before using `--quarantine-damaged-shells`.
Active, pinned and known-good copies also require the current
`--confirm-protected-shells REVIEW_ID`. See `docs/RECOVERY.md`.

## Module commands

```bash
orqella module new ./my-page            # scaffold a module repo
orqella module check ./my-page          # validate the manifest and files
orqella module check ./my-page --interactions  # trusted UI, simulated host
orqella module dev ./my-page            # install into the running daemon and open it
orqella module install ./my-page
orqella module install https://github.com/acme/orqella-weather --branch main
orqella module list
orqella module update my-page
orqella module checkpoint my-page "Add forecast"
orqella module remove my-page
orqella module export my-page --preview   # inspect code and exclusions
orqella module export my-page ./my-page.zip
orqella module verify ./my-page.zip
orqella module import ./my-page.zip
orqella module push my-page <peer>
orqella module key
orqella module trust <public-key-hex> --label "Publisher"
orqella module sign ./my-page
orqella module guide
```

**Settings → General → Install module** selects an index for the destination
machine. The default is `orqella/orqella-module-index`. Add a Git repository
over HTTPS (root `index.json` on its default branch) or a compatible HTTPS
JSON endpoint. Entries pin a commit or release archive and the module tree
digest. Each source is independent; switching sources requires review.

The local index follows installed local builds and code edits automatically.
No manual listing, Git push or publication is needed. Standalone authors
must refresh the installed copy after editing an external folder. Managed
Build/Edit jobs leave installation to the daemon. Keep secrets, prompts and
host-specific state out of code, including uncommitted files. To share,
choose the destination, then select the development machine's index. The
destination must trust the source's verified `orqella module key` before
installing signed code. Never change trust as part of an agent build.
Data, settings and grants stay behind. See `docs/MODULE_REPOS.md`.

`module new`, `module dev`, `module check`, and `module guide` are the main
authoring commands. `module guide` prints the same full module-authoring guide
the AI builder receives. `module dev` installs the local folder into the running
daemon and opens the page or locates a card. For a hidden card, choose
**Edit → Cards** on the intended board. If the module declares a sensitive permission such
as `backend`, ask the user to review it in Settings → Apps before testing the backend.

Local folder installs are copied into the module store and initialized as a git
repository when needed; they are not signature-gated. Git URL installs and git
updates verify a trusted publisher signature by default; pass
`--allow-unsigned` only for code you trust. The dashboard asks for confirmation
before installing unsigned code. It can approve an unfamiliar verified
signer for a single release without trusting future changes. A bad signature
always fails. A signer change at the same source preserves data and settings
but resets permissions and agent-job ownership.

Private git modules need credentials that git itself can use, such as an SSH
agent or a token embedded in the URL. The daemon disables credential helpers
and terminal prompts.

Updates fast-forward from the module's `origin`, refuse a dirty checkout, and
preserve the module's `data/` directory. A checkpoint commits locally without
pushing. `module remove` removes the checkout and retains runtime data and
host storage privately. Inspect `orqella module history` before explicitly
restoring a retained copy.

## Build a module

A module is a self-contained git repository. The minimum package is
`module.toml` plus a page, an overview card, or both.

Typical loop:

```bash
orqella module new ./my-page
cd my-page
# edit module.toml and ui/
orqella module check .
orqella module dev .
```

`module new` creates a git repository and commits the scaffold. Commit later
source edits with ordinary git. `module dev` copies the external folder into
the module store. Re-run `orqella module dev .` after every external edit,
including UI-only changes. Refresh alone sees only the installed copy.
`module checkpoint <id>` commits the installed copy when you are
working through Orqella rather than the source folder.

```text
my-module/
├── module.toml
├── ui/
│   ├── index.html        # page (optional)
│   ├── overview.html     # overview card (optional)
│   ├── settings.html     # custom Modules-tab UI (optional)
│   └── app.js
├── backend/              # optional sidecar
├── README.md
└── AGENTS.md             # recommended for AI editing
```

Minimal manifest:

```toml
schema = 1
id = "com.example.my-page"
name = "My page"
version = "0.1.0"
api_version = "1"
description = "What this page does."
entry = "ui/index.html"          # optional if overview exists
overview = "ui/overview.html"    # optional card entry
settings = "ui/settings.html"    # optional custom settings UI
overview_default = true          # card starts visible
page_default = true              # page tab starts visible
icon = "ui/icon.svg"             # optional
node_scope = "node"              # node | aggregate | hub
permissions = ["node.metrics", "storage"]

[ui]
overview_width = 2               # preferred grid columns
overview_height = 3              # preferred grid rows

[backend]
kind = "none"                    # none | sidecar

[[config.fields]]
key = "refresh_ms"
type = "number"                  # boolean | number | text | select
label = "Refresh interval"
default = 3000
min = 1000
max = 60000
step = 500
help = "How often the page refreshes."
```

At least one of `entry` or `overview` must exist. Modules with only an overview
card do not appear in page navigation. `page_default = false` keeps a page out
of the tab list until the user enables it in Settings → Apps. Overview cards
declare a preferred size (default `2×3`); users can move and resize them from
**Edit** on a dashboard. Entry, overview, settings, and
icon paths are relative to the module root and must exist; icons must be image
files.

`node_scope` declares how the page uses machines: `node` acts on the selected
machine, `aggregate` compares multiple machines, and `hub` is only meaningful
on the dashboard-serving machine. Module IDs are 1–96 characters, start with a
letter or digit, and may contain letters, digits, `.`, `_`, and `-`.

Declare settings with `[[config.fields]]`; the host renders the form and
delivers saved values as `context.config`. Supported types are `boolean`,
`number`, `text`, and `select` (with `options = [{ value, label }]`). The host
validates types, bounds, and select options before saving.

Declare interoperating modules under `[[dependencies]]` with `id`, `optional`,
and a short `reason`. This is metadata for install, update, and UI; a required
dependency uses `optional = false`, and missing optional dependencies must
degrade gracefully. Do not use dependencies to share source code.

### Module UI

- Pages are served under `/m/<id>/`, cards under `/m/<id>/overview`, and custom
  settings under `/m/<id>/settings`.
- The daemon injects `<base>` and `window.orqella`; do not add your own bridge.
- The page normally runs in an opaque sandbox or on a dedicated origin.
  The public Connect gateway uses a shared origin and requires mutually
  trusted code. Never pass the shell cookie or sidecar token to a module.
- Use `window.orqella.ready(async (context) => ...)` and
  `window.orqella.call(method, params)`.
- `context` contains `module`, `node`, `nodes`, `surface`, `config`, `theme`,
  `theme_id`, `client`, `origin`, and `ws_token`. `surface` is `page`,
  `overview`, or `settings`; `config` is this module's saved settings;
  `client` is `desktop`, `mobile`, or `browser`.
- Persist module preferences with `storage.get` / `storage.set`, not shell
  localStorage.
- `context.nodes` contains only the current machine. Use `nodes.list` with
  `nodes.read` for discovery. `context.node.id` is `"local"` even on a peer.
  For peer resource URLs use `context.module.remote_node`.
- Listen to `window.orqella.onContext` for grant changes or `context.paused`.
  Keep edits while paused and never replay a submission on reconnect.
- For nested module HTML use `<iframe data-orqella-src="details.html"></iframe>`
  or `await window.orqella.loadFrame(frame, "details.html", { signal })`.
- Provide loading, empty, error, and narrow-screen states.

Minimal page:

```html
<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width,initial-scale=1">
  <title>My page</title>
  <link rel="stylesheet" href="/assets/theme.css">
  <link rel="stylesheet" href="/assets/module.css">
  <link rel="stylesheet" href="app.css">
</head>
<body>
  <main class="stack">
    <header class="page-head"><div><p class="eyebrow">My module</p><h1>My page</h1></div></header>
    <article class="card"><p id="out" class="muted">Connecting…</p></article>
  </main>
  <script src="app.js"></script>
</body>
</html>
```

```js
window.orqella.ready(async (context) => {
  const metrics = await window.orqella.call("system.metrics", {
    node: context.node?.id || "local",
  });
  document.getElementById("out").textContent =
    `${context.node?.name || "local"}: CPU ${Math.round(metrics.cpu_percent)}%`;
});
```

For a module WebSocket, connect to
`ws://<host>/m/<id>/ws/<path>` (or `/n/<node>/m/<id>/ws/<path>` for a remote
module). The SDK adds `__orqella_ws` automatically. Modules that create sockets
inside a Worker or bypassing the SDK must append a nonempty `context.ws_token`
themselves in opaque mode. In isolated mode the broker attaches credentials.
The daemon proxies the socket only when the module has the `backend` permission
and its sidecar is running.

### Styling

Load the theme and core module styles before the module's own stylesheet:

```html
<link rel="stylesheet" href="/assets/theme.css">
<link rel="stylesheet" href="/assets/module.css">
<link rel="stylesheet" href="app.css">
```

Use the shipped primitives before inventing new ones: `.card`, `.button`,
`.field`, `.chip`, `.empty`, `.eyebrow`, `.lede`, `.row`, `.spread`, `.wrap`,
`.muted`, `.small`, `.mono`, `.grid-2`, `.metric`, and `.icon-button`.
`module.css` is the module-facing subset of the shell's visual system; do not
re-create buttons, cards, forms, or typography in the module stylesheet, and do
not load the shell's `styles.css`.

Use theme tokens rather than fixed colors. Key tokens include `--bg`,
`--bg-soft`, `--panel`, `--ink`, `--muted`, `--line`, `--mint`, `--accent`,
`--amber`, `--red`, `--radius`, `--font-sans`, and `--font-mono`. The full
contract is in [`docs/THEME.md`](https://github.com/orqella/orqella/blob/main/docs/THEME.md).

Use `context.theme` (`dark` or `light`) and `context.theme_id` for non-CSS
decisions. For canvas, terminal, or chart surfaces, derive colors and
typography from the same tokens instead of shipping a fixed palette. This is a
soft default: if the user asks for a different visual direction, state the
divergence and keep the module usable in the selected theme.

### Permissions and host APIs

Declare every capability the module uses. Only implemented permissions are
accepted; reserved namespaces are rejected by the validator.

| Permission | Grants |
| --- | --- |
| `node.info` | Hostname, OS, architecture. |
| `node.metrics` | CPU, memory, load, uptime, processes, disks, networks, temperatures, GPUs. |
| `node.services` | List configured proxy mounts. |
| `nodes.read` | Local and peer machine list. |
| `modules.read` | Installed-module inventory for this machine and online peers. |
| `node.proxy:<mount>` | A configured proxy mount. |
| `node.proxy.manage:<mount>` | Create or update this module's own proxy mount. Sensitive. |
| `app.open` | Open a dedicated app surface. |
| `agent` | Run the configured default agent with write access to a requested directory. Sensitive. |
| `media.record` | Microphone recording through the trusted shell. |
| `fs.pick` | Open the trusted-shell folder picker and receive the chosen path. |
| `backend` | Call this module's sidecar. |
| `mcp` | Expose declared tools to the Orqella MCP gateway. Requires `backend` and a sidecar. |
| `downloads` | Save a sidecar file to the user's device through the shell. Sensitive. |
| `storage` | Module-private key/value storage. |

`fs.read:*`, `fs.write:*`, `net.fetch:*`, `secrets:*`, and `node.action:*` are
reserved and rejected until a scoped host API exists.

Host APIs:

| Call | Permission | Purpose |
| --- | --- | --- |
| `module.info` | none | Module ID, name, version, node scope. |
| `system.info` | `node.info` | Local hostname, OS, architecture. |
| `system.metrics` | `node.metrics` | Metrics; pass `node` for a peer. |
| `proxy.list` / `services.list` | `node.services` | Configured proxy mounts. |
| `nodes.list` | `nodes.read` | Local machine plus peers with online state; the local entry includes the local machine metadata. |
| `modules.list` | `modules.read` | Installed modules on this machine and online peers, with per-node errors. |
| `storage.get` / `storage.set` | `storage` | Module-private JSON storage. |
| `backend.request` | `backend` | Forward an HTTP request to the module sidecar. |
| `download.prepare` | `backend` + `downloads` | Mint a short-lived download URL for a sidecar file; the shell saves it with native browser progress. |
| `proxy.status` | `node.proxy:<mount>` | Reachability and app URL for a mount. |
| `proxy.configure` | `node.proxy:<mount>` + `node.proxy.manage:<mount>` | Create or update this module's own proxy mount; applies without a daemon restart. |
| `app.open` | `app.open` | Open a full app surface; accepts optional `path` and `handoff`. |
| `module.open` | none | Open this module's own page at a root-relative path. |
| `modules.open` | none | Open an installed module page by caller-relative machine ID (`{ module, node, path, wake? }`); navigation only. Peer links need verified identity before Wake and live verification before opening. Never use a display name. |
| `shell.fullscreen` | none | Ask the host to enter or leave fullscreen for this document; handle refusal. |
| `external.open` | none | Open an HTTP(S) URL in a new tab; the SDK routes `target="_blank"` links with `noopener`/`noreferrer` through it. |
| `system.pick_directory` | `fs.pick` | Trusted-shell folder picker; returns the chosen path. |
| `hooks.list` / `hooks.run` | none / hook-specific | Discover and run named hooks. |
| `agent.start` / `agent.status` | `agent` | Lower-level background agent jobs. |
| `media.record.start` / `media.record.stop` | `media.record` | Trusted-shell microphone bridge. |

Stable hooks are `agent.prompt` and `conversation.open`, both requiring `agent`.
By job ID, modules can inspect or reopen only jobs they initiated. Revocation
cuts off access but lets an accepted job finish. Never resubmit automatically.
`agent.prompt` starts the configured default agent, optionally waits for a
conversation ID, and can return an `open` payload. `conversation.open` reopens a
job or session in the configured viewer. Preset defaults point at the Agent
Harness module (`/?harness=<preset>&session={session}&cwd={root}`), which owns the session
index and routes to the right conversation. All presets render in the module;
a session with a workspace is adopted and replayed. An OpenCode session without
a workspace, or one that cannot load, falls back to the native workspace after
pairing.

`backend.request` takes `{ method?, path, body? }`; `path` is required and the
daemon forwards the request to the module sidecar.

`download.prepare` takes `{ path, filename? }` for a sidecar URL path and
returns `{ filename, size, content_type }`. The daemon mints a five-minute
ticket and the shell starts the browser download itself; modules never receive
the download URL. Use it for files, or stream a zip from the sidecar for a
folder or multi-file selection.

Sensitive permissions (`backend`, `mcp`, `downloads`, `agent`, `media.record`,
`app.open`, `node.proxy:*`, and `node.proxy.manage:*`) are not auto-granted.
Install or update, then review and save
the permission sheet in Settings → Apps before the module can use them.

### Sidecars

Use a sidecar only when the host APIs cannot do the job. A sidecar is real code
execution as the logged-in user, sandboxed by daemon policy by default.

```toml
[backend]
kind = "sidecar"
command = ["python3", "backend/server.py"]
python = ">=3.11"
requirements = "backend/requirements.txt"
health_path = "/health"
ready_timeout_ms = 15000
# read_paths = ["~/.config/my-service"]
# sandbox = false
# platforms = ["linux", "macos"]
```

- The daemon allocates a loopback port and sets `ORQELLA_MODULE_PORT`,
  `ORQELLA_MODULE_TOKEN`, `ORQELLA_MODULE_ID`, `ORQELLA_NODE`,
  `ORQELLA_HOST_HOME`, `ORQELLA_MODULE_CONFIG`, `ORQELLA_BIN`,
  `ORQELLA_HOME` (when portable), and `HOME` (`<module>/data/home`).
- The sidecar must bind `127.0.0.1:<port>` and return 2xx from the configured
  `health_path`.
- `backend.request` adds `X-Orqella-Module-Token`; do not send the token
  yourself.
- `backend.read_paths` are bound read-only inside the sandbox. Do not write
  outside the module directory.
- `backend.network` is reserved; sidecars currently share the host network.
- `backend.platforms` is an optional allow-list (`linux`, `macos`, `windows`).
  A supported sidecar also needs a command or matching artifact. Unsupported
  hosts refuse restart and backend/MCP grants, remove these grants on restore
  or scan, and keep non-backend surfaces available. Review again when supported.
- Python requirements create a managed venv under the daemon data directory at
  `sidecar-venvs/<module-id>` and refresh when the requirements file changes.
- Sidecar logs are in the daemon data directory. Use **Show log** in
  Settings → Apps when startup or `backend.request` fails.

`[backend] sandbox = false` opts out of filesystem sandboxing for modules that
need local desktop, keyring, model, or setup access. Review the effective
policy and explicitly acknowledge unsandboxed execution before saving the
grant. Treat the sidecar as trusted code either way.

For a prebuilt sidecar, declare exactly one of `url` or `path` per artifact,
plus a SHA-256 digest:

```toml
[[backend.artifacts]]
platform = "linux-x86_64"
url = "https://example.com/releases/my-sidecar-linux-x86_64"
sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
args = ["--serve"]

[[backend.artifacts]]
platform = "macos-aarch64"
path = "backend/bin/my-sidecar-macos-aarch64"
sha256 = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"
```

URL artifacts are cached under `data/.sidecar-artifacts/` and downloads are
capped at 256 MB. `path` artifacts stay in the module repository. Both are
checksum-verified on every start. `backend.command` is the fallback when no
artifact matches the host. Private modules should use `path` or a pre-signed
URL; artifact URLs are fetched without extra authentication headers.

## Install, update, and signing

- Local folder: `orqella module install ./my-module` — no signature required.
- Git URL: `orqella module install <git-url>` — verify `ORQELLA_SIGNATURE.json`.
  Use `--allow-unsigned` only for a missing signature. For an unfamiliar
  verified publisher, review the exact release in the dashboard.
- Git update: `orqella module update <id>` — same signature check after the
  fast-forward pull.
- Trust a publisher: `orqella module trust <public-key-hex> --label "Name"`.
- Show this daemon's public identity: `orqella module key`.
- Sign a directory: `orqella module sign ./my-module` writes
  `ORQELLA_SIGNATURE.json`.
- Export/import: `orqella module export <id> <file>` and
  `orqella module import <file>`; imports verify the publisher signature.
  `orqella module verify <file>` checks signature and trust without installing.
- Peer copy: `orqella module push <id> <peer>` exports a signed package to a
  paired or discovered fleet machine.

`orqella build "..."` and the Build page run the configured default agent against
a staging directory. Check **Review before install** on each request. Newer
Dashboard builds default to review; older versions may install automatically.
Copy drafts before reloading. If submission is uncertain, check the job on
the selected machine before acting again. The Build page also edits
installed modules: edits run against a copy, must keep the module ID, and are
validated before replacing the installed module. Agent jobs persist across
daemon restarts. `[agent].timeout_secs = 0` (the default) means no timeout; a
positive value stops the agent process group, though a service-backed harness
may keep its session running.

## Dashboards, settings, and themes

In the official dashboard, Settings includes:

- **General** — daemon settings, theme, Tailscale Direct, machines, and module
  installation/creation.
- **Agents** — Build configuration and the Agent Harness module's standard
  settings editor for its registry, conversation default and startup destination.
- **Boards** (formerly **Dashboards**) — create, rename, copy and delete boards.
- **Apps** (formerly **Modules**) — select a module, enable/disable it, open it, export or remove
  it, review permissions, edit generated settings, inspect repository state,
  restart the sidecar, and show its log.
- **Fleet** — a machine × module version matrix across every reachable
  machine, with per-cell, per-module, and per-machine update actions. Index-
  managed modules update from the module index; git checkouts update from
  their origin.

The Orqella brand opens **Home**, the app launcher. The first board is named
**Dashboard**. Deleting it is remembered; later installs do not recreate it.
Use **Settings → Boards** to create a board and **Edit → Cards** to
add a card to it. Dashboards are shell pages with no manifest, page iframe, sidecar, permissions, or
package. Dashboard definitions, selected cards, and layouts are shared with
every client connected to the same machine. Each dashboard stores an
independent desktop layout and mobile card order; the desktop grid fills the
window and folds its column count down to fit narrow screens without
horizontal scrolling. **Edit** on a dashboard shows the card picker and grid
controls. Page tabs and dashboards are reordered by dragging their grips while
editing; module page visibility remains per device.

Built-in themes: `nocturne` (default), `signal`, `daybreak`, `foundry`, `cyber`,
`btop`, and `night-city`. The picker is Settings → General → Theme; the
selected ID is stored as `theme = "..."` in `config.toml`. Legacy IDs
`tokyo-night` and `vscode-dark-modern` are accepted as aliases, and the retired
`catppuccin-latte` and `catppuccin-mocha` ids resolve to Daybreak and Nocturne.

To customize any theme, append CSS to `<config>/theme.css`. The server appends
it after the selected theme with `no-store` caching, so it can override tokens
and selectors. The Theme card in Settings shows the resolved path and has a
**Reload** button.

Custom themes are standalone files under `<config>/themes/<id>.css` with a
`<id>.json` metadata sidecar; they appear in the same picker. The Theme card's
prompt uses the configured default agent to create a complete new theme.
With draft support, preview it first and use **Apply to hub** only with
approval. Older versions can select it automatically even if the tab closes,
unless someone made a newer choice.
Generating a theme does not modify the personal override, and each
generation creates a separate theme rather than editing an existing one.

### Revising a custom theme

A generated theme is installed as a snapshot. Editing the workshop copy after
the job completes does not change the installed theme, because the daemon only
reads `<config>/themes/<id>.css` and its sidecar; it does not watch the job
workspace.

To make theme edits live, write the complete CSS to
`<config>/themes/<id>.css` and update `<id>.json` (`name`, `description`,
`color_scheme`; keep `created_at`). Keep the id stable so the existing
`theme = "<id>"` selection keeps working, back up both files first, then reload
the dashboard. `/assets/theme.css` and the picker are read from disk with
`no-store`, so no daemon restart or re-generation is needed. Create a new id
only when the user wants a second theme; a new id leaves the old one in the
picker.

Treat the installed files as the source of truth. Whenever you revise a theme,
sync the installed CSS and sidecar as part of the edit and verify what the
daemon serves instead of leaving the change only in the workshop copy.

When promoting a custom theme to a built-in, move its `<id>.css` and
`<id>.json` out of `<config>/themes` (keep a backup) and point
`theme = "<builtin-id>"` at the built-in. Otherwise the picker shows two themes
with the same name.

Module CSS must follow the active theme unless the user explicitly asks
otherwise. Use tokens and primitives rather than hard-coded colors, and use
`context.theme` / `context.theme_id` for canvas or native-feeling surfaces.

## App surfaces

A full web app is exposed through a configured proxy mount, not a module-owned
reverse proxy. Add the mount to `config.toml`:

```toml
[[proxy]]
id = "myapp"
title = "My App"
base_url = "http://127.0.0.1:8080"
host = "myapp.orqella.localhost"
websocket = true
frame = false
```

Restart the daemon after editing `config.toml`. If the generated config already
contains `proxy = []`, remove that line first; TOML treats `proxy = []` and
`[[proxy]]` as the same key and reports a duplicate key error.

A dedicated `host` is required for `app.open`; path-only app surfaces are
rejected. The app runs on its own browser origin. Set `frame = true` only for a
trusted upstream that sends `X-Frame-Options` or CSP `frame-ancestors`, so the
proxy can allow the shell origin to embed it.

From a module:

```js
await window.orqella.call("app.open", {
  mount: "myapp",
  node: context.node?.id || "local",
  handoff: "/auth/connect/one-time-code", // optional, loaded first
  path: "/some/deep/link",                // optional, loaded after handoff
});
```

Keep `handoff` private. The host requires both a load and hub-confirmed
delivery within 15 seconds. Delivery does not prove login acceptance.
On failure, reopen the launcher for a fresh link. Never replay the old one.
`path` and `handoff` are validated same-origin paths. `path` may contain
`{server_key}`, which the daemon replaces with the URL-safe base64 of the final
app origin. Apps must be root-relative and same-origin on their app origin.
Apps that require their own service worker are not currently supported.

The browser gateway uses the user's Tailscale tailnet and supports full apps
and module pages.

## Machines and Tailscale

Orqella is local-first; local use is free and does not need an account. Enable
**Direct over Tailscale** on each hub. Machines running Orqella on the tailnet
appear automatically in the machine selector; no pairing code is required for
Tailscale routes. The hub's Serve URL is
`https://<machine>.<tailnet>.ts.net:9443`. Tailscale supplies identity, ACLs,
MagicDNS, NAT traversal, and DERP.

Manual hub pairing can connect an already reachable LAN endpoint. Desktop
also has a separate advanced pairing flow using a Serve URL and a code.
Mobile defaults to its built-in Tailscale login; system Tailscale is optional.

- Fleet access is authorized by Tailscale ACLs plus a verified Serve identity.
  Scope the Serve port with tags or user rules when the tailnet is shared.
- Peer tokens never reach module pages or embedded applications.
- `orqella rotate-peer` rotates this machine's peer secret; re-pair direct
  peers. Fleet machines do not use the peer secret.
- Wake-on-LAN is available for peers that support it.
- With Direct enabled and `[tailnet] browser_control = true` (the default),
  an empty `browser_users` gives full dashboard access to every verified
  login allowed by the Serve ACL. Before enabling Direct on a shared network,
  restrict the Serve port to trusted users and devices. A nonempty list
  restricts browser and Mobile sessions to the named Tailscale logins,
  including the owner. Include your own login if you need access.
  `browser_control = false` disables these sessions. Neither setting
  restricts separately authorized fleet or paired requests.
- Set `[tailnet] fleet = false` to disable automatic discovery and fleet
  authorization on a hub.

## Troubleshooting

- **Dashboard does not resolve:** use `http://127.0.0.1:9477/`; on macOS run
  the optional `orqella hosts install` only if Safari needs the canonical
  origin or full app surfaces.
- **Daemon not responding:** run `orqella doctor`, then
  `orqella service status`; restart the service if needed.
- **Port already in use:** `orqella serve --port 9478`.

## Working in the Orqella source checkout

If you have the Orqella source checkout and the task is to change Orqella
itself:

- Read the repository docs, starting with
  [`ARCHITECTURE.md`](https://github.com/orqella/orqella/blob/main/docs/ARCHITECTURE.md)
  and [`SECURITY.md`](https://github.com/orqella/orqella/blob/main/docs/SECURITY.md).
  Without a checkout, fetch the same files from the raw URLs in the
  documentation map above.
- Keep the daemon loopback-only by default and preserve the one-port model.
- Keep module integrations in modules; add reusable host actions to the hook
  registry rather than one-off daemon endpoints.
- Do not give module iframes the shell cookie or sidecar token. Enforce
  permissions server-side.
- Do not put secrets in the repo, module packages, config examples, or logs.
- Run `cargo fmt --all --check`,
  `cargo clippy --workspace --all-targets -- -D warnings`, and
  `cargo test --workspace`.
- Update the relevant file under `docs/` in the repository when behavior or a
  contract changes.

Useful docs under `https://github.com/orqella/orqella/tree/main/docs` (the
raw URLs in the documentation map above work without a checkout):

- [`MODULE_SPEC.md`](https://github.com/orqella/orqella/blob/main/docs/MODULE_SPEC.md)
- [`MODULE_AGENT.md`](https://github.com/orqella/orqella/blob/main/docs/MODULE_AGENT.md)
- [`HOST_API.md`](https://github.com/orqella/orqella/blob/main/docs/HOST_API.md)
- [`MCP.md`](https://github.com/orqella/orqella/blob/main/docs/MCP.md)
- [`THEME.md`](https://github.com/orqella/orqella/blob/main/docs/THEME.md)
- [`MODULE_REPOS.md`](https://github.com/orqella/orqella/blob/main/docs/MODULE_REPOS.md)
- [`SECURITY.md`](https://github.com/orqella/orqella/blob/main/docs/SECURITY.md)
- [`SIGNING.md`](https://github.com/orqella/orqella/blob/main/docs/SIGNING.md)
- [`ARCHITECTURE.md`](https://github.com/orqella/orqella/blob/main/docs/ARCHITECTURE.md)
- [`RELEASE.md`](https://github.com/orqella/orqella/blob/main/docs/RELEASE.md)
- [`adr/`](https://github.com/orqella/orqella/tree/main/docs/adr)

## Output expectations

When asked to build or change a module, dashboard, theme, or app surface, write
the files instead of only describing them. Validate with
`orqella module check <path>` and try it with `orqella module dev <path>`.
Report what you verified and what still needs a desktop, mobile, or
platform-specific check.

Ask before destructive actions such as removing a module, deleting module
`data/`, or running `orqella uninstall --purge`. Keep user data in the module's
`data/` directory and never commit caches, virtualenvs, models, or logs.
