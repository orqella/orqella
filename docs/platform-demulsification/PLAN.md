# Orqella 1.0: settings, continuity and independent apps

**Investigation and proposed implementation plan · 30 December 2026**

Versioned program copy. See the [branch/PR tracker](README.md) for execution
status and repository ownership. `worktrees/...` references in the historical
source inventory name investigation checkouts, not paths inside this repository.

**Approved changes to this proposal:** [D001–D002](DECISIONS.md) establish
built-in independent hosting and a major-release redesign without backward
compatibility requirements. Those decisions supersede legacy-client/API/URL
compatibility recommendations below. Preserve user data with explicit migration.

## Recommendation

Make Orqella’s main window a **control center**: Home, search, app discovery, Build, settings and computer selection. Open **apps and boards as independent destinations**, with their own lifetime, address and restoration state.

Treat these as three connected 1.0 milestones:

1. **Settings you can navigate:** a sidebar and small task-oriented pages, with technical information available on demand.
2. **Continuity you can trust:** one calm opening experience; returning to an app normally resumes its existing view.
3. **Apps that stand on their own:** closing, navigating or refreshing the control center does not end another app’s work. Routine reconnection and sign-in renewal happen within that app.

This is feasible incrementally. The important work is **separating view lifetime, connection lifetime and authorization lifetime**. Merely changing tabs into windows or hiding loading messages would leave the underlying problems.

**Deliverables from this investigation**

- This source-grounded plan, including implementation boundaries, migration and release gates.
- [Interactive presentation prototype](prototype/index.html): sidebar settings, launcher, independent sample app/board tabs, and simulated opening/reconnect/access states.
- [Prototype instructions and validation](prototype/README.md).

The prototype is a design study with sample data. Transport renewal, native window independence and durable app authorization still require the technical spikes below.

## 1. Baseline and findings

### Which code this plan describes

The workspace root is a collection of repositories and investigations. Its obvious `orqella/`, `orqella-shell/`, `mobile/` and `website/` checkouts are on older branches; treating them as the latest product would repeat completed work.

| Component | Inspected baseline | Local source |
|---|---|---|
| Running hub | Core 0.29.0, `b345129`, eoluDESK; read-only MCP status | Running service |
| Released Core / Kit | `b345129` | `worktrees/ux-core-release/` |
| Released Desktop 0.7.3 | `c8d64c2` | `worktrees/ux-mac-start/client/` |
| Dashboard 0.10.3 | `5894ab8` | `worktrees/ux-dashboard-brand/` |
| Mobile 0.13.1 source | `d3ec3a2` | `worktrees/ux-comfy-home/` |
| Focus 0.2.1 source | `5799b31` | `worktrees/ux-focus/` |
| Website / Connect | `d3c6ef7` | `worktrees/ux-site/` |
| In-flight private connectivity | Core `8394e2c` and the client RC branches | `worktrees/private-rc-*`; [pending integration PRs](README.md#integration-baseline) |

The read-only hub check does not establish which native build or installed interface the user saw. No physical phone startup trace was captured in this investigation.

The workspace-only 23 December UX review (`ORQELLA_UX_REVIEW_2026-12-23.md`) and work log (`UX_REVIEW_PROGRESS.md`) already cover many valuable refinements: settings jump links, Build draft handling, recovery guidance, Focus shortcuts, scoped icons and some retained-view reconnection. This plan builds on those changes. “Task-based settings” being checked off there does not mean a sidebar/page redesign has happened.

### Findings supported by the source

| Finding | Evidence | Consequence |
|---|---|---|
| Settings still has five tabs, with a large General page and jump links | Dashboard `js/settings.js:336–423,1376–1510` | Navigation is an arrangement of existing panels, rather than a coherent set of small pages. |
| Routine settings begin with running-component details | Same file `1400–1406`: origin, daemon version, build and activity logging alongside “What’s running” | Diagnostic information occupies the most valuable space. |
| General mixes different scopes and workflows | Mobile preferences, hub theme, remote access, fleet updates, backups, shell updates and catalog in the same renderer | The user must repeatedly infer what a control affects. |
| Installed-shell launch normally uses the daemon controller | Core `src/http/shell.rs:57–84`; `src/assets/control.js:593–642` | Launch checks session, fetches products, resolves selection and navigates to the chosen document. |
| The normal controller initially presents recovery UI | Core `src/assets/control.html:25–40`, followed by Dashboard `index.html:18` | “Shells and recovery” / “Checking access” can appear during a successful launch, followed by the shell’s own access screen. |
| Some shell lifecycle paths deliberately reload | Dashboard `js/session.js:20–43`: expired/locked handling, `pagehide`, restored `pageshow` | A recoverable interruption or history restoration can become another full boot. These paths also enforce existing authorization boundaries, so removing the reload alone is insufficient. |
| Kit already distinguishes connection loss from lock | Core `shell-kit/kit.js:429–591` | It pauses/resumes watches for the same session. Reuse this work; extend its continuity contract rather than implement a parallel retry engine. |
| Mobile already tries to retain the dashboard | Android `TunnelController.kt:569–648`; iOS `ContentView.swift:82–159` | The problem is not simply “there is no resume support.” A retained healthy route has a fast path. |
| Replacing the endpoint can still replace the document | Android `MainActivity.kt:1978–1982`; iOS `ContentView.swift:113,183–188` | An embedded bridge restart can discard the view despite the retained-view intent. iOS explicitly closes the app surface on endpoint change. |
| Renderer death is a separate recovery case | iOS `ContentView.swift:2235–2240` | A destroyed document cannot be preserved in memory; restoration needs app-owned checkpoints. |
| Focus is a useful single-app host, but not the proposed lifetime model | Focus README; Desktop `lib.rs:1656–1683` | A Focus deep link can navigate the main window, with a warning about losing work and app windows. |
| Some full apps already use desktop top-level windows | Desktop `app_view.rs:217–274` | The Linux implementation explicitly closes the app when its owning dashboard starts navigating. A separate window is not yet an independent lifetime. |
| App grants remain tied to shell sessions | Core `src/http/app_access.rs:35–45,125–139`; `app_access/pages.rs`; `app_access/link.rs:83–133` | Better PWA renewal needs a real authorization-lifetime change. Longer-lived visual state alone cannot renew access. |
| Mobile icon restoration asks an unlocked dashboard for fresh access | Mobile `tsnetbridge/home_approval.go:162–180`; Mobile README automatic-connections section | A remembered icon approval does not currently mean a fully independent client. |
| Hosted Connect has a controller-tab transport owner | Website `connect/gateway-core.js:1–5`; `gateway-controller.js:252–322` | New tabs cannot assume the launcher’s in-memory connection will remain available. |
| Private connectivity adds another settings/lifecycle participant | RC Dashboard `js/settings.js` mounts `privateSettings`; private-route RC documentation | Design the new connection model across transports; include the pending controls in the settings migration. |

**Not established:** the exact provenance and timing of the user’s “loading shell” screen, which path caused a particular mobile reload, or the frequency of renderer termination. The traced paths explain plausible causes; M0 must correlate a real launch recording with events before attributing an individual incident.

## 2. Product model

### Three surfaces with explicit responsibilities

```text
Orqella control center              Independent work views
─────────────────────              ──────────────────────
Home / launcher      ── open ────►  Files · Studio
Search                              Terminal · Server
Browse / install apps               Overview board
Build and workshops                 Forwarded web app
Settings
Computer picker                     Each owns its route and view state.
                                    Each can reconnect without Home.

       Client connection runtime / platform transport adapter
                              │
              Hub session and scoped-access services
                              │
        Existing module RPC, grants, boards and app proxy
```

- **Core/control center** manages and launches work. A selected computer is the default for new launches and explicitly scoped administration.
- **App view** hosts a module page, including the host services it needs. Changing the control center’s computer never retargets an existing view.
- **Board view** hosts one board and its cards. It retains the board’s existing per-card machine assignments and shared layout semantics.
- **Forwarded app** remains a distinct case: Orqella transport authorization and the application’s own login are separate.
- **Recovery** remains daemon-owned and independently reachable. It appears when requested or when launch actually needs intervention.

“Independent” means no dependence on the **launcher document** staying alive. On native clients, a shared connection runtime may continue while any app window needs it. Exiting the entire native process is different from closing its control window.

### Default behavior by client

| Client | Default opening | Continuity expectation |
|---|---|---|
| Desktop | Independent top-level window | Reuse an existing matching view by default; offer an explicit second window. Closing Home leaves views running. |
| Browser with a usable hub route | Ordinary bookmarkable tab; allow normal browser link controls | Each tab boots and reconnects by itself. Browser settings decide tab versus window. |
| Hosted Connect | Independent destination with its own transport-capable entry | Must not require an invisible launcher tab. Transport ownership is a dedicated spike. |
| Native phone | Full-screen app destination with direct shortcut/deep-link entry | Cold launch that destination, establish its connection, and restore it without displaying Home first. |
| Installed web app / PWA | Stable app-specific entry and storage identity | Renew scoped access in that view when its own transport is available. |

Keep **Open here** as an explicit secondary action where useful. Do not automatically spawn windows during startup or interrupt an existing user task when a new shortcut arrives.

## 3. Milestone A — settings as small pages

### Information architecture

Desktop: a narrow settings sidebar, one content column, one heading, and a clear scope label. Avoid a second permanent navigation rail beside it. Mobile: a settings index that opens a full-width page with a Back action; do not compress the desktop sidebar into horizontal tabs.

The following route names are **proposed**, not current API or URL contracts.

| Group / page | Primary contents | Scope |
|---|---|---|
| Your experience / **General** | Startup destination, view restoration, opening preferences | This client/device |
| Your experience / **Appearance** | Theme preview/selection; custom-theme entry | Clearly distinguish preview on device from Apply to hub |
| Workspace / **Apps** | Searchable installed-app list; app detail with preferences and access | Named selected computer |
| Workspace / **Boards** | Create, rename, duplicate, copy, icon, remove | Serving hub; card targets remain explicit |
| Workspace / **Agents** | Build agent, conversation default and viewer configuration | Named owning computer; retain existing editor |
| System / **Computers** | Machine list, connection status, add/connect/wake, connection details | Connected hub and explicit target |
| System / **Access & devices** | Who can connect, paired devices, browser policy, independent-app approvals; private access when available | Named hub |
| System / **Updates** | Actionable updates and restart impact; fleet operation as a drill-down | Per component and machine |
| System / **Backups** | Last backup/verification, create, restore and retained-data recovery | Named computer |
| System / **Advanced** | Diagnostics, activity logging/history, developer settings, interface recovery | Per section |
| Footer / **About Orqella** | Product information; expandable “What’s running” | Viewing client + serving hub |

App detail is a small page under Apps, not a sixth top-level tab. Show preferences first; expose permissions, background-program controls, source, logs and removal in named sections/detail pages. Keep module-authored settings mounted while the user edits.

Move the catalog to **Browse apps** in the control center. Apps settings links there. Build is also a core destination; neither workflow should be a disguised portion of General.

### Information hierarchy

| Always visible | When useful | Behind details / support |
|---|---|---|
| Setting name, current value, affected computer/device, primary action | One short clarification; save state; restart impact; blocked feature; changed publisher/access | Hashes, commit IDs, API/protocol versions, filesystem paths, raw permission IDs, routine logs and inventory |
| Real access or data-loss consequences before the relevant action | Versions in update review; readable publisher/source information during install | Full verification evidence and raw diagnostic payloads |

The goal is to remove repeated exposition, not remove information needed to make a decision. An update requiring a restart should lead with affected work. A changed publisher should stay conspicuous; a routine digest should not.

### Implementation outline

1. Extract a small settings router and page registry from `js/settings.js`; keep the existing renderers/handlers usable during migration.
2. Give each page a stable URL, normal Back/Forward semantics, searchable labels and aliases (`modules → apps`, `dashboards → boards`, `daemon → about`).
3. Move data loading to the owning page. Opening Appearance must not initiate catalog, fleet, update and history requests.
4. Split scope from navigation: page models explicitly declare device, hub or target-machine scope. Freeze the target of an in-progress save/review.
5. Preserve unsaved forms and mounted module settings across navigation, or provide an explicit leave decision. Avoid whole-settings-root replacement on inventory refresh.
6. Migrate existing task links, search actions, install return paths and saved settings-tab state. Compatibility redirects select the correct page, rather than scroll a hidden General panel.
7. Keep all styling token-based. Use whitespace, consistent rows and restrained dividers; reduce nested cards and repeated status chips.
8. Add private-access controls to Access & devices through feature discovery when that RC lands. Missing support means the page omits that operation, not an error card on every visit.

**Done when:** every current setting has a documented destination; key tasks are reachable without scrolling through unrelated controls; settings search and Back work; 320 px and enlarged text have no horizontal overflow; navigation/refresh does not discard an edited form; idle Appearance loads only its own data.

## 4. Milestone B — one launch, genuine resume

### Separate the state dimensions

Do not collapse these into one `connected` boolean:

- **Transport:** available / reconnecting / offline.
- **Authorization:** checking / authorized / renewal needed / action required / revoked.
- **Document:** absent / mounted / suspended / renderer lost.
- **Application:** initializing / ready / stale / delivery unknown.

Native code owns transport facts. Core owns authorization. Kit coordinates the work view. **One presenter per view** owns what the user sees; the native banner, chooser, shell and module should not each narrate the same interruption.

| Situation | Presentation | Behavior |
|---|---|---|
| Cold launch, no retained document | One stable Orqella/app opening canvas | Prepare connection, validate authorization and choose the approved host behind it. Reveal the intended destination once. |
| Fast warm return | Existing view, no full-screen transition | Validate in background; withhold network mutations until authorization is current. Preserve local editing. |
| Brief network interruption | Retained view; delayed compact connection indicator | Pause privileged I/O; preserve DOM, focus, draft and scroll; refresh reads after recovery. |
| Sustained outage | Same view with “Offline” and Retry / connection details | Keep the target fixed and distinguish old readings from live data. |
| Ordinary session expiration | In-place verification or sign-in | Reauthenticate the same principal/target before reattaching; no detour through Home. |
| Device lock | Privacy cover / native unlock | Keep recoverable state concealed; do not treat app switching as sign-out. |
| Revoked approval / changed identity | Action-required view | Stop access, do not silently renew, and do not attach the old view to a different user or machine. |
| Renderer/process killed | The same destination with a restoration state | Restore supported checkpoints after identity/access validation. No claim that arbitrary JS memory survives. |
| Broken or withdrawn interface | Deliberate recovery affordance | Use daemon recovery. Do not turn an ordinary network outage into an interface-selection problem. |

### Technical changes

**Launch**

- Separate a minimal normal bootstrap presentation from `control.html`’s recovery presentation. Both can reuse the existing controller mechanics.
- Retain required authorization and approved-generation checks. Optimize redundant reads only after recording the startup waterfall.
- Use the same visual tokens, background and title across native, bootstrap and shell transitions. An intentionally different emergency recovery page is fine.
- Add an optional adapter readiness/presentation contract, capability-negotiated. The native cover ends when the destination is ready to present or has a useful actionable failure.
- Start with one consistent canvas across the existing documents. A new privileged outer iframe around every shell is not required just to eliminate flashes.
- Resolve an already approved client/default choice without rendering a product chooser. Retain client preference, compatibility, pinned assets and registry-revision validation.

**Warm return**

- Keep native WebView identity separate from the current endpoint/token generation. Rebind the transport underneath a view where the origin and verified hub remain compatible.
- Consolidate foreground, network-change and timer triggers into one in-flight recovery operation per connection. Use cancellation/generation guards for obsolete completions.
- Extend Kit’s existing pause/resume path. Scope retries to safe reads and fresh session establishment; never replay writes or consumed app handoffs.
- Replace automatic reload-on-expiry with typed renewal/action-required outcomes. This needs Core/Kit/client coordination, not just deleting `location.reload()`.
- Handle back-forward restoration as suspend/revalidate/resume where supported. The present unconditional `pagehide → close` and `pageshow.persisted → reload` pair needs a coordinated replacement.
- Keep a fresh authorization revision separate from stable principal/installation identity. A newer session alone must not authorize reuse of old privileged state.

**Process loss**

- Introduce an optional module view-state contract: module-owned checkpoint and restore, schema/version, dirty state and restoration outcome.
- Save on meaningful edits and before backgrounding, not solely on unload. Bound size and retention; scope to principal, hub, target machine, installation and view.
- Start with Build, Agent Harness drafts, Files navigation, board editing and Terminal attachment metadata. Terminal reconnection does not resurrect a process lost with the daemon.
- For third-party apps without state support, preserve their own origin/storage and restore their route; describe restoration as best effort.
- On denied/revoked access, stop private I/O and conceal prior content. Do not restore a saved checkpoint into a different identity. Define clearing and recovery of drafts explicitly.

### Proposed UX budgets

These are **targets for validation**, not measured results from this investigation:

- Healthy warm return: **zero top-level navigations, zero frame remounts, zero full-screen loaders**.
- Delay reconnect messaging by approximately **800 ms**; suppress it if already recovered. Mutation gating takes effect immediately, regardless of indicator delay.
- Cold launch: at most **one visible opening canvas**, with no recovery/chooser flash on success. Do not add an artificial minimum wait.
- After a sustained wait (initial trial: **8 seconds**), offer a useful action and details rather than an indefinite spinner.
- Measure p50/p95 to retained-view interaction, authorization ready and first fresh app data separately. Start with 30 launches/resumes per representative route; validate longer idle separately.
- Physical-phone resume and memory cost are release gates; workstation timing or a narrow browser viewport does not substitute.

## 5. Milestone C — independent work views

### Reuse the host runtime, not raw module URLs

Opening `/m/<id>/` as a privileged top-level document is not the design. Module pages depend on the host bridge and sandbox/origin policy.

Extract/generalize a **small trusted Surface Host** from the existing Focus, board rendering and Shell Kit work:

- Hosts a module sandbox or one board’s card surfaces.
- Owns title, machine identity, route, connection presentation and optional app menu.
- Provides required host services: RPC/broker, downloads, directory picker, media, app launch, settings and checked cross-module navigation.
- Uses existing daemon grant enforcement and isolated/opaque module origins.
- Carries its own session lifecycle instead of borrowing an opener’s in-memory session object.
- Allows the core UI and third-party shells to invoke the same launch contract.

Focus is a strong implementation starting point, but **a full-dashboard Focus session and a scoped Home Screen approval are different authorities**. A small toolbar does not make a full shell session scoped. Define the full-session Surface Host and scoped standalone-app modes explicitly.

### Launch contract and address identity

Define a versioned, capability-advertised **destination descriptor** before choosing final URL spelling:

```text
hub identity
target machine identity
kind: module | board | forwarded app
module installation / board / mount identity
optional app-approved route
optional local view-instance identity
```

- URLs are stable destinations, not credentials. Keep tickets, session secrets, one-use handoffs and private draft data out of bookmarks.
- Separate a **shareable entry link** from private resume state. App-specific deep links need validation and explicit user intent; old shortcuts currently often open the entry page.
- Machine display names can change; links use verified identity. An unavailable/replaced target produces a specific error, never another machine’s copy.
- A title should read **Files · Studio**; show **via Desk** when needed to explain a remote hub.
- Opening the same destination normally focuses the existing native view. **New window** is explicit. In browsers, focusing/deduplicating is best effort; normal links must still work.
- Duplicate views must not share an unsent-draft slot. Board writes continue using existing revisions/conflict handling.
- Scope shared preferences separately from device view state. Changing Home’s computer picker does not change another window.

### Desktop

- Move transport/session ownership into a client connection manager keyed by verified hub and principal, with references from each view.
- Replace main-window-specific deep-link handling with destination dispatch. Create or focus the correct Surface Host window without navigating `main`.
- Remove the app-window lifetime’s dependence on dashboard navigation. Keep explicit close/logout/revocation signals separate.
- Closing Home keeps the application process/gateway alive while work windows remain. **Quit Orqella** and **Sign out** have explicit, distinct effects.
- Support multiple hubs without a global switch tearing down unrelated views. This likely requires refactoring current single-gateway assumptions, not only adding window constructors.
- Persist placement, last route and supported restore metadata per view. Platform window grouping, taskbar identity and close behavior require native checks on Linux, macOS and Windows.

### Browser and Connect

- Directly reachable hubs: open an ordinary destination URL in response to the user. The destination establishes its own host lifecycle, even if the launcher tab closes first.
- Use real anchors and `noopener`; respect Ctrl/⌘-click and “open in new tab.” Do not depend on `window.opener` to keep auth or transport alive.
- Show a usable link when programmatic opening is unavailable. Do not infer popup failure solely from a null `window.open` return when `noopener` is in use.
- Same-origin browser sessions may remain shared between trusted hosts; closing a tab is not logout. Define sign-out/revocation propagation deliberately.
- Hosted Connect needs its **own spike**. Its current controller tab owns transport. First evaluate an independently bootable controller per work tab; compare memory, sign-in repetition and battery cost.
- A shared transport worker/manager is an optimization only after supported-browser lifecycle tests. A service worker is not a guaranteed always-running connection daemon.
- Keep Connect’s existing shared-origin trust limitation explicit. Surface independence must not imply isolation that this route does not provide.

### Native mobile and PWAs

There are **two separate dependencies to remove**:

1. **Transport dependency:** can this view reach the hub without the main app running?
2. **Authorization dependency:** can it obtain fresh scoped access without an unlocked dashboard issuing another grant?

| Entry/transport | What is feasible | Remaining work |
|---|---|---|
| Native app shortcut | Foreground the requested destination and start its native connection runtime directly | Destination dispatch, secure saved identity, independent host, restoration |
| PWA with functioning system Tailscale route | Reach the hub independently of Mobile; direct mode already supplies part of this | Durable scoped enrollment and independent renewal |
| PWA relying only on Mobile’s embedded bridge | Works while that bridge is available; cannot guarantee availability after Mobile is suspended/killed | Provide a genuine independent route or clearly identify the dependency |
| PWA owning its browser transport | Potentially independent while foregrounded | Prove cold/repeated login, resource use and platform support; Connect work is relevant but not already a solution |
| Forwarded application with its own login | Orqella can renew its access layer | The application may still require sign-in; handle it inside the app where supported |
| Opt-in private transport | Fit the same destination/lifecycle model | Preserve the RC’s route/identity checks and distribution gates; do not make 1.0 UX depend on its public rollout |

**Product promise:** a returning, still-approved user with an available route should not have to open Home merely to renew an app. Revocation, device re-enrollment, lost browser storage and third-party sign-in can still require action, preferably in the app itself.

Avoid making “always keep Mobile alive” the default fix. Mobile OS suspension makes that an unreliable product guarantee, and background keep-alive has battery/privacy costs.

### Durable scoped enrollment

Keep this as a separate design/review milestone with disposable fixtures:

- Separate **remembered device/app approval** from a short-lived live session. An approval must survive normal session expiry and hub restart without persisting the old shell session as authority.
- Bind approval to the verified hub, principal/device, app or board scope, installation/mount identity and reviewed permissions.
- Let the standalone host prove its own enrollment and request a fresh scoped session through a supported route. Reuse established authentication libraries and existing proof machinery; no new cryptographic scheme is needed.
- Enforce policy on renewal and requests. Permission expansion, replaced installation, changed principal or revoked approval must not silently regain access.
- Make logout scopes explicit: close view; disconnect this app; forget this device; sign out this hub. Ordinary expiry and explicit revocation must have different renewal outcomes.
- Define crash-safe storage, device loss, concurrent renewals, offline revocation, backup/restore behavior and atomic replacement before rollout. Older state must not resurrect retired approvals.
- Keep stable PWA origin/install identity during migration so browser storage and drafts remain. If a platform genuinely requires re-enrollment, make it a one-time guided transition.
- Preserve third-party app logout. Never replay an old one-use login link, resurrect a rejected app cookie, or silently copy a login across identities.

## 6. Proposed technical spikes

Run these in disposable homes/profiles and feature branches, with exact component pins. The presentation prototype is P0; it does not count as completion of P1–P5.

| Spike | Experiment | Evidence needed / decision |
|---|---|---|
| **P0 — information architecture** | Click through the supplied settings prototype; locate theme, app access, remote access, updates and diagnostics on desktop/phone widths | Validate labels and grouping with the user, then 3–5 unfamiliar users. Revise before porting every panel. |
| **P1 — retained document** | Use a real draft-bearing module; interrupt transport, resume, expire session, restart bridge, restore history, terminate renderer | Record document/frame identity, route, text and submissions. Identify exactly which cases can reuse the document and which require checkpoints. |
| **P2 — two independent views** | Open Files and a board from Home, then close/navigate/reload Home; switch Home’s computer and open a second hub | Views retain their original identity and work; one view closing does not close the other. Verify actual native windows plus ordinary browser tabs. |
| **P3 — independent enrollment** | Approved standalone module and board renew with the main app closed; expire live session and restart hub; then revoke approval | Routine renewal succeeds; revocation and changed installation block. No persistent shell credential introduced. Include simultaneous views. |
| **P4 — mobile reachability** | Physical Android and iPhone: native shortcut, PWA system route, embedded-only PWA; suspend and kill Mobile | Establish which modes genuinely launch independently. Record supported claims and any required setup. |
| **P5 — Connect ownership** | Close launcher/controller while two destination tabs are open; cold-open a bookmark; suspend/discard controller | Demonstrate independent ownership or choose a tested fallback. Measure overhead before committing to shared-worker infrastructure. |

P1/P2 should answer the biggest architectural questions before a large rewrite. P3/P4 determine the honest standalone-mobile promise.

## 7. Delivery sequence and ownership

Sizes indicate relative scope, not calendar commitments.

| Stage | Work | Primary owners | Dependencies / exit |
|---|---|---|---|
| **M0 — baseline + decisions** · S | Capture actual builds and startup/resume traces; inventory settings; agree IA and destination contract; run P0 | Dashboard, Core/Kit, clients | Source map and reproducible failure timeline |
| **M1 — settings redesign** · M | Router/sidebar, scoped pages, search, lazy loading, form retention, legacy routes and docs | Dashboard; Kit admin helpers where needed | All settings mapped; task-based acceptance passes |
| **M2 — calm launch + continuity** · L | Normal bootstrap presentation; lifecycle coordinator; native endpoint retention; typed renewal outcomes; P1 | Core/Kit + Desktop + Mobile + Dashboard | Warm return preserves document; cold startup has one presentation; no replay |
| **M3 — independent browser/desktop views** · L | Destination contract, Surface Host, board host, native connection ownership, launch dispatch; P2/P5 | Core/Kit + Focus/Dashboard + Desktop + Connect | Close Home with active work in two views; cold bookmarks work |
| **M4 — standalone mobile access** · XL / highest uncertainty | Durable scoped enrollment, in-app renewal, native direct entry, PWA route selection, storage-preserving migration; P3/P4 | Core auth/app-access + Mobile + web host | No routine main-app renewal dependency on claimed supported routes |
| **M5 — 1.0 hardening** · L | Process-loss restore, compatibility matrix, accessibility, performance/battery, staged rollout and public docs | All products + first-party modules | Release journeys below pass on packaged clients and physical devices |

M1 can proceed after the IA decision while P1–P5 run. M2 and the M3 runtime contract should be designed together. M4 must not be bolted onto a finished window implementation whose session lifetime still belongs to Home.

**First implementation slices**

1. Add observability for navigation/remount/recovery reasons and reproduce the reported phone return.
2. Introduce the settings router with **General, Appearance and About**; migrate existing links. Use this small slice to validate density and scope.
3. Separate the normal boot canvas from recovery without changing approval semantics.
4. Prove Files + board independence in browser and one desktop platform.
5. Prove independent renewal on one native phone and a PWA with its own reachable route.
6. Generalize only after those vertical slices pass.

### Repository boundaries

- **Core:** bootstrap delivery, typed session outcomes, persistent scoped approval, checked destination resolution, feature advertisement and docs.
- **Shell Kit:** shared lifecycle coordinator, Surface Host mechanics, launch contract, state hooks and conformance. Update downstream vendored Kit files together.
- **Dashboard:** control-center navigation, settings, launcher/search and management presentation.
- **Focus / independent interfaces:** reuse/generalize hosting where appropriate; preserve independent product selection rather than hardcoding Dashboard as the only valid host.
- **Desktop:** connection manager, native windows, deep links and restoration.
- **Mobile:** stable view identity, foreground destination entry, platform state/credential storage and standalone icon integration.
- **Website / Connect:** independent transport entry, bookmark routing, supported-mode guidance.
- **Modules:** opt-in draft/checkpoint support and app-specific sign-in/reconnect semantics.

Keep `/api/v1` additive; advertise new operations and negotiate supported behavior. Legacy clients should keep working through the existing integrated path. Missing capability is not permission to guess a fallback on a different machine.

## 8. Migration and rollback

1. Introduce the new hosts behind an **independent views** capability and opt-in client preference. New users can receive the default after the platform gates pass.
2. Preserve board IDs, per-card targets, layouts, installed app configuration, pins and recents. Migrate navigation state rather than replacing shared workspace documents.
3. Preserve existing `?module=`, Focus URLs and `orqella://module/...` entries through a destination resolver. Opening a shortcut must not change startup preference.
4. Keep old settings links as redirects/aliases. Published guides, CLI messages, search, recovery links and module settings actions must agree on the destination.
5. Keep existing Home Screen origins and local data; introduce enrollment-version migration separately from UI rollout.
6. Roll out daemon/Kit support before dependent client defaults. Update the embedded fallback after conformance with the new and previous clients.
7. Rollback disables new opening defaults and uses the existing host paths. Do not erase approvals or drafts to roll back presentation. If an older binary cannot interpret a new approval, fail closed for that approval and offer the compatible route.
8. Preserve the private-connectivity RC’s compatibility pins and opt-in status. Rebase its settings entry and lifecycle integration deliberately; its unresolved network validation is separate from a successful UI migration.

## 9. Acceptance journeys for 1.0

Run with exact packaged versions, feature set, OS/WebView/browser and route recorded. Existing tests are useful regression coverage, not evidence that these new journeys have passed.

### Settings

- Change theme, choose a Build agent, manage an app’s settings/access, connect a computer and find update status without General-page scrolling.
- Deep-link to each page, refresh, go Back, and follow a legacy link.
- Enter an unsaved form, receive an inventory update, visit another page and return.
- Long labels/machine names, keyboard-only navigation, 200% zoom, 320/390 px widths, screen-reader headings/focus and reduced motion.
- Confirm critical decisions retain readable consequences; ordinary pages contain no unsolicited hashes/build strings.

### Startup and state continuity

- Cold start with approved interface; no chooser/recovery flash.
- Warm return after 10 seconds, 5 minutes and overnight; Wi-Fi ↔ cellular; hub sleeping/offline; bridge restart.
- Check draft contents, selection, scroll, active route, frame identity and any pending job ID.
- Expire session, restart daemon, change/revoke approval, switch user, restore browser history and terminate renderer. Expectations differ explicitly for each.
- Interrupt a submission before/after acceptance: no automatic duplicate, and “delivery unknown” is distinguishable from confirmed failure.
- An interface update does not reload active work automatically.

### Independent views and authorization

- Open a module, a multi-machine board and a forwarded app. Close Home, reload Home, change its selected computer, then open another hub.
- Each view stays on its original target, with correct title and working host services.
- Close one work view; others continue. Explicit sign-out/revocation affects precisely its intended scope.
- Cold-open saved module/board links without Home; test duplicate views and separate drafts.
- Renew an approved native shortcut/PWA after expiry and hub restart without opening the control center, for every mode advertised as independent.
- When transport is unavailable, show the real requirement in the app. Do not mislabel it as expired authentication.
- Revoke the standalone enrollment; replayed old state or an older backup must not restore access.
- Application-owned login expiry/logout is handled separately from Orqella access.

### Platform matrix

| Required lane | What it establishes |
|---|---|
| Chromium, Firefox, Safari/WebKit | Links, navigation, lifecycle behavior and browser storage; Linux WebKit alone does not prove Safari/iOS behavior |
| Linux, macOS, Windows packaged Desktop | Native window ownership, deep links, close/quit, persistence and recovery |
| Physical Android and iPhone | Background/suspension, process loss, keyboard, lock, installed icons, battery and route changes |
| Local, direct/system Tailscale, embedded Mobile and hosted Connect | Real route-specific capability and independence |
| Private RC, if included in the tested build | No regression to its approved identity/routing model; retain its separate release gates |
| Old client/new hub and new client/old hub | Honest capability fallback, stable data and no accidental default migration |

## 10. Decisions to confirm

Recommended starting decisions:

1. **Independent views are the default destination model**, with “Open here” secondary.
2. **The control center defaults to Home**, while reopening a specific app shortcut resumes that app. “Restore workspace” is a device preference.
3. **Keep Apps and Boards as everyday nouns**; reserve shell/module/daemon for technical information.
4. **General is device-scoped.** Hub-wide settings clearly name the hub; target-specific pages name the target.
5. **Routine reauthentication belongs in the work view.** A missing route or revoked approval still produces an explicit action.
6. **Do not require background keep-alive for the core mobile experience.** For standalone PWAs, commit only to independently reachable modes until P4 proves more.

Open decisions after spikes: whether Surface Host ships as an embedded platform entry or a default independent product; the precise durable-enrollment policy; browser transport sharing; app-specific checkpoint scope; and which mobile routes qualify for the 1.0 standalone promise.

## 11. Evidence limits and external references

This investigation traced source and existing release evidence, read current hub status, and built a presentation prototype. It did not change production services, approvals, transport settings or installed interfaces. Native/PWA independence is a proposal until its spike passes.

Context7 documentation lookup was attempted but required authentication. Browser constraints were checked against the primary references below instead. Apple’s lifecycle page did not expose substantive text through the fetch tool; physical iOS behavior and relevant platform APIs still need validation on a Mac/iPhone.

- [MDN: window.open](https://developer.mozilla.org/en-US/docs/Web/API/Window/open) — user activation, tab/window policy and `noopener` behavior.
- [Chrome: Page Lifecycle API](https://developer.chrome.com/docs/web-platform/page-lifecycle-api) — hidden/frozen/discarded states, state persistence and unreliable termination callbacks. Do not assume Chromium-specific events exist everywhere.
- [Android: manage WebView](https://developer.android.com/develop/ui/views/layout/webapps/managing-webview) — renderer loss requires a new WebView; navigation-state restoration is not preservation of arbitrary JavaScript memory.
- [Apple: app lifecycle](https://developer.apple.com/documentation/uikit/managing-your-app-s-life-cycle) — reference for the device-validation phase.
- [Core architecture](../ARCHITECTURE.md), [security/authorization contract](../SECURITY.md), [shell wire contract](../shell/WIRE.md).
- Historical workspace records: `ORQELLA_UX_REVIEW_2026-12-23.md`, `UX_REVIEW_PROGRESS.md`, and `research/freenet-rendezvous-20261227/STATUS.md`. These were not published with this plan; see the [integration tracker](README.md#integration-baseline) for the corresponding pending PRs.

**Next milestone:** approve the information architecture and destination model, then execute M0/P1/P2 with a draft-bearing module and a real phone before committing to the full runtime refactor.
