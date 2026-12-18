# Independent Home Screen apps — experimental

This is an opt-in contract for a test hub and Mobile 0.8.0. It has been
exercised with simulated Serve and `whois`, not on a live tailnet. The
ordinary mobile bridge, Android pins and launcher entries need no new route.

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
in the upstream. The server must be loopback-only with the dashboard enabled,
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
   dashboard. A successful one-use code exchange on its canonical app Host
   advertises `X-Orqella-Home: direct-v1` for an eligible binding. The
   native client waits for a successful app response and any verified
   handoff. The daemon also checks handoff confirmation.
2. On explicit user action the native client sends `POST /__orqella_home/manage`
   to the original HTTPS hub with the canonical app Host, current app grant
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
5. All app paths, including `/api` and `/m`, go only to the configured
   upstream. The proxy strips private cookies and identity headers and
   drops upstream Domain cookies. Service workers, cross-site sign-in
   returns and apps requiring shared-domain cookies are unsupported.
   The independent browser signs into the upstream separately.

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
