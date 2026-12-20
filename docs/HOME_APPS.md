# Home Screen dashboards, modules and independent web apps — preview

Orqella 0.26.0 and a Mobile build with Home Screen v2 use a single browser installation for
both routes. The shared transport has been exercised with simulated Serve
and `whois`. Android pins and launcher entries still open the native view.

Upgrade both ends together. Re-enroll once from Mobile to replace the old
browser signing identity with ML-DSA-65. Keep the same origin and browser
storage for drafts and app data. An interrupted operation needs a new action.

## Standalone dashboards

With the matching Home Screen v2 clients and Dashboard 0.8.1 or later,
open a saved dashboard in the official shell,
choose **Add to Home Screen**, and review the listed cards and permissions.
Continue in the setup sheet, install from the browser and compare the
approval labels. In **Settings → Dashboards**, choose **Set icon** to draw
a 5×5 mark before installing. The phone may retain the original name and
icon until you install again.

The standalone view identifies each card's source and uses the saved
mobile order and row heights. Copies of the same module on different
machines require separate approval and keep separate storage. A dashboard
received through Fleet Sync needs its own review on the destination.
Tap a card's title to open its page, then the dashboard name to return. Cards
without a page stay interactive in place. While visible, the view refreshes
name, layout and membership every five seconds without recreating retained
frames. Removing a card retires its live access immediately. Deleting the
dashboard invalidates the installation, even if the same ID is reused.

Only visible, enabled overview cards with verified installation continuity
are eligible. Automatic defaults apply locally; select remote cards explicitly
on a verified Tailscale fleet machine. Unavailable machines are omitted.
One installation supports up to 64 cards across the hub and 16 fleet peers.
Use **Add to Home Screen** again to approve a new set of cards, replacement
installations or changed permissions. A different approval set creates a
separate browser identity. Disconnect obsolete installations in Mobile.

**Wire contract.** `dashboards.home` is advertised to clients announcing
both `OrqellaPageBridge/1` and `OrqellaDashboardBridge/1`. A live shell
session and its revision are required to `POST /api/v1/dashboards/access`
with `{machine, dashboard, review:true}`. Review returns `title`, `cards`,
`limited` and an ordered `approved` digest list. After confirmation, send
`{machine, dashboard, approved}` to get the one-use `code` and `origin`.
The native scope uses `[machine,"local","dashboard:<id>:<comma-separated digests>"]`.
Restore sends the same list as `approved` and requires the original host.
The hub intersects the list with the live saved definition, verified machines,
installation identities and granted permissions. Digests alone grant nothing.
`homeIcon` is an optional seven-digit hexadecimal bitmap in the dashboard
definition (bit zero is top left, row-major; empty resets to automatic).

The page grant exposes only the projected `/api/v1/home-dashboard` view,
scoped module and node data, and the same broker operations and resources
as standalone modules. It cannot edit dashboards, install modules, review
permissions or launch forwarded apps. Each card uses an opaque frame and
the hub checks its own instance and permission generations on dispatch.

## One module on multiple machines

For modules declaring `[instances] navigation = 1`, choose **Add to Home
Screen → Choose machines**. Check the publisher and grants of each installation.
An icon uses the issuing hub even for remote pages. The hub can serve a
peer-only group. Remote members require live verified Tailscale fleet identity
and installation continuity. A paired LAN route alone is insufficient.

Use the module's machine button to switch, or **Choose machine** when the
last machine is unavailable. Storage and permissions stay with each copy.
To edit a group choose **Add to Home Screen → Manage** and approve the
existing icon again. New installations, code or permission changes require
review. Return with the same verified Tailscale login, local bootstrap
identity or native pairing that created the group. Other dashboard users
can create their own groups but cannot list, restore or edit yours.
Deleting the group retires its identity. **Review changes** means a live
installation no longer matches this icon's approval. Recheck those machines
in **Manage**, tap **Continue**, and approve the existing icon. Keep the
icon and site data. **Unavailable** means the hub could not verify a live
installation; reconnect the machine and open the picker again.

**Wire contract.** `instances.home` needs `OrqellaPageBridge/1` and
`OrqellaInstancesBridge/1`. The authenticated dashboard posts `machine`,
`module` and `action: "review"` to `/api/v1/instances/access` for eligible
members and saved groups. `save` takes a node-to-receipt map `members`;
edits, `delete` and `restore` require the exact `group` and `revision`.
The stable icon scope excludes the revision, but renewal requires it.
The host activates each verified member through `/api/v1/home-instances`
and sends that member's `X-Orqella-View` on subsequent module requests.
An unavailable row may carry `review_required: true` for the trusted picker.
It contains only the saved node and name, state and reason, never the new
installation's metadata or a selectable revision.
A switch replaces the previous view, retiring its resources, sockets and
pending replies. A tabbed page can instead keep one sandbox per approved
machine. **＋** opens the host's chooser, including the current machine.
Each additional machine gets a separate view without replacing another.
Closing its last tab detaches the unused view. Single-machine icons do
not inherit the dashboard's machine list or acquire group access.

## Standalone module pages

Open an enabled module page on the selected machine. In the official
dashboard open the menu and choose **Add to Home Screen**; in Atlas use
the action on the expanded page. Choose **Add to Home Screen** in the
setup sheet, then use the browser's install action. For a forwarded app,
open **Home Screen** after sign-in. Browser approval belongs to one
profile, hub and target.
Open the installed icon before approving; compare the labels in both views.

Custom modules need no changes. The icon opens the module's page entry
on that machine, not a settings view, card or a saved internal location.
The standalone host supports the module SDK, same-module navigation,
[external HTTP(S) links](HOST_API.md#externalopen), fullscreen and the
recording broker where the client permits them. If the browser blocks a
new tab, the host offers **Open** or **Dismiss** with the destination host.
It has no dashboard navigation, file picker, full-app launcher or download
handler. Open the full dashboard for these actions. Enabling a page never
grants additional permissions. A peer must support verified machine
identity, module access revisions and checked grants.

**Wire contract.** The hub advertises `modules.home` in `/api/v1/info`
to dashboard clients announcing `OrqellaPageBridge/1`. This is a display
hint only. `POST /api/v1/pages/access` requires a live dashboard session,
its revision and `{machine, node, module}`. The one-use code expires after
30 seconds. The `.pages.orqella.invalid` hostname identifies the hub,
route, verified machine and module; it is never resolved. The bridge dials
the original hub, retaining its Host and supplying `X-Orqella-Page-Host`.
Never configure a proxy with a virtual page name.

The page grant cannot authenticate the dashboard or another module. The
host exposes one projected inventory entry, validates the installation
and forwards checked RPC through the normal permission machinery. The
module runs in an opaque sandbox. The bridge supplies `~oq-` paths for
read-only frame resources, without giving the frame a cookie or a native
adapter. Media and sockets have separate capabilities. Lock and grant
replacement cancel the native and background streams. Reconnect by
opening the same dashboard; never replay an interrupted submission.

## Automatic connections

Standard builds offer both routes on loopback-only dashboard hubs with
Direct over Tailscale and browser control enabled. Mobile discovers the
protocol during native grant redemption. The existing Serve listener
handles all eligible icons. No `home_apps` entry, per-app DNS or certificate
is involved. Older hubs keep the background bridge.

The icon prefers verified system Tailscale and can use the unlocked Mobile
bridge if that connection is unavailable. Direct access can continue after
Mobile closes or locks. **Disconnect web app** revokes access; deleting the
icon does not. If the hub cannot confirm disconnection, reconnect and retry.
Use **Upgrade existing icon** to review and renew a previous bridge approval.

- The native client obtains a short-lived, single-use system node proof
  separately from the application grant. Registration binds the approved
  browser key, destination digest, native relay and verified system node.
  Only the installation owner can replace or disconnect the registration.
  With no system proof, the relay can still enroll. A later unlocked Mobile
  renewal can add the first verified system node. A changed node requires
  explicit approval.
  Device-paired sessions and unsupported destinations keep the bridge path.
- An icon signs each operation with its origin, generation, route, timestamp,
  unique ID, method, path, selected headers and body digest. The hub checks
  the Serve identity and admits each ID once across both routes. The
  worker only chooses a route before dispatch. Check uncertain results in
  the app before submitting again.
- Forwarded responses travel as bytes plus selected metadata. Third-party
  scripts execute on the icon origin. Explicit app bearer headers and the
  ComfyUI user selector travel inside the signed HTTP envelope; ambient
  transport credentials are discarded. An in-memory cookie store belongs to
  one link; neither the browser nor a sibling receives the upstream cookies.
  The original parent session limits access to at most 24 hours. Disconnect,
  expiry and daemon restart invalidate live access. A new grant by itself
  cannot recreate a discarded upstream session.
- For the default local OpenCode app, reconnecting the same Mobile node,
  owner and icon under the same verified dashboard identity preserves the
  live editor and its original expiry. After expiry or a hub restart, unlock
  Mobile to get a fresh grant. With Mobile and the hub updated, approve
  **Refresh icon login** once on the existing icon to enable sign-in recovery.
  Mobile checks the current OpenCode session in the isolated native profile
  against the one approved for this icon. A changed or missing login cannot
  be substituted. The hub checks a separate fingerprint under
  `data/home-logins/`, bound to the owner, login, native node, dashboard
  principal, origin, browser key and exact destination. Only comparison
  digests persist outside the native profile. Neither digest grants access.
  Disconnect, replacement approval, an upstream 401 or an icon session
  cookie change retires the previous fingerprint. Sign in and refresh the
  existing icon again if necessary. No pairing link or prompt is replayed.
- Page links retain the Kit sandbox, instance checks and RPC grants.
  Only scoped module resources are available to opaque frames. A verified
  fleet peer must also provide a module continuity digest. A different live
  instance gets a new generation even if the installed code is unchanged.
  Forwarded applications on remote machines remain bridge-only.

## Legacy independent HTTPS icons (0.8) — operator configuration

The following setup applies only to the separate HTTPS installation path.
It is not required for automatic connections.

Use a trusted local full app that already opens through its own `[[proxy]]`
host. In the hub's existing configuration, add a binding like this:

```toml
[[tailnet.home_apps]]
mount = "demo"
host = "demo.example.ts.net"
machine_id = "replace-with-the-existing-hub-machine-id"
app_host = "demo.orqella.localhost"
upstream = "http://127.0.0.1:8080"
```

`mount`, `app_host` and `upstream` must exactly match the local proxy's
`id`, `host` and `base_url`. Do not put credentials, a query or a fragment
in the upstream.

For a **local module page** use a separate service and a unique mount
label, with no corresponding proxy, `app_host` or `upstream`:

```toml
[[tailnet.home_apps]]
mount = "probe"
module = "custom.probe"
host = "probe.example.ts.net"
machine_id = "replace-with-the-existing-hub-machine-id"
```

Map this service to `/__orqella_home_service/probe/` as below. One binding
per module. A module browser gets a separate scoped page session and
stream generation, not an upstream account or dashboard cookie. Static
assets can load without a browser cookie from the paired device; top-level
and module HTML require the cookie. Test nested HTML on the intended client.

For either type the server must be loopback-only with the dashboard enabled,
and `tailnet.enabled` and `tailnet.browser_control` must be true. Use a
dedicated lowercase service name in the hub's own `.ts.net` DNS suffix, never
the hub's name, an alias for another app, or a different port on the same
host. Keep the service bound to that machine alone. A peer, a replicated
service with multiple backends, and a session authenticated by Orqella device
pairing are unsupported.

The operator owns DNS, the certificate, access policy and ingress. No
module or mobile request creates them. Map the service's entire HTTPS root
on port 443 to the following **fixed backend**, including the path:

```text
https://demo.example.ts.net/
    → http://127.0.0.1:9477/__orqella_home_service/demo/
```

Use the actual existing daemon port. Select this backend by service identity
and TLS SNI, independently of the HTTP Host. Append the original escaped
request path and query, preserving the trailing slash for `/`. Preserve
Host and WebSocket upgrades. The service must overwrite forwarding and
identity headers from trusted Tailscale metadata, including the actual
client IP, HTTPS scheme and login. Never use public Funnel or a generic
unprefixed proxy to the daemon. Both the backend path and reserved hosts
are intercepted before the main router; a mismatched Host or mount fails
closed. The prefix is a routing guard, not a secret.

Restrict both service and hub ingress to the same intended devices and
users. `browser_users`, when nonempty, restricts all logins. Only user-owned
authorized clients with a matching login are eligible. Do not treat app
installation as a way to grant dashboard access to a new user. The service
origin is a permanent trust boundary: do not reuse it for another app or
machine, even after removing a binding.

## Native and browser contract

1. Open the local app normally from an authenticated system-Tailscale
   dashboard, or open a local module preview. A successful one-use code exchange
   advertises `X-Orqella-Home: direct-v1` for an eligible binding. The
   native client waits for a successful app response and any verified
   handoff. The daemon also checks handoff confirmation.
2. On explicit user action the native client sends `POST /__orqella_home/manage`
   to the original HTTPS hub with the canonical app Host (or virtual page
   routing header for modules), current grant
   cookie and `X-Orqella-Home: pair` or `stop`. No browser Origin, redirects
   or dashboard credential. The response contains either an install URL and
   eight-digit code, or `{"stopped":true}`. Never log cookies, codes or
   handoff URLs.
3. Install from `/__orqella_home/` and open `/__orqella_home/launch` in
   the intended browser profile. The code is submitted as a same-origin
   form POST, valid once for five minutes and at most five attempts on
   the matching Tailscale node. A new pairing immediately replaces the
   previous one on this node for this service, even before code entry.
4. The independent `__Host-orqella_home` cookie is Secure, HttpOnly,
   SameSite=Strict and bounded by the remaining parent session (at most
   24 hours from session issuance). Every request and upgrade checks fresh
   `whois`, the user and node, reviewed configuration and parent grant.
   Eight simultaneous lookups are allowed; the queue times out in five
   seconds. Measure app startup, fan-out and daemon load on a real hub.
5. For forwarded apps all paths, including `/api` and `/m`, go only to the configured
   upstream. The proxy strips private cookies and identity headers and
   drops upstream Domain cookies. Service workers, cross-site sign-in
    returns and apps requiring shared-domain cookies are unsupported.
    The independent browser signs into the upstream separately.
6. A stale JSON request denied by the independent gateway gets HTTP 403
   with a JSON `message`. Upstream responses, including an application's
   own 403, are not replaced with a pairing error. Never retry a submission
   automatically after losing a connection.

Stopping, replacing a pairing, ending its parent session, disabling Direct,
or changing the reviewed route invalidates access and closes live streams
and sockets. A daemon restart loses all pairings. Closing or locking mobile
does not signal revocation. Disconnect from the app's Home Screen menu;
also sign out upstream and clear browser storage if needed. These operations
cannot recall data already delivered. A changed network identity is checked
on the next request or upgrade, not continuously on an existing socket.

## Qualification and rollback

Use a disposable hub and spare clients. Verify TLS, service selection,
forwarded identity, source device changes, policy denial, wrong mount/Host,
encoded paths, browser installation, app sign-in, cold launch with mobile
stopped, expiry and socket shutdown. Verify that a service request for the
dashboard's session path cannot return dashboard data. Compare with Mobile's
`scripts/home-direct.mjs` and `src/http/app_access/home/tests.rs`.

To retire a route, disable its dedicated ingress first, remove the binding
and restart the test daemon. Clear site data and delete the icon on test
clients. Keep the hostname retired.
