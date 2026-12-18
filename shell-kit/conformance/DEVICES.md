# Candidate device run

Use the same reviewed archive and disposable hub and peer for each run.
Keep an independent browser signed in for observation and recovery. Use
synthetic modules, test accounts and a disposable app; disable automatic
updates. Start with **Shells and recovery → Use on this client** and
confirm the other browser keeps its own selection. Run the steps once on
the minimum and once on the current supported client/OS combination.

Record the archive and daemon SHA-256, client build, OS, engine version,
transport and scenario ID. Report `passed`, `failed`, `unsupported` (only
for an undeclared capability) or `untested`. A missing device is untested.
Do not attach URLs, identifiers, credentials, user content or raw logs.

| ID | Steps and expected result |
| --- | --- |
| `device.session` | Connect from a fresh profile and reopen. Confirm the selected UI and correct hub. Disconnect, reopen and verify access requires a fresh session. |
| `device.recovery` | Open recovery with the native action and with the shell action. Try the keyboard shortcut inside a focused module; Cancel restores focus. Open official once, reload and verify the saved selection. Repeat with a startup failure. |
| `device.surfaces` | Open the same ID on hub and peer, different versions. Check the page, card, settings and nested document. Change machine while the first request is pending. Only the new target may respond. |
| `device.resume` | Enter a draft, disconnect transport, suspend, resume and reconnect. No automatic resubmission. Revoke access from the other browser while suspended and repeat. The revoked view must not resume privileged work. |
| `device.app` | Launch a one-use handoff, follow an internal link, press Back twice. Expect app history then launcher. Retry a failed handoff: no destination until fresh delivery. Confirm two hubs with the same app name have separate cookies and sockets. |
| `device.download` | Save a synthetic file and compare its hash. Cancel the next save, then revoke access during transfer. Expect no completion claim for either and no surviving transfer. |
| `device.layout` | Rotate, zoom, open the keyboard and use the platform screen reader. Check visible focus, dialog dismissal, safe areas and access to recovery. Reorder a compact dashboard, edit desktop geometry in the other UI and compare after reopening. |
| `device.atlas` | Create a two-card board in official on Desktop. Select Atlas only on the phone. Under Dashboards move the second card first on mobile, while resizing the first card on Desktop. Check both orders after reopening. Race two edits to the same profile and verify the conflict copy. Sync to a peer and compare both layouts. Open official once on the phone, reload to Atlas and switch back permanently. Check module grants and the Desktop choice throughout. |
| `device.controls` | In Atlas open Client settings, return and cancel a hub switch. On mobile pull at the top of Modules, then try in a module frame and a dashboard form: only the list should reload. Confirm Disconnect during an app launch. No late result may open an app. |
| `device.limits` | Disable an optional native capability. Expect a specific unavailable action. On Android without document-start support, verify update guidance, Retry and Disconnect; without separate profiles, only full apps are unavailable. |

Repeat Desktop on Linux, Windows and macOS. On Linux, open two apps beside
the dashboard. Navigate the dashboard, raise the first app again and verify
the other stays open. Try Back, Alt+Left, Close app, Ctrl+W, zoom and recovery.
Confirm the dashboard stays usable
and a rejected socket never reports Open. Repeat Android and iOS using
each available transport. For Connect use two simultaneous hubs, replace
the service worker, and confirm explicit reconnect without cross-tab routing.
Stop the test hubs and remove only the disposable profiles after the run.
