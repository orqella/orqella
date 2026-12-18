# Home Screen modules and independent web apps — preview

This is an opt-in contract for a test hub and Mobile 0.8.0. It has been
exercised with simulated Serve and `whois`, not on a live tailnet. The
ordinary mobile bridge, Android pins and launcher entries need no new route.

## Standalone module pages

Open an enabled module page on the selected machine. In the official
dashboard open the menu and choose **Add to Home Screen**; in Atlas use
the action on the expanded page. In the preview, use **Home Screen** for
Android pins, launcher entries or a browser installation. The background
option works with embedded or system Tailscale and needs Mobile running
and unlocked. Browser approval belongs to one profile, hub and target.
Open the installed icon before approving; compare the labels in both views.

Custom modules need no changes. The icon opens the module's page entry
on that machine, not a settings view, card or a saved internal location.
The standalone host supports the module SDK, same-module navigation,
fullscreen and the recording broker where the client permits them. It
has no dashboard navigation, file picker, full-app launcher or download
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

## Operator configuration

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
