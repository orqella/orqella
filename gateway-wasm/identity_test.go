package main

import (
	"net/netip"
	"testing"

	"tailscale.com/tailcfg"
)

func TestSavedPeerIdentity(t *testing.T) {
	node := func(name, id string, authorized bool, address string) tailcfg.NodeView {
		return (&tailcfg.Node{
			Name: name, StableID: tailcfg.StableNodeID(id), MachineAuthorized: authorized,
			Addresses: []netip.Prefix{netip.MustParsePrefix(address)},
		}).View()
	}
	original := node("studio.example.ts.net.", "n-studio", true, "100.64.0.2/32")
	if !approvedPeer([]tailcfg.NodeView{original}, "STUDIO.example.ts.net", "n-studio").Valid() {
		t.Fatal("the same authorized identity should resolve")
	}
	for name, peers := range map[string][]tailcfg.NodeView{
		"missing":         nil,
		"replacement":     {node("studio.example.ts.net.", "n-other", true, "100.64.0.2/32")},
		"unauthorized":    {node("studio.example.ts.net.", "n-studio", false, "100.64.0.2/32")},
		"ambiguous":       {original, node("studio.example.ts.net.", "n-other", true, "100.64.0.3/32")},
		"absent identity": {node("studio.example.ts.net.", "", true, "100.64.0.2/32")},
	} {
		t.Run(name, func(t *testing.T) {
			if approvedPeer(peers, "studio.example.ts.net", "n-studio").Valid() {
				t.Fatal("an unresolved saved identity must pause")
			}
		})
	}
	for _, host := range []string{"studio", "100.64.0.2", "studio.example.ts.net:9443", "https://studio.example.ts.net", ""} {
		if approvedPeer([]tailcfg.NodeView{original}, host, "").Valid() {
			t.Fatalf("not an exact DNS name: %q", host)
		}
	}
	if !peerHasAddress(original, netip.MustParseAddr("100.64.0.2")) ||
		peerHasAddress(original, netip.MustParseAddr("100.64.0.3")) ||
		peerHasAddress(node("studio.example.ts.net.", "n-studio", true, "100.64.0.0/24"), netip.MustParseAddr("100.64.0.0")) {
		t.Fatal("only the node's exact address may be dialed")
	}
}
