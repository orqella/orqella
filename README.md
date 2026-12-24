<p align="center">
  <a href="https://orqella.io">
    <img src="logo.png" alt="Orqella" width="96">
  </a>
</p>

<h1 align="center">Orqella</h1>

<p align="center">
  <strong>Run apps on your computer. Use them from one dashboard.</strong>
</p>

<p align="center">
  <a href="https://orqella.io">Website</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#modules">Modules</a> ·
  <a href="#desktop-client">Desktop client</a> ·
  <a href="docs/">Documentation</a>
</p>

Orqella turns a computer you already own into a **hub** for small apps called
**modules**. Install a module once on the hub. Open its full page or put a
live card on a dashboard alongside cards from other apps.

For example, install **System** on your desktop to see what’s using its CPU
and memory. Add **Terminal** to run commands on that same machine. With
remote access enabled, you can check the desktop from your phone while a
long job runs. The computer does the work and needs to stay on.

You can start with one computer, without an account, a coding agent or
Tailscale. Already have a hub? [Connect from another device](#remote-machines-and-tailscale).

## Quick start

1. [Install Orqella](#install) on the computer that will run your apps.
2. Launch **Orqella Desktop** (choose **Use Local Service** if asked) or run
   `orqella open` there to open an authorized browser tab.
3. Choose **Find System** or **Home → Add app**. If the catalog is offline,
   reconnect and choose **Refresh**. Check the computer and publisher
   (Orqella), choose **Install** and confirm the review.
4. Look for live CPU and memory on the System card. The card works with
   `node.metrics` alone; leave `agent` and `backend` off. If it didn't open,
   choose **Dashboard → Edit → Cards**. To change access or disable System,
   use **Settings → Apps** (older label: **Modules**).

Prefer **Feed** or **Files**? Choose either on the welcome screen, or select
**Continue to Home** to skip setup. Home shows your recent apps, dashboards
and builds across devices connected to this hub. Choose a machine when an
app has multiple installations. Star an app to pin it on a specific machine.

**Missing a control?** The interface updates independently of the service.
Core 0.29.0 embeds Dashboard 0.10.2 for recovery. Check **Settings → General**
for versions and **App versions and missing controls** where available.
In Settings, **Boards** was previously **Dashboards**, and **Apps** was
**Modules**. [Choose what to build](docs/PLATFORM.md).

You can change these choices later:

| I want to… | Where to go |
| --- | --- |
| See several apps together | **Dashboard → Edit** to add, move or resize cards. |
| Connect a phone or another computer | **Use another device** at first launch or **Settings → General → Direct over Tailscale**. [Check access first](#remote-machines-and-tailscale). |
| Describe an app and have AI build it | **Build your own apps** or **Settings → Agents**. Choose a coding agent, then open **Build**. |
| Work with coding agents interactively | Find **Agent Harness** in the catalog. This optional workspace has its own agent choice for new conversations. |

[First-run guide](https://orqella.io/getting-started/) · [Documentation](https://orqella.io/docs/) · [Troubleshooting](https://orqella.io/docs/#/troubleshooting)

## Example dashboard

Shown with optional modules installed. You choose which apps to add.

<p align="center">
  <a href="https://orqella.io/assets/home/ecosystem-foundry.webp"><img src="https://orqella.io/assets/home/ecosystem-foundry.webp" alt="Orqella home" width="900"></a>
</p>

<p align="center">
  <a href="docs/screenshots/settings.png">Module settings</a> ·
  <a href="docs/screenshots/system.png">System module</a>
</p>

## Install

**Linux x86-64 and macOS:** install the local service (daemon), `orqella`
command and desktop app for your user:

```bash
curl -fsSL https://orqella.io/install.sh | sh
```

The script verifies SHA-256 checksums. It needs neither `sudo` nor a build toolchain.

**Windows:** download [Orqella Setup](https://orqella.io/#download) and run it.

Both installers start the service at login. By default, neither installs
modules, configures AI tools or sets up Tailscale. [Open your first app](#quick-start)
after installation. If a local browser shows a locked screen, run `orqella open`
on the hub again. Typing the bare address cannot start a session.

### Preview or install manually

To review the resolved versions and URLs before installing, add `--dry-run`:

```bash
curl -fsSL https://orqella.io/install.sh | sh -s -- --dry-run
```

Manual archives remain available on
[GitHub Releases](https://github.com/orqella/orqella/releases). Each archive
contains the `orqella` binary, README, license, changelog, and an SBOM. Verify
the archive against `SHA256SUMS.txt`, extract it, then run:

```bash
./orqella serve
```

Leave `serve` running and run `./orqella open` in another terminal.

To run the service at login instead, stop the foreground process and run:

```bash
./orqella service install
./orqella open
```

### Optional coding agents

Select an installed OpenCode, Claude Code, Codex CLI or Gemini CLI on the hub.
Detection checks for an executable, not a working login. If you don't have one,
**Install OpenCode** downloads it, starts its local service and tries to select
a free model. Check your provider settings before starting a job. Agents can
edit files without prompting and may send data to a provider or incur charges.

For automation, `orqella setup` installs Agent Harness with its first-party
permissions, installs the Orqella skill, connects an available agent and
checks Tailscale readiness. It restarts a managed service; stop a manual
`serve` first. Use `orqella setup --status --json` for detection only,
`orqella setup --no-grant` to review permissions yourself or
`orqella setup --install-opencode` to include OpenCode. To install only
OpenCode, use `orqella setup --install-opencode --no-agent-harness`.

`orqella mcp` serves the same daemon to MCP clients over stdio. The default
profile is read-only; `--profile dev` adds module install/control/configure,
build start, and dashboard editing. Modules can contribute namespaced tools
with the `mcp` permission and a `[mcp]` manifest section. Set `[mcp] enabled =
true` to serve the same gateway over Streamable HTTP at `/mcp`, using a
dedicated bearer token. See [`docs/MCP.md`](docs/MCP.md) for client
configuration, the tool surface, and the module contract.

### Choose a dashboard

Open **Shells and recovery** or press Ctrl/⌘+Shift+Period. **Use once**
opens a dashboard for this visit. **Use on this client** saves it for this
profile and hub. **Make hub default** affects everyone following the hub.
Only approve code you trust with full dashboard access. Module permissions
are separate.

For a blank page, open `/__orqella/recovery` on the hub and choose **Open
official UI once**. If the service is stopped, `orqella shell reset` on
the hub restores the embedded default and disables client overrides. See
[recovery and repair](docs/RECOVERY.md#dashboard-releases).

To [build your own dashboard](docs/shell/AUTHOR.md), start with the
versioned Shell Kit or implement the [wire contract](docs/shell/WIRE.md).
Dashboards can ship independently of the daemon. Review a signed update
with `orqella shell check`, then use `orqella shell update --review ID`.
See [dashboard compatibility and support](docs/DASHBOARD_SUPPORT.md)
for tested versions, client coverage and security updates.

### Updates

Installed releases update from GitHub:

```bash
orqella update check
orqella update apply --review <review-id>
```

Review the machine and release returned by `check`, then pass its `review` ID.
The updater verifies the signed SHA-256 hash of that exact platform archive,
replaces the binary, refreshes existing Orqella skill copies, and restarts
the service. It does not require a git checkout or Rust.

The release archives include Linux, macOS (Intel and Apple Silicon), and Windows
builds. The installers in this repository build from source and are intended for
development; the prebuilt binaries do not require Rust.

## Building from source

Requirements: [Rust](https://rustup.rs/) stable, Git, and Python 3.11+ if you
plan to use modules with Python sidecars. Linux, macOS, and Windows are
supported.

```bash
git clone --recurse-submodules https://github.com/orqella/orqella.git
cd orqella
# Existing checkout? git submodule update --init --recursive
cargo build --release
./target/release/orqella serve
```

In a second terminal in the same checkout, run:

```bash
./target/release/orqella open
```

### Install as a user service

```bash
cargo install --path . --locked
orqella service install
orqella open
```

This installs the per-user service (systemd on Linux, a LaunchAgent on macOS, or
a startup entry on Windows) and starts Orqella at login.

Platform installers that build, install, register the service, and start it are
also available for development:

```bash
./install-linux.sh
./install-macos.sh
```

```powershell
.\install-windows.ps1
```

The source installers also leave [coding agents](#optional-coding-agents)
and remote access for first launch.

On macOS, Chrome, Firefox, and the desktop client need no extra setup. For
Safari, `orqella open` uses the numeric loopback address when host entries
are missing. Run `orqella hosts install` once for the canonical
`orqella.localhost` URL and full app surfaces in Safari.

### Configuration

Orqella creates its config on first run:

| Platform | Config | Data |
| --- | --- | --- |
| Linux | `~/.config/orqella/config.toml` | `~/.local/share/orqella/` |
| macOS | `~/Library/Application Support/orqella/` | `~/Library/Application Support/orqella/` |
| Windows | `%APPDATA%\orqella\` | `%LOCALAPPDATA%\orqella\` |

Set `ORQELLA_HOME` for a portable layout with `config/`, `data/`, and `run/`
under one directory.

## Modules

First-party modules for **System**, **Agent Harness**, **VM Lab**, **Voice
Assistant**, **Terminal**, and **Home Assistant** are published under the
[orqella organization](https://github.com/orqella) as they pass review. Install
curated modules from **Settings → General → Install module**, which reads
[`orqella-module-index`](https://github.com/orqella/orqella-module-index), or
install a repository directly from the CLI:

```bash
orqella module install https://github.com/orqella/orqella-system
orqella module check ./my-module
orqella module dev ./my-module
```

A module can provide:

- `ui/index.html` — a full page
- `ui/overview.html` — a dashboard card
- `ui/settings.html` — custom module settings
- `backend/` — an optional sidecar for server-side work

Start with the [module specification](docs/MODULE_SPEC.md), the
[host API](docs/HOST_API.md), and the [module author guide](docs/MODULE_AGENT.md).
The shell serves module pages in a sandboxed iframe and enforces every declared
permission on the daemon, not in the browser.

## Remote machines and Tailscale

We recommend **Direct over Tailscale** for access from another device.
The hub shares its dashboard over your private Tailscale network (tailnet)
without router port forwarding.

By default, **any verified Tailscale login allowed to reach the Serve port
gets full access**. On a shared tailnet, restrict the ACL or set
`browser_users = ["you@example.com"]` under `[tailnet]` in `config.toml`.
A nonempty list applies to everyone, including the hub owner. Set `browser_control = false`
to disable Serve login. Paired native clients and fleet peer access use
separate authorization. See [Security](docs/SECURITY.md#tailscale-browser-access).

1. On the hub, [install Tailscale](https://tailscale.com/download), sign in
   and enable HTTPS certificates for your tailnet.
2. Choose **Enable Direct** in **Settings → General → Direct over Tailscale**.
   Wait for the dashboard to show its HTTPS address. If it doesn't, check
   `orqella tailnet check` and choose **Retry setup**.
3. On your other device, sign in to the same tailnet and select the hub
   in Orqella Mobile, open the HTTPS address or use [Connect](https://orqella.io/connect/).

## Desktop client

The native desktop client lives in [`client/`](client/). It loads the same
Orqella dashboard in a Tauri window, adds native app windows, notifications, and
updates, and connects to hubs over Tailscale Direct. Desktop automatically
authenticates to the local daemon running under your account. To reconnect
after a session expires, open Desktop **Settings** (`Ctrl+,` or `Cmd+,` on
macOS) and select **Use Local Service** or the saved hub.

Desktop bundles are published from `desktop-v*` tags on
[GitHub Releases](https://github.com/orqella/orqella/releases?q=desktop-v).
macOS builds are signed and notarized, and Windows builds are Authenticode-signed
with Azure Artifact Signing. See [the desktop release checklist](client/docs/RELEASE.md)
and [docs/WINDOWS_SIGNING.md](docs/WINDOWS_SIGNING.md).

```bash
cd client
cargo build -p orqella-desktop
```

## Development

Core checks run from the repository root:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Desktop client checks run from `client/`:

```bash
cd client
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The dashboard is plain HTML/CSS/JavaScript in `web/`. The browser gateway is
served at <https://orqella.io/connect/> from the website repository; this
repository builds its Tailscale WASM client in `gateway-wasm/`. The native
desktop client is in `client/`.
See [the architecture notes](docs/ARCHITECTURE.md) for the daemon boundaries,
[the public scope](docs/PUBLIC_SCOPE.md) for what is and is not in this
repository, and [the release checklist](docs/RELEASE.md) for packaging.

## Security

Orqella assumes modules are user-installed code, not trusted by default. Sidecars
run sandboxed where the platform supports it, permissions are enforced
server-side, module iframes do not receive the shell session, and support
bundles redact secrets. Read [docs/SECURITY.md](docs/SECURITY.md) for the threat
model and platform guarantees.

To report a vulnerability, please use GitHub's private security advisory flow
rather than a public issue.

## Status

Orqella is in active early development. The local dashboard, module runtime,
Tailscale browser gateway, and desktop builds are usable today; APIs and
packaging are still evolving before a 1.0 release. Expect changes, and pin to a
release tag if you need stability. See
[docs/CLEAN_VM_VALIDATION.md](docs/CLEAN_VM_VALIDATION.md) for the clean-machine
release validation guide.

## Community

- [Support](SUPPORT.md)
- [Public scope](docs/PUBLIC_SCOPE.md)
- [Security policy](SECURITY.md)
- [Trademark policy](TRADEMARK.md)

## License

The Orqella core is licensed under the MIT License. See [LICENSE](LICENSE) and
[docs/LICENSING.md](docs/LICENSING.md).

First-party modules are separate repositories under the
[orqella organization](https://github.com/orqella) and are licensed
independently.

## Release signing

Daemon updates require the final archive hashes in `ORQELLA_UPDATE.json`
(schema 2), signed with minisign using key ID
`9A2E5EEDF8E6E74F`:

```text
untrusted comment: minisign public key 9A2E5EEDF8E6E74F
RWRP5+b47V4umgilAlQCjW3X+lteYnVqTvwlZK+XVOSlKbpeCamU8AdG
```

The key is also committed at
[`release/orqella-update.pub`](release/orqella-update.pub) and is compiled into
the daemon as the default shell bundle trust root, so shell updates verify with
no user configuration. To verify a release manifest:

```bash
minisign -Vm ORQELLA_UPDATE.json -p release/orqella-update.pub
```

The trusted comment on the signature names the release version and commit. See
[docs/RELEASE.md](docs/RELEASE.md) for the signing and verification flow.
