# First-party helper access

An app can have a page, card or proxy and a separate local program
(`backend`, also called a sidecar). Check the selected computer, publisher,
command, effective sandbox and grants in **Settings → Apps → Review permissions**
(older label: **Modules**). A declared helper can be off. Programs running
outside the filesystem sandbox have the OS user's access even if the app
offers only a few controls. The descriptions below explain purpose; they
do not limit that access. Sandboxed helpers still use the host network.

## Decisions by app

The December 2026 catalog review covered ten releases, all with filesystem
sandboxing turned off in their manifests. The ComfyUI source change below
requires a new module release. Check your installed copy.

| App (reviewed version) | Smallest useful path | Why the helper exists and what limits it |
| --- | --- | --- |
| System 0.3.10 | `node.metrics` for CPU and memory. This also exposes process and other metrics. | Services, network inspection and extra GPU details use OS tools and host state. Keep the helper, agent and cross-machine grants separate. |
| Files 0.2.9 | Browsing needs the helper. Leave downloads off for viewing. | The read-only browser and media tools use host folders. The configured roots constrain the app's routes; they cannot confine an unsandboxed process. A folder picker alone cannot read the selected directory. |
| Feed 0.31.4 | Try the offline example first. | Fetching feeds, indexing and media work need network, persistent data and local tools. Test hostname resolution under systemd-resolved and tool discovery on each OS before switching to filesystem isolation. Keep agent, MCP and downloads optional. |
| Terminal 0.3.9 | Leave off unless you need a shell. | A host shell needs a PTY, user files, environment and commands. Review as interactive OS access. Detaching leaves the shell running. |
| Agent Harness 0.4.1 | Build uses the hub's own agent settings independently. | Conversations and embedded terminals need local agents, workspaces and their sign-in state. Folder choice and opening a full web app are separate grants. |
| Home Assistant 0.2.2 | Open an existing mount with `node.proxy:homeassistant` and `app.open`. | Optional Voice integration uses host configuration. Editing the mount requires its own management grant. Sign in inside Home Assistant. |
| ComfyUI 0.1.4 | Open an existing mount with `node.proxy:comfyui` and `app.open`. | The new helper requests sandboxing with no extra read paths. Status, recent images and queue controls use the configured server over HTTP. Older hubs can select a Python unavailable in the sandbox. |
| Voice Assistant 0.1.8 | Test transcription before turning on routes. | Speech models, audio tools and desktop or automation integrations use host resources. Microphone and agent access are independent. Transcription alone must never dispatch a command. |
| Workspace Picker 0.2.6 | A supported desktop session and helper are required. | Workspace discovery and switching need OS window APIs or the user's compositor socket. A browser cannot control that session directly. |
| VM Lab 0.2.1 | Check support and disk requirements before creating a guest. | Hypervisor tools, virtualization devices and guest disks require host access. Treat guest management separately from optional agent access. |

## Verify or undo

Start with the helper unchecked. Confirm the smaller task works, or that the
app explains what is unavailable. Grant only the required access, verify
startup and test on the named machine. To stop access, uncheck the grant and
save, then check the helper state. Separately check any already accepted jobs,
running guests or external services. Revoking a grant cannot undo their work.
To re-evaluate containment, test a fresh install and restart on each target
OS, including missing dependencies. Never disable global isolation to fix
one module.
