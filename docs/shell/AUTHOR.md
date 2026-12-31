# Build a dashboard shell

A shell controls the entire dashboard. For a tool that needs only selected
permissions, build a [module](../MODULE_SPEC.md) instead. A replacement shell
can look completely different, but it must let users sign in, check compatibility
and reach recovery. Keep the embedded official interface available for features
you omit. The daemon owns permissions, credentials, shared data and updates.

## Obtain the author tools

Use a daemon that supports bundle schema 2. The first kit targets HTTP 1.1,
client adapter 1, SDK and broker 1 and dashboard document 3. The kit, daemon
and your product have independent versions. Check the **served document**
and hub capabilities rather than comparing their release numbers.

From [core releases](https://github.com/orqella/orqella/releases) choose
the matching release (`shell-kit-v0.1.12` for this guide) once published.
Download the archive, `.sha256` and `.sha256.minisig` together. Obtain `release/orqella-update.pub`
independently from a trusted core distribution. From a fresh directory,
substitute that key's path below. Stop if verification fails.

```sh
set -e
archive=orqella-shell-kit-0.1.12.tar.gz
minisign -VHm "$archive.sha256" -x "$archive.sha256.minisig" -p /trusted/orqella/release/orqella-update.pub
sha256sum "$archive" | cmp - "$archive.sha256"
mkdir kit
tar -xzf "$archive" -C kit
```

The signed line covers both the archive digest and the expected filename.
The kit contains browser modules, declarations, the offline reference, schemas,
examples and a test runner. No package registry is needed at runtime. For a
pre-release rehearsal, use an extraction built locally from reviewed source.

## Start with one page

Use a disposable machine or VM. A portable home separates data but does
not sandbox privileged JavaScript. Set `ORQELLA_HOME` in each terminal.
Use an unused loopback port and keep this hub off your tailnet.

```sh
export ORQELLA_HOME="$PWD/demo-home"
orqella shell init demo --id org.example.demo --name Demo
cp kit/kit.js demo/web/kit.js
orqella shell inspect demo
orqella shell pack demo
bundle=demo/dist/orqella-shell-0.1.0.tar.gz
orqella shell verify "$bundle"
```

`demo/shell.json` declares what you support. `web/` is public output:
keep signing keys, private configuration, tests and source maps outside it.
`index.html` starts the document; use `/assets/` URLs there and relative
imports in scripts. Edit `web/start.js` to change the connected view. Preserve
the locked and Retry states, recovery link and readiness signal. For a live
preview, set `ORQELLA_WEB_DIR` to the absolute `demo/web` directory **only
on the test hub**. Unset it before testing an installed release.

## Test the same bytes

The runner uses fresh hubs, a peer and browser profiles. Provide Node 22+,
Git, Chromium and Playwright locally. Set `PLAYWRIGHT_MODULE` to the absolute
path of Playwright's `index.mjs` and `CHROMIUM_PATH` to Chromium. Run from
the directory containing `kit/`:

```sh
daemon=$(command -v orqella)
node kit/conformance/run.mjs "$daemon" "$bundle" core
ORQELLA="$daemon" sh kit/examples/atlas/build.sh kit atlas
node kit/conformance/run.mjs "$daemon" atlas/dist/orqella-shell-0.1.6.tar.gz \
  core,modules,overview,settings,remote,apps,workspace,build,administration kit/examples/atlas/navigation.json
```

Expect `status: "passed"` for each assessed scenario. Exit 1 means failure;
2 means a requested profile or client was not declared. `unassessed` is not
a pass. Atlas uses split assets, a machine selector and module frames.
Inspect `kit/examples/atlas/site/` and the matching `kit/*.d.ts`. Use
`kit/README.md` for navigation drivers and `kit/conformance/DEVICES.md`
for device checks. Shared-origin Connect needs a [separate report](../SHELL.md#connect-attestation).

## Install and recover

Create a new test home. If the directory exists, stop and use a new one.
Choose another free port if 9478 is in use.

```sh
set -e
umask 077
mkdir "$ORQELLA_HOME"
mkdir "$ORQELLA_HOME/config"
cat > "$ORQELLA_HOME/config/config.toml" <<'TOML'
config_version = 3
proxy = []
[agent]
preset = ""
command = ""
args = []
[server]
port = 9478
[tailnet]
enabled = false
auto_serve = false
fleet = false
[shell]
auto_check = false
auto_apply = false
TOML
orqella serve
```

In another terminal in the same directory, run
`ORQELLA_HOME="$PWD/demo-home" orqella open`. Open **Shells and recovery**
→ **Install a local shell**. Choose the archive, review the product, full access
and digest, then **Approve and install**. Select **Use once** before changing
any default. Compare the connected machine with the one you intended.

To rehearse maintenance, mark a tested release known good. Change the version
to `0.2.0`, edit your page, pack again and test the new file. Review and
install the new digest. An open page keeps its original files. Save work,
reload, confirm the new version and use **Restore 0.1.0** to roll back.
Verify your module grants and dashboards. If startup fails, follow
[dashboard recovery](../RECOVERY.md#dashboard-releases).

## Implement the host

- [Wire contract](WIRE.md): implement sessions, adapter discovery, module
  documents, private channels and the resource broker without the kit.
  `kit/conformance/probe/` shows the independent parent.
- [Dashboard API](../SHELL.md#dashboard-api-11): check features separately on
  each target. Read `kit/contracts/openapi.json`, `protocols.json` and
  `host-methods.json` from the same release. A profile never grants access.
- [Host API](../HOST_API.md): check the caller and current grants, keep
  download tickets private, and stop outstanding work on disposal.
- [Signed distribution](../SHELL.md#signed-distribution): use your own
  publisher key and source. Signing the kit does not authorize your product.
- [Migration](migrations/cutover.md): review breaking changes, pin your
  runtime files and rerun the suite for each supported release.
