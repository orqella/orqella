# Licensing

Orqella core and the native desktop client are open source.

## Core — MIT

The Orqella core and the native desktop client are licensed under the MIT
License. See [`LICENSE`](../LICENSE) and [`client/LICENSE`](../client/LICENSE).

This covers the daemon, dashboard, desktop client, CLI tools, module runtime,
Tailscale browser gateway, local installers, packaging, and core documentation.

Native iOS and Android application shells are maintained in a separate private
repository and are not covered by the core MIT license. The public website
source and deployment pipeline are maintained separately and have their own
license. First-party modules are separate repositories and carry their own
licenses.

## Optional private connectivity builds

The separate Freenet helper and WASM contract use LGPL-3.0-only dependencies.
See the [distribution boundary](../rendezvous/README.md#distribution-boundary)
before packaging. The [offline source review](../rendezvous/README.md#prepare-an-offline-source-review)
collects the helper, contract and mailbox dependency sources for inspection
and a separate rebuild. The independent [one-pair relay](../rendezvous/relay/README.md)
uses Go and Pion. Its build collects dependency licenses, notices and patents
from the selected modules alongside the project license. Review the resulting
bundle and any nested licensing obligations before distribution. None of
these preview builds are included in the standard installer.
