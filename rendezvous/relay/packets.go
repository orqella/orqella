// A pair of virtual TURN destinations. Never open UDP sockets or dial peers.
package main

import (
	"errors"
	"net"
	"sync"
	"time"

	"github.com/pion/turn/v5"
)

const realm = "orqella.pair"

var denied = errors.New("relay destination unavailable")

type switchboard struct {
	mu    sync.Mutex
	next  int
	ports map[int]*endpoint
}

type packet struct {
	from *endpoint
	body []byte
}

type endpoint struct {
	board  *switchboard
	addr   net.UDPAddr
	role   string
	in     chan packet
	closed chan struct{}
}

func address(role string) net.IP {
	if role == "client" {
		return net.IPv4(192, 0, 2, 1)
	}
	return net.IPv4(192, 0, 2, 2)
}

func (s *switchboard) Validate() error { return nil }

func (s *switchboard) AllocateListener(turn.AllocateListenerConfig) (net.Listener, net.Addr, error) {
	return nil, nil, denied
}

func (s *switchboard) AllocateConn(turn.AllocateConnConfig) (net.Conn, error) {
	return nil, denied
}

func (s *switchboard) AllocatePacketConn(c turn.AllocateListenerConfig) (net.PacketConn, net.Addr, error) {
	if c.Network != "udp4" || c.RequestedPort != 0 || c.Realm != realm || (c.UserID != "client" && c.UserID != "hub") {
		return nil, nil, denied
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.ports == nil {
		s.ports = make(map[int]*endpoint)
		s.next = 1024
	}
	count := 0
	for _, e := range s.ports {
		if e.role == c.UserID {
			count++
		}
	}
	// Allow reconnects while old allocations wind down. Never reuse a
	// destination in this process, even if the old allocation was closed.
	if count >= 4 || s.next > 65535 {
		return nil, nil, denied
	}
	e := &endpoint{
		board: s, role: c.UserID, addr: net.UDPAddr{IP: address(c.UserID), Port: s.next},
		in: make(chan packet, 128), closed: make(chan struct{}),
	}
	s.ports[s.next] = e
	s.next++
	return e, e.LocalAddr(), nil
}

func (e *endpoint) LocalAddr() net.Addr {
	return &net.UDPAddr{IP: address(e.role), Port: e.addr.Port}
}

func (e *endpoint) WriteTo(b []byte, dst net.Addr) (int, error) {
	a, ok := dst.(*net.UDPAddr)
	if !ok || a == nil || a.Zone != "" || len(b) > 1600 {
		return 0, denied
	}
	s := e.board
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.ports[e.addr.Port] != e {
		return 0, net.ErrClosed
	}
	peer := s.ports[a.Port]
	if peer == nil || peer.role == e.role || !peer.addr.IP.Equal(a.IP) {
		return 0, denied
	}
	// Congestion drops a datagram instead of blocking an allocation.
	select {
	case peer.in <- packet{e, append([]byte(nil), b...)}:
	default:
	}
	return len(b), nil
}

func (e *endpoint) ReadFrom(b []byte) (int, net.Addr, error) {
	for {
		select {
		case <-e.closed:
			return 0, nil, net.ErrClosed
		case p := <-e.in:
			s := e.board
			s.mu.Lock()
			live := s.ports[e.addr.Port] == e && s.ports[p.from.addr.Port] == p.from
			s.mu.Unlock()
			if live {
				return copy(b, p.body), p.from.LocalAddr(), nil
			}
		}
	}
}

func (e *endpoint) Close() error {
	s := e.board
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.ports[e.addr.Port] == e {
		delete(s.ports, e.addr.Port)
		close(e.closed)
	}
	return nil
}

func (*endpoint) SetDeadline(time.Time) error      { return errors.ErrUnsupported }
func (*endpoint) SetReadDeadline(time.Time) error  { return errors.ErrUnsupported }
func (*endpoint) SetWriteDeadline(time.Time) error { return errors.ErrUnsupported }
