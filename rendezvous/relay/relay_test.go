//go:build linux

package main

import (
	"bytes"
	"errors"
	"net"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/pion/turn/v5"
)

func must(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}

func allocate(t *testing.T, board *switchboard, role string) net.PacketConn {
	t.Helper()
	conn, addr, err := board.AllocatePacketConn(turn.AllocateListenerConfig{Network: "udp4", Realm: realm, UserID: role})
	must(t, err)
	if addr.String() != conn.LocalAddr().String() {
		t.Fatal("allocation mismatch")
	}
	t.Cleanup(func() { conn.Close() })
	return conn
}

func TestOnlyOppositeLiveAllocations(t *testing.T) {
	s := new(switchboard)
	c, h, other := allocate(t, s, "client"), allocate(t, s, "hub"), allocate(t, s, "client")
	dst := h.LocalAddr().(*net.UDPAddr)
	for _, addr := range []net.Addr{nil, c.LocalAddr(), other.LocalAddr(), &net.TCPAddr{IP: dst.IP, Port: dst.Port},
		&net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: dst.Port}, &net.UDPAddr{IP: dst.IP, Port: 443}} {
		if _, err := c.WriteTo([]byte("test"), addr); !errors.Is(err, denied) {
			t.Fatal("unexpected destination", addr)
		}
	}
	if _, err := c.WriteTo(make([]byte, 1601), dst); err == nil {
		t.Fatal("oversize")
	}
	msg := []byte("hello")
	_, err := other.WriteTo([]byte("stale"), dst)
	must(t, err)
	must(t, other.Close())
	_, err = c.WriteTo(msg, dst)
	must(t, err)
	msg[0] = 'x'
	n, src, err := h.ReadFrom(msg)
	must(t, err)
	if string(msg[:n]) != "hello" || src.String() != c.LocalAddr().String() {
		t.Fatal("incorrect packet")
	}
	for range 300 {
		_, err = h.WriteTo(msg, src)
		must(t, err)
	}
	if len(c.(*endpoint).in) != 128 {
		t.Fatal("queue limit")
	}
	must(t, h.Close())
	if _, err := c.WriteTo(msg, dst); err == nil {
		t.Fatal("stale destination")
	}
	must(t, c.Close())
	if _, _, err := c.ReadFrom(msg); !errors.Is(err, net.ErrClosed) {
		t.Fatal(err)
	}
}

func TestAllocationLimits(t *testing.T) {
	s := new(switchboard)
	for _, c := range []turn.AllocateListenerConfig{
		{Network: "udp4", Realm: realm, UserID: "unknown"},
		{Network: "udp4", Realm: "other", UserID: "hub"},
		{Network: "udp6", Realm: realm, UserID: "hub"},
		{Network: "udp4", Realm: realm, UserID: "hub", RequestedPort: 5000},
	} {
		if _, _, err := s.AllocatePacketConn(c); err == nil {
			t.Fatal("invalid allocation")
		}
	}
	if _, _, err := s.AllocateListener(turn.AllocateListenerConfig{}); err == nil {
		t.Fatal("listener")
	}
	if _, err := s.AllocateConn(turn.AllocateConnConfig{}); err == nil {
		t.Fatal("dial")
	}
	for range 4 {
		allocate(t, s, "client")
	}
	if _, _, err := s.AllocatePacketConn(turn.AllocateListenerConfig{Network: "udp4", Realm: realm, UserID: "client"}); err == nil {
		t.Fatal("quota")
	}
	h := allocate(t, s, "hub")
	done := make(chan error, 1)
	go func() { _, _, err := h.ReadFrom(nil); done <- err }()
	must(t, h.Close())
	select {
	case err := <-done:
		if !errors.Is(err, net.ErrClosed) {
			t.Fatal(err)
		}
	case <-time.After(time.Second):
		t.Fatal("blocked on close")
	}
}

func TestPairLease(t *testing.T) {
	path := filepath.Join(t.TempDir(), "pair")
	must(t, initPair(path))
	if initPair(path) == nil {
		t.Fatal("reinitialized")
	}
	p, err := openPair(path, false)
	must(t, err)
	defer p.dir.Close()
	if !p.current() || len(p.keys) != 2 || bytes.Equal(p.keys["hub"], p.keys["client"]) {
		t.Fatal("invalid roles")
	}
	if _, err := openPair(path, false); err == nil {
		t.Fatal("shared lease")
	}
	done := make(chan error, 1)
	go func() { done <- run([]string{"retire", path}) }()
	deadline := time.Now().Add(time.Second)
	for p.current() && time.Now().Before(deadline) {
		time.Sleep(time.Millisecond)
	}
	if p.current() {
		t.Fatal("still active")
	}
	select {
	case <-done:
		t.Fatal("did not wait for service shutdown")
	default:
	}
	must(t, p.dir.Close())
	must(t, <-done)
	must(t, run([]string{"retire", path}))
	if _, err := openPair(path, false); err == nil {
		t.Fatal("reused retired relay")
	}
}

func TestPrivateFiles(t *testing.T) {
	for _, kind := range []string{"permissions", "symlink", "short", "equal", "expired", "public-dir", "replaced"} {
		t.Run(kind, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "pair")
			must(t, initPair(path))
			file := filepath.Join(path, "client.password")
			switch kind {
			case "permissions":
				must(t, os.Chmod(file, 0644))
			case "symlink":
				must(t, os.Rename(file, file+".orig"))
				must(t, os.Symlink(file+".orig", file))
			case "short":
				must(t, os.Truncate(file, 32))
			case "equal":
				b, err := os.ReadFile(filepath.Join(path, "hub.password"))
				must(t, err)
				must(t, os.WriteFile(file, b, 0600))
			case "expired":
				must(t, os.WriteFile(filepath.Join(path, "oq-relay.expires"), []byte("1"), 0600))
			case "public-dir":
				must(t, os.Chmod(path, 0755))
			case "replaced":
				p, err := openPair(path, false)
				must(t, err)
				defer p.dir.Close()
				must(t, os.Rename(path, path+".old"))
				must(t, initPair(path))
				if p.current() {
					t.Fatal("replaced directory")
				}
				return
			}
			if _, err := openPair(path, false); err == nil {
				t.Fatal("unsafe pair")
			}
		})
	}
}
