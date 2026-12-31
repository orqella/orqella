package main

import (
	"context"
	"crypto/tls"
	"fmt"
	"net"
	"strings"
	"syscall/js"
	"time"

	"tailscale.com/ipn"
	"tailscale.com/net/bakedroots"
	"tailscale.com/tailcfg"
)

func (i *jsIPN) currentPeer(host, expected string) tailcfg.NodeView {
	if i.lb.State() != ipn.Running {
		return tailcfg.NodeView{}
	}
	nm := i.lb.NetMapWithPeers()
	if nm == nil || (nm.TKAEnabled && nm.SelfNode.KeySignature().Len() == 0) {
		return tailcfg.NodeView{}
	}
	return approvedPeer(nm.Peers, host, expected)
}

func (i *jsIPN) peerIdentity(host string) any {
	peer := i.currentPeer(host, "")
	if !peer.Valid() {
		return nil
	}
	return map[string]any{
		"node": string(peer.StableID()),
		"name": strings.TrimSuffix(peer.Name(), "."),
	}
}

func (i *jsIPN) dialTLSPinned(host, port, expected string, callbacks js.Value) js.Value {
	return makePromise(func() (any, error) {
		if expected == "" {
			return nil, fmt.Errorf("saved peer identity is required")
		}
		peer := i.currentPeer(host, expected)
		if !peer.Valid() {
			return nil, fmt.Errorf("saved peer identity is unavailable")
		}
		address := peer.Addresses().At(0).Addr()
		if !peerHasAddress(peer, address) {
			return nil, fmt.Errorf("saved peer has no exact address")
		}
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		// Dial the verified node's address, not a second DNS resolution that
		// might now select another node. TLS still checks the reviewed hostname.
		raw, err := i.dialer.UserDial(ctx, "tcp", net.JoinHostPort(address.String(), port))
		if err != nil {
			return nil, err
		}
		tlsConn := tls.Client(raw, &tls.Config{
			ServerName:       strings.TrimSuffix(host, "."),
			RootCAs:          bakedroots.Get(),
			MinVersion:       tls.VersionTLS13,
			CurvePreferences: []tls.CurveID{tls.X25519MLKEM768},
		})
		if err := tlsConn.HandshakeContext(ctx); err != nil {
			_ = raw.Close()
			return nil, err
		}
		if !peerHasAddress(i.currentPeer(host, expected), address) {
			_ = tlsConn.Close()
			return nil, fmt.Errorf("saved peer identity changed")
		}
		return newJSDialSession(tlsConn, callbacks), nil
	})
}
