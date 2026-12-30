# Orqella documentation

**New here?** [Install and open Orqella](../README.md#quick-start) on the
computer that will run your apps. [Start with System](https://orqella.io/getting-started/)
or [connect to an existing hub](../README.md#remote-machines-and-tailscale).
For everyday use, see the [dashboard guides](https://orqella.io/docs/).

## Platform and developer references

- [Choose what to build](PLATFORM.md) — authority, examples, disposable preview and compatibility.
- [First-party helper access](HELPERS.md) — what you can do with each helper off.

- [Public scope](PUBLIC_SCOPE.md) — what is in this repository and what is not.
- [Architecture](ARCHITECTURE.md) — daemon boundaries and transports.
- [Private routes](PRIVATE_ROUTES.md) — opt-in Freenet rendezvous, WebRTC and browser gateway.
- [Build a dashboard shell](shell/AUTHOR.md) — verify the kit, try a starter and rehearse an upgrade offline.
- [Dashboard support and results](DASHBOARD_SUPPORT.md) — maintenance policy, tested releases and client limitations.
- [Shell bundles](SHELL.md) — dashboard shell packaging, versioning, and updates.
- [Dashboard wire contract](shell/WIRE.md) — independent hosts, sessions, isolation and release formats.
- [Recovery](RECOVERY.md) — update confirmation, restore recovery and support bundles.
- [Module specification](MODULE_SPEC.md) — module package and surfaces.
- [Module author guide](MODULE_AGENT.md) — build a module with an AI agent.
- [Agent skill](../skills/orqella/SKILL.md) — installable Orqella guide for
  coding agents (`orqella skill --install`).
- [Host API](HOST_API.md) — `window.orqella` calls and app handoff.
- [MCP gateway](MCP.md) — `orqella mcp`, agent profiles, and module-contributed tools.
- [Module repositories](MODULE_REPOS.md) — git-backed install, update, and checkpoint.
- [Theme contract](THEME.md) — tokens and user overrides.
- [Origins without /etc/hosts](ORIGINS_WITHOUT_HOSTS.md) — design note for browser app origins.
- [Security](SECURITY.md) — threat model and platform guarantees.
- [Signing](SIGNING.md) — module package signing and publisher trust.
- [Disconnected sharing lab](SHARING_LAB.md) — signed mirrors and encrypted task rooms.
- [Release checklist](RELEASE.md) — packaging and smoke tests.
- [Clean-machine validation](CLEAN_VM_VALIDATION.md) — fresh Linux, macOS, and
  Windows validation guide.
- [Dependencies](DEPENDENCIES.md) — audit and ignore policy.
- [Licensing](LICENSING.md) — MIT core and proprietary hosted service.
- [Architecture decisions](adr/) — durable design records.
