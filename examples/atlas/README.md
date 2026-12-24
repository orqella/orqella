# Atlas

Atlas is one dashboard for browsers, Connect, Desktop, Android and iOS. Its
only build inputs are this directory, a verified Shell Kit 0.1.11 archive,
Node and the `orqella` executable. No official shell source is needed.

```sh
set -e
archive=orqella-shell-kit-0.1.11.tar.gz
minisign -VHm "$archive.sha256" -x "$archive.sha256.minisig" -p /trusted/orqella/release/orqella-update.pub
sha256sum "$archive" | cmp - "$archive.sha256"
mkdir kit
tar -xzf "$archive" -C kit
sh build.sh ./kit ./build
orqella shell verify ./build/dist/orqella-shell-0.1.6.tar.gz
sh check.sh ./kit ./build/dist/orqella-shell-0.1.6.tar.gz
```

For the last step, follow **Run a candidate offline** in the kit README
to configure the browser. `check.sh` runs the same archive in a browser and
with three simulated adapters. `navigation.json` describes Atlas navigation
only; it is not included in the dashboard package. Use `conformance/DEVICES.md`
for real client checks before release.

For shared-origin Connect, use the kit's **Public Connect** instructions with
the Atlas archive and `navigation.json`. Pack the returned `connect_report`
with `orqella shell pack ./build --connect-report report.json --output final`.
Re-run `sh check.sh ./kit ./final/orqella-shell-0.1.6.tar.gz` with
`ORQELLA_CONNECT_SITE` set to check the final bytes on all five clients.
The ordinary archive remains usable outside shared-origin Connect.

Use **Client** for Desktop settings or mobile connection settings, switching
hubs and disconnecting where available. On phones only the read-only
**Modules** list enables pull to refresh. Close a full app to return to the
launcher without repeating its login link. **Shells and recovery** and
**Official UI** stay available independently of these client actions.

Inspect the file list before installing via **Shells and recovery**. Use
**Use once** to try it. The machine selector scopes module operations;
dashboard definitions belong to the serving hub. An unavailable peer is
never substituted with the local machine. The kit chooses opaque or isolated
frames and handles service-worker and inline delivery for isolated modules.

In **Dashboards**, create a board, expand **Cards on all machines** and save
the cards. **View cards** displays each copy on its own machine. **Sync**
preserves those sources and both layouts. **Use local modules** distributes
a local-only template. Review the results and retry only failed destinations. For a
changed source, reopen the dashboard before starting a new sync.

In **Modules → Manage**, edit a setting or review grants on the displayed
machine. **Software** reviews individual releases. **Build review** starts
a staged module on the chosen machine when it has an available agent.
Inspect the changes and requested permissions before applying the review.
Installation does not grant sensitive permissions. Use **Official UI** for
Fleet and other workflows outside Atlas's declared profiles.
