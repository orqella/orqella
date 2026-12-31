# Settings migration inventory

M0 source inventory, 30 December 2026. Dashboard baseline `5894ab8`;
entry points are in `js/settings.js` unless noted. This is a migration map,
not a claim that the pages have already shipped.

## Navigation and control ownership

| Current controls / entry | New destination | Owner / behavior to retain |
| --- | --- | --- |
| Mobile keep-screen-on, background connection (`mobileSettings`) | General | Device; native event feedback and actual platform availability |
| Native switch hub / connection settings / disconnect | Computers / current connection | Device connection; disconnect is not logout or revocation |
| Theme select, preview, apply, reset, reload (`themeSettings`) | Appearance | Hub selection; device-only preview; revision-checked explicit Apply |
| Theme prompt / running job | Appearance → Create theme | Hub job; preserve prompt and job identity on page changes |
| Theme override path | Appearance → Details | Hub; diagnostics are secondary |
| Running components, origin, API/build/commit (`generalSettings`) | About → Technical information | Distinguish viewing client from serving hub |
| Log Events toggle (`auditToggle`) | Advanced | Hub; independent from About |
| Change history (`changeHistory`, `developerHistory`) | Advanced → Activity | Hub; fetch only when opened |
| Machine status / route labels (`machineList`) | Computers | Machine inventory; preserve stable IDs, denial and offline states |
| Per-machine daemon check/apply/restart / result receipts | Updates → Computers | Exact reviewed machine/release; uncertain writes are not replayed |
| Manual pairing creation and URL/code entry (`pairingPanel`) | Computers → Add computer | Serving hub and explicit target; preserve pending input and claim scope |
| Paired-device review and revocation (`pairedDevices`) | Access & devices | Hub; independent network access can remain |
| Direct enable/disable/repair, Serve status/address (`directSettings`) | Access & devices → Network access | Hub; actual ACL/policy audience and unfinished cleanup remain visible |
| Tailscale setup link and peer discovery | Computers / network details | Hub network state; no implicit access grants |
| Full backup guidance/status (`backupSettings`) | Backups | Named computer; no invented archive creation UI |
| Shell status/check/apply, fleet results/retry (`shellSettings`) | Updates → Interfaces | Per-machine outcomes; separate pending update and active document |
| Shell chooser/repair link | Advanced → Interface recovery | Core-owned recovery remains independently reachable |
| Catalog, sources, filter, install review (`moduleIndexSettings`) | Browse apps (control-center destination) | Selected target; freeze catalog/source/release during review |
| Git URL/path install, branch, signed ZIP import | Browse apps → Other sources | Target; ZIP local-hub restriction and explicit review |
| Build button (`newModule`) | Build | Core destination; preserve existing Build drafts/job ownership |
| Installed module picker / generic and custom settings | Apps → App detail | Selected installation; retain edited form and mounted module document |
| App enable/disable, page visibility, Open, card placement | Apps → App detail | Separate shared installation state from device presentation |
| App access, pending changes, helper policy/restart/log | Apps → Access / Troubleshooting | Exact installation/permission revision; module-owned settings stay separate |
| Source/Git status, developer update/checkpoint, dependencies | Apps → Details | Technical details on demand |
| Export / uninstall / retained-data/code restore | Apps → Data & recovery | Preserve code/data distinction, consequences and recovery points |
| Board create/rename/copy/sync/icon/delete (`renderSettingsDashboards`) | Boards | Shared hub definitions; per-card machine identity and conflict handling |
| Build agent/preset/args/env/timeout/viewer (`buildSettings`) | Agents → Build | Serving hub; preserve explicit revision-checked Save |
| Harness registry, conversation default, workspace settings | Agents → Conversation settings → Apps / Agent Harness | Link to one module-owned editor; avoid duplicate editors with competing drafts |
| Fleet module matrix/filter/updates (`js/fleet.js`) | Updates → Apps across computers | Per-node results, checked releases and in-progress operation identity |
| Pending private RC enrollment settings | Access & devices | Feature-owned integration after the separate RC is reconciled |

## Structural constraints discovered

1. `renderSettings()` replaces the root and releases settings frames.
   `showSettingsTab()` also releases frames before each navigation. Hiding a
   tab is therefore not sufficient for editor continuity.
2. General currently mounts theme, catalog, machines, Direct, shell updates,
   backups and history together. Initial entry triggers catalog, Direct,
   shell-status and update-receipt work even if the user only wants a theme.
3. General's DOM is retained across tab changes within one visit, but a root
   refresh loses it. Module/agent editors have different lifetimes.
4. Multiple handlers look up controls by global ID after awaiting a request.
   Extracting pages requires owning-page references/cancellation, not just
   moving markup or allowing multiple duplicate-ID panels.
5. App detail and Agents can both host Agent Harness settings. A shared editor
   instance or an explicit leave/restore contract is required.
6. `app.js` removes the `?settings=` task after boot. Stable settings URLs need
   an actual router, not another task-to-scroll shortcut.
7. Fleet results and module changes are asynchronous and scoped to explicit
   targets. Navigation must not make their completions apply to a new target.

## Implementation sequence

1. Extract Appearance as a page with an owning mount and lazy initial work;
   use it to establish route, Back, focus, dirty state and scope.
2. Extract About and Advanced separately; remove diagnostics from General.
3. Split network/pairing, updates and catalog into their owning destinations.
4. Move agent/app editors onto the same retained-view contract; apply
   inventory changes without remounting unaffected editors.
5. Complete mobile index navigation, search, cross-page actions and all task
   acceptance journeys. Remove the old monolithic General renderer.

No legacy URL or client compatibility layer is required under D002. Existing
saved content and in-progress forms still require intentional preservation.

## Implementation update

The baseline constraints above describe the starting point. Settings now has
lazy, stationary page mounts and scoped URLs. App-owned settings documents stay
mounted across settings-page/app selection, with host access paused while hidden.
App configuration revision changes retain the old draft with an explicit reload.
Build-agent fields and board name/icon drafts survive settings navigation.
Page-name/task-alias search does not preload results.

Phone settings now uses a searchable index and full-width pages with a Back
action; the index participates in browser history.
Settings has a stationary owning root across Home, Build and module navigation.
Changing computers asks before discarding drafts or app-owned editors; accepting
opens the same settings page for the new computer. Session end clears retained
content. Browser leave guards protect document-local drafts where supported.
App details now keep raw access metadata, source/developer tools, troubleshooting
and data recovery in named expandable sections. Activity links expand the owning
section before focusing its control, without fetching logs automatically.

Reviewed M1 batch (31 December 2026 implementation; parent acceptance completed):

- Settings navigation is grouped as **Your experience** (General, Appearance),
  **Workspace** (Apps, Boards, Agents), **System** (Computers, Access & devices,
  Updates, Backups, Advanced), and footer **About Orqella**. Empty groups are
  hidden while searching. `modules`, `dashboards` and `daemon` remain exact
  search aliases; `fleet` and `interface updates` locate Updates.
- **Updates** is a lazy landing page with per-action scope and restart/reload
  consequences and explicit drilldown buttons to Computers, interfaces and
  fleet. It performs no update/fleet/status reads until a drilldown opens.
  Interfaces and fleet remain checked deep-linkable pages with an accessible
  **Back to Updates** control; Updates nav is current while either is selected,
  and phone Back returns drilldown → Updates → settings index.
- **Browse apps** is an independent retained control-center view
  (`state.view = "catalog"`), not a Settings tab. `#catalogView` is stationary
  alongside `#settingsView` and `#corePage`. Its canonical checked route is
  `?browse=apps&browseHub=<hub>&browseNode=<node>&browseMachine=<machine>`;
  legacy `?settings=catalog` redirects to it. Restore validates fresh hub/target
  identity using `node.machine_id || node.id` and shows **Browse apps
  unavailable** on mismatch or removal. Fresh node-inventory reads are required
  for in-app route activation; a failed read shows an actionable **Try again**
  state instead of trusting cached identity, leaves retained draft DOM intact,
  and recovers the route on retry. Overlapping async restores and target
  switches are generation-fenced so stale completions cannot replace a newer
  route or mutate its machine. Store persists only the checked catalogue
  descriptor. Inputs, search and selected source remain local-only DOM drafts
  across Home/Settings/Build and are never stored in URLs, history or browser
  storage. Target changes ask before discarding Settings/Browse drafts or
  closing app-owned editors; accepted target changes, hub changes and session
  end purge affected content. App-authored settings iframes stay mounted and
  paused while hidden. Install review remains view/target-frozen; successful
  installs open the selected installation in Apps for permission review and
  Back returns to retained Browse apps.
- **General** carries the D010 startup preference (`Resume last workspace`
  default, or `Always open Home`), scoped to this client/hub/installation.
  Explicit app/page/settings shortcuts override startup; reload retains the
  current view; invalid or failed persistent writes return false and revert the
  control without appearing saved.
- Parent verification for this batch: JavaScript syntax and whitespace checks
  passed; the final full Dashboard suite passed **236 tests, 0 failed,
  0 skipped** (including isolated real-daemon integration and the route-restore,
  fresh-inventory failure/retry, stale-rejection and cross-node switch
  regressions), independently rerun by the parent with log
  `/tmp/opencode/platform-demulsification-integration/browse-dashboard-parent-final.log`.
  This does not establish platform/physical-device or assistive-technology
  acceptance. Final task acceptance and platform testing remain open.
