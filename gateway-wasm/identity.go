package main

import (
	"net/netip"
	"strings"

	"tailscale.com/tailcfg"
)

// Only a unique, authorized node's own address may satisfy a saved identity.
// A subnet route, display name or matching DNS name alone is not that identity.
func approvedPeer(peers []tailcfg.NodeView, host, expected string) tailcfg.NodeView {
	host = strings.TrimSuffix(strings.ToLower(host), ".")
	if host == "" || !strings.Contains(host, ".") || strings.ContainsAny(host, " /\\:@?#\t\r\n") {
		return tailcfg.NodeView{}
	}
	if _, err := netip.ParseAddr(host); err == nil {
		return tailcfg.NodeView{}
	}
	var found tailcfg.NodeView
	for _, peer := range peers {
		if !peer.Valid() || !strings.EqualFold(strings.TrimSuffix(peer.Name(), "."), host) {
			continue
		}
		// Duplicate names are ambiguous even if one has the expected ID.
		if found.Valid() {
			return tailcfg.NodeView{}
		}
		found = peer
	}
	if !found.Valid() || !found.MachineAuthorized() || found.StableID() == "" || found.Addresses().Len() == 0 {
		return tailcfg.NodeView{}
	}
	if expected != "" && string(found.StableID()) != expected {
		return tailcfg.NodeView{}
	}
	return found
}

func peerHasAddress(peer tailcfg.NodeView, address netip.Addr) bool {
	if !peer.Valid() {
		return false
	}
	for _, prefix := range peer.Addresses().All() {
		if prefix.Addr() == address && prefix.IsSingleIP() {
			return true
		}
	}
	return false
}
