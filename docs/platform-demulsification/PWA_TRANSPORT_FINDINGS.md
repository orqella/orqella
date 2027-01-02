# Browser-owned PWA transport — decision checkpoint

30 December 2026. This is source and disposable-browser evidence, **not**
physical-phone acceptance or a change to D004's release promise.

## What exists

The website's `connect/gateway-controller.js` already owns a browser WASM
transport. The public gateway deliberately keeps its node state in memory
(`tailnetNode.state`, `stateStorage` at lines 521–534) and removes older
session-storage credentials at startup (lines 23–31).

This is an intentional boundary: public module and forwarded-app documents
share its origin. See Core [SECURITY.md](../SECURITY.md), “The static public
gateway is the exception.” Durable device credentials must not simply be added
to that shared origin's localStorage or IndexedDB.

The root worker's `parkedNodes` map bridges short document transitions for up
to 120 seconds. It is not a durable store. The existing test
`tests/connect-login.test.mjs` passed in Chromium against the real controller
and worker with a deterministic substitute for WASM login: reload, Back and
short returns preserve the temporary node; a separate tab gets another node;
expired return state or explicit logout requires sign-in. No real tailnet
login or external service configuration was changed.

Mobile's `tsnetbridge` runs inside the native app process. Its loopback listener
and embedded node are not an independent cold-start route for a browser after
that process ends. Existing system-route work is separate: Mobile's earlier
`DUAL-ROUTE-INVESTIGATION.md` records Android reachability with Mobile stopped,
but explicitly does **not** establish installed-icon or iPhone acceptance.

## Consequence for D004

Independent foreground controller ownership can remove the dependency on
Home's document. It does not by itself provide a remembered browser network
identity after full browser/process loss. Durable app approval also cannot
bring an unavailable network route back.

The full remembered, browser-owned mode therefore needs an additional trusted
connection boundary, with durable device state outside app/module origins.
The intended path is a dedicated connection origin and isolated work origins,
explicit “remember this browser” enrollment, revocation/forget controls and a
storage-preserving migration plan. Exact origin layout and credentials belong
to the implementation review; no new cryptographic scheme is proposed.

This adds a hosted-origin/deployment and persistent-device-login commitment.
It should not be silently folded into a longer-lived app grant.

## Owner choice — D006

The owner chose **option 1**, full browser independence, on 30 December 2026.
The options below preserve the decision context.

1. **Keep full browser-owned independence in this milestone** and authorize
   the dedicated trusted connection-origin/persistent-device work. This best
   matches the desired no-system-VPN experience, with additional implementation,
   deployment and Android/iPhone acceptance scope.
2. **Defer that mode explicitly for this milestone.** Continue native direct
   destinations and independently renewable PWAs on an already reachable
   system route. Embedded-bridge-only icons retain a stated Mobile dependency.

The additional trusted-origin and remembered-device scope is approved.
Native connection ownership, durable scoped renewal and first-party recovery
still have independent implementation work.
Neither option waives physical-device acceptance.
