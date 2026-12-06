# 7. Tailnet-wide fleet discovery

## Context

Machine-to-machine access started as explicit pairwise pairing. That works for
two machines, but it makes a tailnet of three or more machines a mesh of
one-time codes and per-pair tokens. The tailnet already has an authorization
model: Tailscale ACLs decide which devices can reach a Serve endpoint.

## Decision

When `[tailnet] fleet = true` (the default while Direct is on), each Orqella
hub probes online tailnet peers on its Serve port and lists the hubs that
answer `/api/v1/peer/info`. No Orqella pairing is required for these machines.

Fleet peer API requests are authorized by Tailscale identity rather than an
Orqella token:

1. The request must arrive on this hub's Serve host.
2. The daemon uses the last `X-Forwarded-For` entry.
3. `tailscale whois` must resolve that address to an authorized node.
4. For user-owned nodes the Serve login must match; tagged nodes are allowed
   without a login.

Pairing remains available for routes that do not use Tailscale, such as a
direct LAN URL. Existing pair tokens keep working.

## Consequences

- Tailscale ACLs are the fleet authorization boundary. A tailnet node allowed
  to reach the Serve port can use the full fleet peer API, so shared tailnets
  should scope port 9443 with tags or user rules.
- `[tailnet] browser_control` and `browser_users` still gate privileged browser
  sessions; they do not gate fleet machine access.
- Fleet discovery uses the hub's configured Serve port (default 9443). A hub
  with a custom port is not discovered automatically and can still be paired.
- The fleet cache is runtime state, not config. Restarting a daemon
  rediscovers online machines.
- A same-user process that can reach loopback can forge Serve headers. That is
  the existing local trust boundary; fleet auth raises the bar for network
  peers, not for local code.
