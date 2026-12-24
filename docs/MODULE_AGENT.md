# Build an Orqella module

Build or edit the requested module in the current directory. Put `module.toml`
at the root. For an edit, keep the module ID and preserve the published contract.

In a managed Build or Edit job, the daemon supplies the request privately and
owns validation, the Git checkpoint and installation. Do not commit, install,
deploy, run a development install, or call an installation tool, even if another
guide suggests it. Read and preserve project instructions such as `AGENTS.md`.
Keep the request, conversation and job instructions out of the module.

If the Orqella skill is available, load it before starting. It covers the CLI,
the full manifest and host API contracts, themes, module repositories, and the
public documentation map. This file is the module-specific build guide.

## Build for the local index

Orqella automatically lists installed local builds and customized code in
**Settings → General → Install module → Local modules**. The next refresh
reads the installed copy, including edits; an uninstalled working directory
is not indexed. A managed job needs no publication step. Do not edit an
index, publish to Git, change trust, or push code to another machine as
part of a build.

Keep the ID stable, bump the version for a release, and declare the actual
supported platforms. Use relative paths and configurable machine-specific
values. A trusted peer can request a signed copy of the code, including
uncommitted files. Keep credentials, personal files, prompts and host paths
out of it; put runtime state under `data/`. Settings, runtime data and grants
do not travel. To share, the user selects the **destination** machine and
chooses the development machine's index there, then reviews the code and
permissions. See `docs/MODULE_REPOS.md`.

## What you are building

An Orqella module is a self-contained dashboard page. It must work without modifying the Orqella daemon.

The minimum package is:

```text
module.toml
ui/index.html
```

A module may instead provide `ui/overview.html` as an overview card, or both a page and a card. The page gets a navigation entry; the card can appear on any dashboard. Home is the shell's built-in app launcher, not a dashboard. The page may load local CSS and JavaScript from `ui/`. A sidecar backend is optional and should be used when the page needs real server-side work that the host APIs do not provide.

## Rules

- Keep all files inside this staging directory.
- In a managed job, do not read or write outside this directory.
- Do not add secrets.
- Do not assume a specific user, hostname, port, or operating system.
- Use the `window.orqella` SDK for host access. Do not try to read the dashboard's cookies.
- Declare every host permission you use in `module.toml`.
- Prefer static HTML/CSS/JS. A sidecar must be explicitly configured.
- If a Python sidecar needs packages, declare `backend.python` and
  `backend.requirements`; Orqella creates and maintains the virtual environment.
  Do not assume global `pip` packages or a system Python version. Keep pure
  standard-library modules portable across supported Python versions.
- Declare `backend.platforms` when the sidecar depends on platform tools (for
  example PipeWire, systemd, or a desktop shell). Do not claim cross-platform
  support you have not implemented.
- The page must be useful on a narrow phone screen as well as a desktop.
- If the page needs data from another machine, accept the node from `orqella.context` or let the shell choose it. Do not hard-code a machine name.
- Start from the core Orqella visual system. Link `/assets/theme.css`, then `/assets/module.css`, then your own stylesheet. Use the shipped primitives (`.card`, `.button`, `.field`, `.chip`, `.empty`, `.row`, `.muted`, `.small`, `.mono`, `.grid-2`, `.metric`, `.icon-button`) before adding module-specific styles. This is a soft default: the user may ask for a different visual direction, and you may override a primitive when core does not provide an appropriate style. State the divergence.
- Respect `context.theme`/`context.theme_id` for non-CSS decisions. For canvas or terminal surfaces, derive colors and typography from the same tokens (`--bg`, `--ink`, `--mint`, `--font-mono`) instead of hard-coding a palette.
- If the module integrates with another Orqella module, declare it under
  `[[dependencies]]` with `id`, `optional`, and a short `reason`. Do not assume
  the dependency is installed; handle a missing optional dependency gracefully.
  Do not use dependencies as a source-code sharing mechanism.
- Keep runtime data in `data/`; it is ignored. Do not commit caches, virtualenvs, model downloads, or logs.

## module.toml

```toml
schema = 1
id = "com.example.my-page"
name = "My page"
version = "0.1.0"
api_version = "1"
description = "What this page does."
entry = "ui/index.html"      # optional if overview is present
overview = "ui/overview.html" # optional card entry
settings = "ui/settings.html" # optional custom Modules-tab UI
overview_default = true       # whether the card starts visible
page_default = true           # whether the page tab starts visible
icon = "ui/icon.svg"
node_scope = "node"           # node | aggregate | hub
permissions = ["node.metrics", "storage"]

[ui]
surface = "page"              # page | app
overview_width = 2            # preferred card width in grid columns
overview_height = 3           # preferred card height in grid rows
# frame_origins = ["https://www.youtube-nocookie.com"]  # opt-in HTTPS embeds

[backend]
kind = "none"                 # none | sidecar

[[config.fields]]
key = "refresh_ms"
type = "number"               # boolean | number | text | select
label = "Refresh interval"
default = 3000
min = 1000
max = 60000
step = 500
```

Module settings are declared with `[[config.fields]]` and render automatically on the Settings page. Read the saved values from `context.config`; do not hard-code user preferences. A module must define `entry`, `overview`, or both.

To embed a third-party page such as a video player, declare the exact HTTPS origins in `ui.frame_origins`. The daemon adds them to the module document's CSP `frame-src`; paths, wildcards, and credentials are rejected. Load the provider only after a click, and keep an external link as a fallback.

Overview cards should declare a preferred size with `ui.overview_width` and `ui.overview_height` in dashboard grid cells (default `2x3`). Size the card for its normal content so it does not need an internal scrollbar; a dashboard uses this as the starting size, and users can move and resize cards from **Edit** on any dashboard. Cards keep their positions; dropping one over occupied cells pushes the displaced cards to the next free slots, and empty cells stay empty. Page and dashboard tabs are reordered by dragging their grips in the sidebar (or the mobile menu) while editing. Dashboard definitions, visible cards, and layouts are shared by every client of the daemon. Each dashboard keeps a desktop layout and a separate mobile order, and the desktop grid folds down to fit narrow windows without horizontal scrolling. Additional dashboards are created in **Settings → Boards**; they use the same cards and are not modules. A fresh daemon seeds a deletable **Dashboard** that shows installed overview cards, and later module installs appear there automatically while `overview_default` is true. Deleting that dashboard stops the automatic population.

### Node scope

- `node`: the page acts on the machine selected in the dashboard.
- `aggregate`: the page compares or combines multiple machines.
- `hub`: the page is meaningful only where the dashboard is served.

### Permissions

Only ask for what you use:

| Permission | Meaning |
| --- | --- |
| `node.info` | Hostname, OS, architecture. |
| `node.metrics` | CPU, memory, load, uptime, process count, disks, networks, temperatures, and GPUs where available. |
| `node.services` | List configured proxy mounts. |
| `nodes.read` | List local and peer machines. |
| `modules.read` | List installed modules on the local machine and online peers. |
| `storage` | Module-private key/value storage. |
| `backend` | Talk to this module's sidecar. |
| `node.proxy:<mount>` | Use a configured proxy mount such as `myapp`. |
| `node.proxy.manage:<mount>` | Create or update this module's own proxy mount. Sensitive. |
| `app.open` | Ask the shell to open a dedicated app surface. |
| `agent` | Run the configured default agent in a requested directory. Sensitive. |
| `mcp` | Expose declared tools to the Orqella MCP gateway. Requires `backend` and a sidecar. |
| `media.record` | Record microphone audio through the trusted shell. |

## The page or overview card

`ui/index.html` or `ui/overview.html` is served inside a sandboxed frame. The daemon injects the SDK automatically. Do not add your own `<script src="/sdk/...">`.

```html
<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width,initial-scale=1">
  <title>My page</title>
  <link rel="stylesheet" href="/assets/theme.css">
  <link rel="stylesheet" href="/assets/module.css">
  <style>
    body { margin: 0; background: var(--bg); color: var(--ink); font: 15px var(--font-sans); }
    main { padding: 28px; max-width: 1000px; margin: auto; }
  </style>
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

## Host API

### `system.info`

Returns local host metadata. Requires `node.info`.

### `system.metrics`

Params: `{ node?: string }`. Returns CPU, memory, load, uptime, process count, OS and kernel information. Requires `node.metrics`.

### `nodes.list`

Returns the local machine and configured peers with online state. Requires `nodes.read`.

### `modules.list`

Returns installed modules for the local machine and every online peer. Requires
`modules.read`. Each entry includes `node`, `node_name`, `id`, `name`, `version`,
description, icon path, `has_page`, `has_overview`, `has_settings`, preferred
card size, and `enabled`. Offline peers are omitted; per-node failures appear in
`errors`. Use `storage` to cache the last inventory for offline machines.

### `module.open` / `modules.open`

`module.open` opens this module's own page. `modules.open` opens any installed
module page on a machine: `{ module, node, path, wake? }`. Both take a
root-relative `path` and neither grants access to the other module's data.
`modules.open` fails for a missing, disabled, or page-less target. Pass
`wake: true` to allow a cancellable wake for an offline machine. Use the ID
from the module's own inventory. Peer links need a shared verified machine
identity before Wake and live verification before opening. Display names
are never a fallback. Offer manual selection if verification fails.

### `external.open`

Opens an HTTP(S) URL in a new browser tab from the trusted shell, outside the
module frame's sandbox. Params: `{ url }`. The SDK exposes it as
`window.orqella.openExternal(url)` and routes `target="_blank"` links that
declare `rel="noopener"` or `rel="noreferrer"` through it automatically.

### `storage.get` / `storage.set`

Params: `storage.get { key }`, `storage.set { key, value }`. The store is private to this module. Requires `storage`.

### `backend.request`

Params: `{ method?, path, body? }`. Calls this module's sidecar. Requires `backend` and a sidecar backend. The host adds the sidecar module token; do not send one yourself.

### `proxy.status` / `app.open`

Params: `{ mount, node? }`. Use a declared `node.proxy:<mount>` permission for status. `app.open` asks the shell to show a full app surface; it requires `app.open` and accepts optional `node`, `path`, and `handoff` values.

If your module owns an app mount, declare
`node.proxy.manage:<mount>` and call `proxy.configure` from the module's
settings UI instead of asking the user to edit `config.toml`. Params:
`{ mount, base_url, title?, websocket?, frame? }`. The host is always
`<mount>.<canonical-host>`; `frame` is for trusted upstreams that are meant to
be embedded.

If your module wraps a web app, use the configured proxy mount; do not add a
second reverse proxy or product-specific core route. The shell assigns an
isolated app origin from deployment config or a wildcard suffix, and the app
must be root-relative on that origin. Current browser app data uses the user's
Tailscale tailnet. Apps that require their own service worker are not supported yet.
Test the app surface on a dedicated origin, including any WebSocket/SSE flows.

`ready` runs once per page document. When a page opens an app surface, the
shell reloads that page the next time it is selected, so a launcher flow such as
"pair, then open the app" runs again on a fresh document.

## Sidecar backend

A sidecar is an ordinary local process started by Orqella. It is the default choice when the page needs to read files, call a non-HTTP API, run a command, or keep long-lived state.

```toml
[backend]
kind = "sidecar"
command = ["python3", "backend/server.py"]
health_path = "/health"
ready_timeout_ms = 15000
# read_paths = ["~/.config/my-service"]
# sandbox = false  # opt out of the sidecar sandbox
```

A sidecar can use a prebuilt executable for each host instead of an interpreter
command:

```toml
[[backend.artifacts]]
platform = "linux-x86_64"
url = "https://example.com/releases/my-sidecar-linux-x86_64"
sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
```

Private modules can ship their own binaries instead of using a public download
host:

```toml
[[backend.artifacts]]
platform = "linux-x86_64"
path = "backend/bin/my-sidecar-linux-x86_64"
sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
```

Use exactly one of `url` or `path`, plus the daemon's target names (`linux`,
`macos`, `windows`) and architecture (`x86_64`, `aarch64`, `arm`, `x86`).
Artifacts are checksum-verified on every start, marked executable, and run with
the artifact's `args`. If no artifact matches the host, `backend.command` is the
fallback. Keep `url` artifacts directly accessible without extra authentication
headers; use a public/internal host or a pre-signed URL.

The daemon sets:

- `ORQELLA_MODULE_ID`
- `ORQELLA_MODULE_PORT` — bind an HTTP server to `127.0.0.1:<port>`
- `ORQELLA_MODULE_TOKEN` — require it on every request via `X-Orqella-Module-Token`
- `ORQELLA_NODE`
- `ORQELLA_HOST_HOME`
- `ORQELLA_MODULE_CONFIG` — this module's saved settings as JSON
- `ORQELLA_BIN` — absolute path to the running daemon binary
- `ORQELLA_HOME` — the portable install root, when one is configured
- `HOME` — `<module>/data/home`, with legacy home directories migrated once

The sidecar must expose the configured `backend.health_path` (default `/health`) and return 2xx when ready. It runs as the logged-in user under the daemon sidecar policy. On Linux the daemon may use a read-only system filesystem, a writable module directory, private `/tmp`, and a memory limit. Do not try to write outside the module directory. Declare any host files you need read-only in `backend.read_paths`; they are bound into the sandbox. Treat this as real code execution on the machine.

### MCP tools

A sidecar module can expose tools to the Orqella MCP gateway, which lets agents
call the module directly. Add the `mcp` permission and declare each tool:

```toml
permissions = ["backend", "mcp"]

[mcp]
enabled = true

[[mcp.tools]]
name = "production_status"
description = "Read the production health summary."
input_schema = "mcp/production_status.schema.json"
path = "/api/mcp/production_status"
mutating = false
```

The schema file is a module-relative JSON Schema object. The sidecar endpoint
receives a JSON body and returns JSON. Read-only tools appear in the default
`read` MCP profile; `mutating = true` tools require `dev`. The user reviews the
tools in the permission sheet before they are exposed. Only add `mcp` when the
module genuinely has a useful tool; do not expose a generic command runner or
an unbounded HTTP proxy.

## Validation

Before finishing:

1. Run `orqella module check .` if the CLI is available.
2. Confirm the entry file exists and is relative.
3. Confirm every `orqella.call` method has a declared permission.
4. Confirm the page has no hard-coded `/home/...` or machine-specific URLs.
5. Confirm the page has a useful empty/error state.

## Output

Create the files and report the checks you ran. In a managed job, stop here.

## Standalone authoring only

Start with `orqella module new sample --surface card`, `--surface page`
(default), or `--surface both`. Older CLIs generate only a page. `module dev`
copies the project; run it again after each external edit. For a card-only
install, look on the board where the card is shown. On older interfaces or
if it is hidden, use **Edit → Cards**. Create a board in **Settings →
Boards** (older label: **Dashboards**) if necessary. Respect hidden cards and existing layouts.
For trusted source, `orqella module check . --interactions` tests the UI
against a simulated host without installing it. `--preview` keeps the
browser open. Set `PLAYWRIGHT_MODULE` to an absolute path to a trusted
Playwright `index.mjs` and `CHROMIUM_PATH` to Chromium. See
`docs/PLATFORM.md` for scenarios, limits and a failing example.
Use `orqella module dev . --no-open` to print a link without opening a
browser. Review the source, machine and bounded change list. If the CLI stops
because installed edits or a different source would be replaced, save the
installed code separately and inspect `orqella module install . --preview`.
For work requiring a separate program, see `examples/sidecar-module` in the
Core repository. Test with backend access off before enabling its helper.

Outside a managed job, commit the source in its own repository and use
`orqella module dev .` to install and open it for testing. Check the ID first:
a manual install can replace an existing checkout. Before sharing older
modules, inspect `TASK.md`, `AGENTS.md` and Git history for private work orders.
These filenames can also contain legitimate project documentation.

Managed jobs keep their request in workshop history, outside the source tree.
New builds require an unused ID. Edits, including recovered edits, require the
same installed source digest as the original snapshot. If the module was
removed, changed or cannot be verified, compare the retained workshop with
the latest source before starting a fresh edit. Copy out any work you want to
keep before removing the session or clearing history.
