# Dashboard rollback rehearsal

Use disposable homes. Keep a separate authorized browser open and record the
exact revisions, artifact hashes, hub and client versions, and enabled automatic
updates. Save edits and create a private pre-upgrade backup. Freeze promotion
and automatic application before changing a pin, channel or deployment. Leave
published versions immutable. Follow [release stop conditions](../docs/RELEASE.md#dashboard-release-stop-conditions)
and [recovery](../docs/RECOVERY.md) for ownership and sign-off.

| Injected failure | Recovery and proof before resuming |
| --- | --- |
| Broken dashboard script | Use the startup prompt or native recovery action. Open official once, verify the prior selection still exists, then explicitly restore the reviewed generation. `desktop-wayland.sh` checks keyboard escape; the kit's `open-tabs.test.mjs` checks rollback with edits in flight. |
| Wrong adapter | `dashboard-browser.mjs` installs an incompatible bridge that throws on routing. Launch the chooser, saved URL, embedded UI and recovery. Expect guidance without running a product or exchanging a proof. Restore the compatible client, reconnect to the same hub and check the saved choice and registry revision. |
| Incompatible Connect worker | In the website checkout, run `tests/connect-shell.test.mjs` through `tests/check-client.sh connect`. A replacement worker rejects binding. Confirm the frame closes and no hub request escapes. Redeploy the reviewed controller and worker together, reload and establish a fresh connection. Old frame URLs must still fail. |
| Publisher revoked | In `conformance/recovery.test.mjs` check the affected and independent sessions. Do not undo the revocation to recover. Reconnect explicitly, use embedded and verify an old cookie remains invalid. |
| Damaged registry | Stop the service and run `orqella shell reset` against the same home. Verify embedded, overrides off and quarantine retained. The kit recovery test verifies that acknowledgement of lost history cannot itself approve a publisher. |
| Bad daemon upgrade | `update::coverage_tests::failed_launch_and_failed_health_restore_binary_before_restarting` exercises failed launch and wrong health. Check the restored binary and exact `/healthz` version. For a data rollback, use the previous verified binary with a separate home and the pre-upgrade backup; never aim it at the upgraded store. |
| Failed restore | `cutover.sh` rejects a truncated archive and compares the destination after restart before restoring the intact backup separately. `backup::tests::restart_after_shell_swap_recovers_destination_policy_and_data` interrupts publication. Preserve the restore journal and staging directories until recovery completes. |
| Pairing removal interrupted | `dashboard-browser.mjs` checks the restart warning, cancellation and reviewed retry after storage repair. `dashboard-receipts.mjs` verifies access after restart, rotation and restore. Fix storage and finish any unsaved revocation before restarting. Verify retired credentials still fail while independent access works. |

A separate rollback home has no destination revocation history. Before
reconnecting it to a network, review restored pairings and manual routes.
If the backup predates a revocation or secret rotation, use `rotate-peer`
in that home and re-pair the intended machines with fresh credentials.

Run `bash tests/cutover.sh PREVIOUS_DAEMON CANDIDATE_DAEMON OFFICIAL_ARCHIVE ATLAS_ARCHIVE`
on Linux. Compare definitions, both layouts, pin, recent destination, granted
and pending permissions before and after. For an embedded regression, revert
the `web` gitlink to the last independently verified compatible commit on a
correction branch, rebuild and retest the daemon. Publish a new version only
after the affected matrix passes and the release lead approves.
