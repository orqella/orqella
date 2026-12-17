# Dashboard results · Orqella 0.21.0

**2026-12-17.** The [released Linux daemon](https://github.com/orqella/orqella/releases/tag/v0.21.0)
and [Shell Kit 0.1.0](https://github.com/orqella/orqella/releases/tag/shell-kit-v0.1.0)
ran all four packages below. Each JSON report records the daemon, archive,
static tree and protocol digests, scenario IDs and per-profile results.
The three simulated columns exercise adapter messages in Chromium.

| Package and checked report | Browser | Desktop simulation | Android simulation | iOS simulation |
| --- | ---: | ---: | ---: | ---: |
| [Official 0.6.0](official.json) | 33/33 | 29/29 | 29/29 | 29/29 |
| [Atlas 0.1.0](atlas.json) | 30/30 | 26/26 | 26/26 | 26/26 |
| [Atlas built from the kit](author.json) | 26/26 | 26/26 | 26/26 | 26/26 |
| [Wire host without kit runtime](wire.json) | 7/7 | 7/7 | 7/7 | 7/7 |

All requested scenarios passed. The [official](https://github.com/orqella/orqella-shell/releases/tag/shell-v0.6.0)
and [Atlas](https://github.com/orqella/orqella-atlas/releases/tag/shell-v0.1.0)
archives passed core, modules, overview, settings, remote, apps, workspace,
Build and administration. Only official declares Fleet. Both release
archives passed the four browser-only shared-origin Connect checks with
the [loopback fixture](../../../tests/fixtures/connect-v1/README.md).
The kit example omits that report and the wire host exercises only core,
modules and remote. Unrequested profiles are marked `untested`; an
undeclared profile is not a product capability.

## Public contract checks

The [no-checkout run](https://github.com/orqella/orqella/actions/runs/50166835467)
verified both signed downloads and passed seven author tests without skips.
Its Atlas report matched [the local run](author.json) across 104 scenarios;
only the Chromium version differed. These are automated results.

The kit's OpenAPI inventory covers 126 privileged operations and passive
session status. Ten deprecated operations identify replacements. The other
117 have 112 JSON response examples with negative cases and five binary
response schemas. The [wire checks](../../../tests/dashboard-receipts.mjs)
rejected expired sessions and stale tabs for all 126 privileged operations.
They also exercised lost replies, restart and partial failure for reviewed
writes. See the [HTTP conventions](../../shell/WIRE.md#http-conventions)
and [module integration inventory](../../shell/WIRE.md#first-party-module-integration-inventory).

## Installed clients and limitations

| Environment | Result and scope |
| --- | --- |
| Linux Desktop 0.5.0 | Passed on Wayland with the released Debian executable and daemon: same-window apps, Back, sockets, download, notifications, offline drafts, identity refusal and embedded recovery. |
| Windows and macOS Desktop | Builds signed. Interactive installation and native behavior on the released packages untested. |
| Android | Both dashboards passed on an Android 11 phone and Android 15 and 17 emulators with test builds. Android 8 with Chrome 69 is unsupported for dashboard use and correctly blocked startup. A newer WebView on Android 8 is untested. |
| iOS | 44 simulator tests passed with Xcode 27.2, including both installed dashboards. Physical devices untested. |
| Other browsers | Chromium, Firefox and Playwright WebKit passed candidate checks. Safari untested. |
| Accessibility | Keyboard, high zoom and Linux accessibility-tree checks passed. Spoken screen-reader output untested. |
| Live Connect | Manual connection passed in Chromium 159 on Linux with both signed dashboards. See [scope](#live-connect). |
| Fleet | Mixed-version and partial failure checks used disposable peers. Physical Wake and production fleet canaries untested. |

Candidate trials used the [reviewed platform revision](https://github.com/orqella/orqella/commit/ee7af652368e041836df534c05a865ec19c972e3)
and the same dashboard archives. Simulator and device trials do not certify
the final store builds. See [mobile requirements](https://orqella.io/docs/#/guides/mobile)
and [support policy](../../DASHBOARD_SUPPORT.md).

## Live Connect

On 2026-12-17 the [deployed gateway](https://orqella.io/connect/) connected
through Tailscale to a disposable 0.21.0 hub. A test-only dial restriction
allowed just that hub's dedicated HTTPS port. Automatic discovery, other
hubs and multiple live tabs were outside this check.

At 648 CSS pixels the official dashboard uses its compact menu. The first
run targeted the hidden desktop button. After checking both layouts on
loopback, the live run opened a sample module and completed `module.info`
in Atlas and official. **Use on this client** saved the signed official
dashboard. **Open official UI once** loaded the embedded copy. Reload
returned to the signed copy. Atlas stayed the hub default and the registry
revision did not change. The temporary forwarding was removed and the
original Serve configuration verified.

## Reproduce the checks

Start with the [author walkthrough](../../shell/AUTHOR.md) or the
[no-checkout workflow](../../../.github/workflows/published-author.yml).
For either release archive, use the guide's Linux environment with an
empty working directory, an extracted `kit/` and the verified daemon on
`PATH`. Download the [Connect fixture](https://github.com/orqella/orqella/tree/f0939b1c738a2e198723bdb8a9a3a15129ad202c/tests/fixtures/connect-v1)
to `connect-v1/`. Set `bundle` to the verified archive path and `product`
to `official` or `atlas`. For official, also download the
[navigation driver](https://github.com/orqella/orqella-shell/blob/shell-v0.6.0/tests/navigation.json)
as `navigation.json`.

```bash
set -euo pipefail
daemon=$(command -v orqella)
export ORQELLA_CONNECT_SITE="$PWD/connect-v1"
(cd "$ORQELLA_CONNECT_SITE" && sha256sum --strict -c SHA256SUMS)
profiles=core,modules,overview,settings,remote,apps,workspace,build,administration
case "$product" in
  official) driver=navigation.json; profiles+=,fleet ;;
  atlas) driver=kit/examples/atlas/navigation.json ;;
  *) exit 1 ;;
esac
node kit/conformance/run.mjs "$daemon" "$bundle" "$profiles,connect-shared-origin" "$driver" > runs.jsonl
for client in desktop android ios; do
  node kit/conformance/run.mjs "$daemon" "$bundle" "$profiles" "$driver" --simulate="$client" >> runs.jsonl
done
node kit/conformance/matrix.mjs "$daemon" "$bundle" runs.jsonl > result.json
```

Compare archive, tree, daemon and protocol hashes and the scenario results
with the linked JSON. Browser and Node versions may differ. For the other
two rows use the kit's `examples/atlas/check.sh` and the independent
[wire host test](../../../tests/wire-product/check.sh).

The signed channels were also installed together on a disposable 0.21.0
hub. Explicit approval kept embedded as default and automatic installs off.
With the network disconnected both installations remained selectable.
Revoking Atlas restored embedded access. Restoring a backup from before
revocation kept Atlas blocked and the official installation usable. A fresh
destination required new approval for both.
