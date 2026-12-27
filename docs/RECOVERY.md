# Updates and restore recovery

`orqella update apply --review <review-id>` keeps the previous executable next to the installed
one while checking the new daemon. Confirmation requires a successful local
`/healthz` response identifying `Orqella`, with `ok: true` and the exact
release version. A failed launch or health check restores the old executable
and attempts to restart it. Check `<data>/update.json` for the result and the
previous binary's location if recovery failed.

If an unmanaged daemon is already running, the command reports
`pending_restart`. Restart the daemon yourself, then run `orqella update apply`
again to confirm it offline. Until confirmation, the previous executable
is retained and the applied-version record is unchanged. After confirmation,
the new executable refreshes only existing standard Orqella skill copies
with `skill --install --dir <directory>`. Errors appear in the update log.

The installer uses stable `vMAJOR.MINOR.PATCH` and
`desktop-vMAJOR.MINOR.PATCH` releases by default. If the website manifest
is unavailable or inconsistent, GitHub discovery needs `jq` or `python3`
to read release flags. An explicit `--version` or `--desktop-version`
overrides automatic selection.

Stop the daemon before `orqella backup restore`. A backup includes installed
modules, runtime data, host storage, and `retained-modules/` from previous
uninstalls. The restore replaces these trees rather than merging them. It
validates typed stores, stages beside each destination, and keeps displaced
files until all swaps succeed. If interrupted with `<data>/restore-journal.json`
present, leave that file and all `.restore-*` directories intact. Orqella
uses them to roll back the whole operation. If recovery reports a filesystem
error, correct it and retry before using the installation.

### Peer access

Startup and restore remove obsolete Tailnet pairings that lack a verified
node ID on the credential. With Direct and fleet discovery enabled, reachable
hubs appear automatically once verified. If a native client or a hub with
discovery disabled needs paired access, use a new code. Direct LAN pairings
and existing node-bound credentials are unaffected.

If revocation isn't confirmed, refresh **Paired devices** on the serving
hub. Use another client if your session ended. Fix the storage problem,
check the machine ID and choose **Retry revocation**. If the warning says
restarting may restore access, finish this **before restarting**. If
`rotate-peer` reports the shared secret was not rotated, run it again after
repairing storage. A backup stops if it would copy a blocked pairing or route.

Restore checks the destination's private `data/pairing-revocations.json`.
It skips locally revoked or replaced pairings and their routes. If a backup
contains a shared secret retired here by `rotate-peer`, restore keeps the
current valid secret or generates a new one. Review the restore report and
pair again with a fresh code if needed. Other saved credentials restore
normally. A fresh installation has no local revocation history. Keep this
file in place; if damaged, recover it from a trusted copy of this hub's
data before restarting. It isn't included in portable backups.

### Private devices

Private WebRTC approvals, keys, negotiation counters and per-device network
settings stay on the hub. Stop the daemon before restoring. A restore on
the same installation keeps its current active private approvals, even
those added after the backup. Those devices will have access to restored
data after signing in again. Revoke lost devices **before** restoring.

The restore skips private approvals in older ZIPs. A fresh destination
requires new pairing. If the machine IDs differ or either ID is missing
while local approvals are active, restore stops. Use a separate Orqella
home or review and revoke those approvals locally first. Do not transplant
the `private-route` directory or roll back its counters. See
[private access recovery](PRIVATE_ROUTES.md#rotate-credentials-or-respond-to-a-lost-device).

### Dashboard releases

Open **Shells and recovery** or press **Ctrl+Shift+.** (**⌘+Shift+.** on
Mac). If you're typing in a module, confirm **Open recovery** on the
dashboard. **Cancel** returns to your work. If a nested app or an older
module host handles the keys, focus the dashboard first.

If the screen is blank, visit `/__orqella/recovery` on the same hub.
On Desktop use the native recovery action. Save any work you can before
leaving the page. Start with **Open official UI once** to investigate
without changing anyone else's next launch.

| Symptom | What to do |
| --- | --- |
| A script failed or the startup prompt appeared | Choose **Keep waiting** for a slow start, or **Recovery**. A late ready signal dismisses the prompt. |
| Only this browser opens the wrong dashboard | **Clear client preference** to follow the hub. Check the current hub and browser profile. If storage is blocked, use **Use once**. |
| Everyone sees a development label | **Disable development folder** to suspend the hub-wide override. Correct the configured folder before enabling it again. |
| This release is unsupported | Open the official UI once. Check the product's clients and the hub protocols. Public Connect additionally requires matching test evidence. |
| The update check failed or a publisher changed | Keep the installed version. Verify the product ID, exact key and source independently before approving a different channel. |
| Files are damaged | Try **Open known-good once** if offered. Repair the exact release or confirm a specific older version. A repair does not switch channels. |
| The registry is unreadable or the service is stopped | Run `orqella shell reset` on the hub with the same home. Restart a stopped service. This selects embedded, suspends development and disables client overrides hub-wide. A corrupt registry is quarantined; keep its files. |
| An app or module was signed out | Reopen the hub, verify your session and launch again. Never paste an old handoff or download link into a new session. |

```text
Ordinary launch → development if enabled → otherwise client choice or hub default
  verified, supported → selected dashboard → ready or startup prompt
  blocked or damaged  → recovery → official once / known-good once / repair
Offline reset → embedded default → review choices before allowing overrides again
```

### When the registry is lost

If **Signed dashboard history unavailable** appears after reset, this hub
may no longer recognize a downgrade or a publisher reusing an old version
for different files. The damaged store is under
`<data>/shell-quarantine/<uuid>/`. Keep a separate private copy if needed:
backups exclude it, restore leaves it in place, and uninstall with `--purge`
deletes it. Never run files from quarantine.

You can keep working in the embedded UI, approve local packages or restore a
backup while deciding. To resume signed installations, choose **Acknowledge
history loss** on the affected hub. This grants no access. Review each
publisher separately, including **Review official publisher** for signed
updates to the official UI. Verify the source, key and version independently.
The compiled official copy always remains available.

Offline, `orqella shell list` prints the warning and current revision.
After reviewing that warning, use the revision in:

```sh
orqella shell change REVISION '{"action":"acknowledge_history_loss"}'
```

If the revision changed, read the current state before deciding again.
A normal reset with a readable registry preserves publisher history.

Before replacing a dashboard, save edits and run `orqella backup create`.
An installed UI has full access to the dashboard, including connected
machines. Approve an unsigned local package only after reviewing its exact
contents. For [signed distribution](SHELL.md#signed-distribution), verify the
key through a separate trusted channel. Try **Use once**, then **Use on this
client** for a personal choice or **Make hub default** for everyone following
the hub. See [migration from schema 1](shell/migrations/cutover.md).

```text
Check release → review exact version and source → install → next launch
  open tabs → save work → Reload, or Later to continue in this version
  rollback → confirm Restore <version> → automatic installation paused
```

Backups include the shell registry, every referenced generation, and the
signed proofs. The preview checks each inventory and signature offline.
Restore rechecks the staged files before publishing any changes. The
destination's daemon and shell update sources, signing keys, approvals, revocations,
pins and automatic-update choices take precedence. An unsigned release
must match an approved local manifest exactly. On a fresh machine, start in
the embedded UI and open **Shells and recovery** to review restored releases.

If the backup contains an older default or conflicts with a pin, restore
reports the affected installation IDs and keeps the protected releases.
Destination-only installations and known-good copies survive. To use an
older copy, run `orqella shell list`, then open **Shells and recovery**.
Check the product, publisher, source and digest. Approve if needed, unpin
if necessary, then choose **Restore** for that release. Rolling back pauses
automatic installation. To recover without the dashboard or network, run
`orqella shell reset` and reopen the hub.

If the current dashboard fails to load, Orqella shows recovery before
running any older code. **Open known-good once** temporarily runs the
previous copy you marked known good. Reloading follows your normal choice.
**Open official UI once** uses the copy built into the daemon, even if
both installed copies are damaged. Neither action changes the hub default.

Revoking approval or removing a dashboard signs out every session that
opened it, including other tabs sharing that session. Save work first.
Close affected tabs before signing in again. On Tailscale Serve, reopen
the hub and choose **Reconnect** to verify your current identity. If an
older prompt reports a stale request, reload that tab.

To replace damaged files without updating, unpin the release if necessary.
In **Shells and recovery**, choose **Repair** for a signed installation or
**Repair from local archive** for an unsigned one. For a signed release you
can also run `orqella shell repair KEY --revision REV --generation UUID`
using `orqella shell list`. Repair requires the original version and exact
manifest; a missing or changed release fails without installing a different
one. Success publishes a new copy, preserving the selection, known-good
designation, rollback slots and automatic update preferences.
For an older approved copy use **Repair retained** beside its digest, or
pass that copy's generation to the signed repair command. Repairing it in
place does not switch to it.

### Backing up with damaged dashboard files

An ordinary backup stops and lists each dashboard release it cannot verify.
Try exact repair first. If the original package is unavailable, use a new
filename for a partial backup:

```sh
orqella backup create partial.zip --omit-damaged-shells
```

This leaves the hub unchanged. The CLI and `shell/omissions.json` inside
the ZIP list the missing copies. All other data and verified releases are
included. An unreadable registry still requires [offline reset](#when-the-registry-is-lost).
Keep the backup private: it includes credentials and module data.

Stop the daemon before restoring. Run `orqella backup restore partial.zip`
to review omissions and the destination. If **destination** copies are
damaged, the command stops. To set those copies aside, repeat with
`--quarantine-damaged-shells`. Active, pinned and known-good copies also
require `--confirm-protected-shells REVIEW_ID` with the ID printed for the
current list. Neither `--yes` nor `--no-safety-backup` confirms this.
If anything changes, review the new list.

The safety backup lists its own omissions. The entire previous dashboard
store stays under `<data>/shell-quarantine/<uuid>/`, outside backups.
Leave it in place through recovery after any interruption. Healthy copies
and local signed version history are reconciled into the restored store.
Losing an active copy disables the installation until fresh approval;
losing the hub default selects embedded and suspends overrides. No older
copy runs automatically. After restarting, check **Shells and recovery**
before approving or selecting a replacement.

### Installer and upgrade behavior

Daemon upgrades and installer reruns replace the executable and its embedded
dashboard. They don't select or update an installed shell. A failed managed
upgrade restores the previous binary with its own embedded recovery UI.
Desktop has its own release feed. Shell Kit is bundled by each shell author;
updating a client or the daemon does not replace the kit inside a package.

`orqella uninstall` keeps the registry, approvals, release files and module
data for a later reinstall. `orqella uninstall --purge` removes these with
the standard Orqella data and configuration directories. Browser storage and
exported backups are separate. The purge command refuses nonstandard
directory names, including a portable `ORQELLA_HOME`.

### Support archives

Support archives include module manifests, diagnostics and redacted log tails
by default. Explicitly including module source can expose private instructions
in files such as `TASK.md` or `AGENTS.md`. Review the preview and inspect the
archive before sharing. Runtime data, retained data and Git metadata are
excluded even when source is requested.
