//go:build linux

package main

import (
	"crypto/ed25519"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"math/big"
	"net"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/pion/turn/v5"
)

// Exercise the real TLS and TURN stack without binding a host port.
type pipeListener struct {
	incoming chan net.Conn
	closed   chan struct{}
	once     sync.Once
}

func (p *pipeListener) Accept() (net.Conn, error) {
	select {
	case c := <-p.incoming:
		return c, nil
	case <-p.closed:
		return nil, net.ErrClosed
	}
}
func (p *pipeListener) Close() error   { p.once.Do(func() { close(p.closed) }); return nil }
func (p *pipeListener) Addr() net.Addr { return testAddr(5349) }
func testAddr(port int) net.Addr       { return &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1), Port: port} }

type wire struct {
	net.Conn
	local, remote net.Addr
}

func (w wire) LocalAddr() net.Addr  { return w.local }
func (w wire) RemoteAddr() net.Addr { return w.remote }

func TestTLSRelayAndLiveRetirement(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "relay")
	must(t, initPair(dir))
	p, err := openPair(dir, false)
	must(t, err)
	pub, key, err := ed25519.GenerateKey(rand.Reader)
	must(t, err)
	cert := &x509.Certificate{SerialNumber: big.NewInt(1), DNSNames: []string{"relay.test"},
		NotBefore: time.Now().Add(-time.Minute), NotAfter: time.Now().Add(time.Hour)}
	der, err := x509.CreateCertificate(rand.Reader, cert, cert, pub, key)
	must(t, err)
	root, err := x509.ParseCertificate(der)
	must(t, err)
	roots := x509.NewCertPool()
	roots.AddCert(root)
	l := &pipeListener{incoming: make(chan net.Conn), closed: make(chan struct{})}
	defer l.Close()
	done := make(chan error, 1)
	go func() {
		err := serveOn(p, l, tls.Certificate{Certificate: [][]byte{der}, PrivateKey: key})
		p.dir.Close()
		done <- err
	}()
	port := 10000
	connect := func() *tls.Conn {
		port++
		a, b := net.Pipe()
		t.Cleanup(func() { a.Close(); b.Close() })
		select {
		case l.incoming <- wire{b, l.Addr(), testAddr(port)}:
		case <-time.After(2 * time.Second):
			t.Fatal("no accept")
		}
		must(t, a.SetDeadline(time.Now().Add(5*time.Second)))
		return tls.Client(wire{a, testAddr(port), l.Addr()}, &tls.Config{
			RootCAs: roots, ServerName: "relay.test", MinVersion: tls.VersionTLS13, CurvePreferences: []tls.CurveID{tls.X25519MLKEM768},
		})
	}
	login := func(user, file string) *turn.Client {
		password, err := os.ReadFile(filepath.Join(dir, file+".password"))
		must(t, err)
		conn := connect()
		must(t, conn.Handshake())
		client, err := turn.NewClient(&turn.ClientConfig{TURNServerAddr: l.Addr().String(), Conn: turn.NewSTUNConn(conn),
			Realm: realm, Username: user, Password: string(password), RTO: 20 * time.Millisecond})
		must(t, err)
		t.Cleanup(client.Close)
		must(t, client.Listen())
		return client
	}
	if _, err := login("hub", "client").Allocate(); err == nil {
		t.Fatal("roles interchangeable")
	}
	client, hub := login("client", "client"), login("hub", "hub")
	c, err := client.Allocate()
	must(t, err)
	h, err := hub.Allocate()
	must(t, err)
	must(t, hub.CreatePermission(c.LocalAddr()))
	must(t, client.CreatePermission(h.LocalAddr()))
	if err := client.CreatePermission(&net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 1234}); err == nil {
		t.Fatal("external permission")
	}
	_, err = c.WriteTo([]byte("message"), h.LocalAddr())
	must(t, err)
	must(t, h.SetReadDeadline(time.Now().Add(time.Second)))
	data := make([]byte, 64)
	n, src, err := h.ReadFrom(data)
	must(t, err)
	if src.String() != c.LocalAddr().String() || string(data[:n]) != "message" {
		t.Fatal("delivery")
	}
	idle := connect()
	must(t, run([]string{"retire", dir}))
	must(t, <-done)
	if err := idle.Handshake(); err == nil {
		t.Fatal("pending handshake survived retirement")
	}
	if _, err := c.WriteTo(data, h.LocalAddr()); err == nil {
		t.Fatal("active allocation survived retirement")
	}
}
