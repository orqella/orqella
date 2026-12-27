# oq-relay: one hub and one client

This optional Linux preview runs on a machine you trust. The machine needs
one reachable TCP port, a DNS name and a matching certificate trusted by
both endpoints. It needs no Freenet installation, Orqella account or access
to the dashboard. Running this service exposes a new network listener.
Use a dedicated unprivileged user and rate-limit incoming connections.
Keep the Orqella daemon on its existing loopback listener.

## Authorize the two roles

Build from the Core checkout with Go 1.27.5:

```sh
bash rendezvous/relay/build /path/to/new-build
cd /path/to/new-build
sha256sum -c SHA256SUMS
./oq-relay init /private/phone
./oq-relay serve /private/phone 192.0.2.10:5349 /private/chain.pem /private/key.pem
```

Replace the example addresses and paths. Bind a concrete local IP. If
necessary forward TCP from the public address. An HTTP reverse proxy will
not work. Use a private, trusted local parent directory. Keep the key file
and relay password files owned by this user with mode 0600. Use a new
directory for each authorization. `init` writes independent 256-bit random
passwords and an expiry 24 hours from initialization. `serve` runs in the
foreground and stops at expiry. Restarting does not extend the authorization.
No daemon, firewall, DNS or system service is configured by the build.

Deliver `hub.password` only to the hub administrator and `client.password`
only to the intended device owner, using secure independent channels. These
are transferable credentials. The operator authorizes the two roles by
distributing them. A password holder can act as that role at the relay.
Both endpoints must still verify and approve the actual Orqella pairing.
Never send a credential in a URL, a QR invitation, an issue or a log.

## Configure both endpoints

Use the same exact URL, for example `turns:relay.example:5349?transport=tcp`.
Use **relay only**. The hub administrator can set the relay on an active
pairing without restarting Core:

```sh
orqella private status
orqella private relay MACHINE_ID REVISION 'turns:relay.example:5349?transport=tcp' /private/hub.password
```

For new enrollments append `--pair-relay 'turns:relay.example:5349?transport=tcp'
--relay-password-file /private/hub.password` to `private approve`,
`private invite` or `private stage-invite`. Check the exact address in
Settings before showing a staged QR. The hub saves the relay setting with
this device. It replaces the hub's usual ICE servers for that pairing.
Other devices keep their own settings. Older Core builds cannot resume this
device until the override is removed with a compatible build.

On Mobile and the standalone browser, supply the URL, username `client`
and contents of `client.password` at login. The credentials must be entered
separately even when scanning a QR. Use clients supporting TLS 1.3 with
X25519MLKEM768. Browser TURN support depends on the browser's native ICE
stack and trust store. On Linux the client can select this relay for one
gateway process, including reconnects:

```sh
orqella private connect PROFILE --pair-relay 'turns:relay.example:5349?transport=tcp' \
  --relay-password-file /private/client.password
```

For [Linux client HTTPS discovery](../../docs/PRIVATE_ROUTES.md#use-https-discovery-on-a-linux-client)
append `--mailbox-origin https://mail.example --mailbox-token-file /private/token`.
Use a separate mailbox bearer. Configure discovery independently on the hub.
Mobile and browser clients can also use restricted HTTPS mailboxes. A relay does not forward
discovery requests. Auto may separately open an independently verified
Tailscale route. Use explicit private access to test this relay.

## Rotation and loss

* For planned rotation initialize a fresh directory, start a separate
  listener and deliver both new credentials. Update the hub with `private
  relay`, then start a new client login. The hub applies changes on the
  next offer. Retire the old relay after verifying the replacement.
* To stop immediately, run `oq-relay retire /private/phone`. It writes a
  permanent marker, waits for exclusive access and leaves the files intact.
  A serving process checks every 250 ms, closes pending and established
  connections and releases its directory lock. Check the process manually
  if the command fails. Never copy, restore or unretire a live directory.
* On device loss, **revoke the device on the hub**. Also retire its relay
  and mailboxes. Stopping a relay does not revoke an independent login.
  An interrupted action may already have taken effect. Check before
  submitting again.
* To explicitly allow the hub's usual networking policy again, use
  `orqella private relay MACHINE_ID REVISION default`. This can allow
  direct candidates and reveal addresses. A failed login, expired password
  or relay shutdown never clears the override.

## Limits

One process serves a single directory. TLS terminates here. TURN uses its
standard long-term password authentication inside TLS. The operator knows
both endpoint addresses, their roles, timing, traffic volume and credentials.
It can interrupt delivery. Orqella separately authenticates the tunnel
end to end. Do not give the operator enrollment keys or dashboard credentials.

The IPv4 destinations `192.0.2.1` and `192.0.2.2` are virtual. There is
no UDP socket, peer dial or TCP allocation. Packets can reach only a live
opposite-role allocation in this process. Both endpoints must use it.
Up to four allocations per role accommodate reconnects; up to 16 accepted
TLS connections share the service. Each allocation queues up to 128 packets
of at most 1,600 bytes. Full queues discard packets. The service closes
stalled handshakes after 10 seconds, idle reads after 90 seconds and blocked
writes after 15 seconds. Traffic has no aggregate bandwidth quota. Use
operator controls for cost and denial-of-service protection.
