//go:build linux

// oq-relay is an optional single-pair TURN service, separate from the daemon.
package main

import (
	"bytes"
	"crypto/rand"
	"crypto/tls"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"sync"
	"syscall"
	"time"

	"github.com/pion/logging"
	"github.com/pion/turn/v5"
)

const (
	usage    = "usage: oq-relay init DIRECTORY | serve DIRECTORY IP:PORT CERT_PEM KEY_PEM | retire DIRECTORY"
	lifetime = 24 * time.Hour
)

var invalid = errors.New("check the private relay directory, credentials, expiry and retirement marker")

func writeNew(path string, data []byte) error {
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0600)
	if err != nil {
		return err
	}
	defer f.Close()
	if _, err := f.Write(data); err != nil {
		return err
	}
	return f.Sync()
}

func initPair(path string) error {
	if err := os.Mkdir(path, 0700); err != nil {
		return err
	}
	for _, role := range []string{"hub", "client"} {
		var secret [32]byte
		if _, err := rand.Read(secret[:]); err != nil {
			return err
		}
		if err := writeNew(filepath.Join(path, role+".password"), []byte(hex.EncodeToString(secret[:]))); err != nil {
			return err
		}
	}
	if err := writeNew(filepath.Join(path, "oq-relay.expires"), []byte(strconv.FormatInt(time.Now().Add(lifetime).Unix(), 10))); err != nil {
		return err
	}
	for _, p := range []string{path, filepath.Dir(path)} {
		dir, err := os.Open(p)
		if err != nil {
			return err
		}
		err = dir.Sync()
		dir.Close()
		if err != nil {
			return err
		}
	}
	return nil
}

func private(info os.FileInfo, dir bool) bool {
	return info != nil && info.Mode().Perm()&0077 == 0 && info.IsDir() == dir &&
		(dir || info.Mode().IsRegular()) && info.Sys().(*syscall.Stat_t).Uid == uint32(os.Geteuid())
}

func protected(path string, limit int64) ([]byte, error) {
	f, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, invalid
	}
	defer f.Close()
	info, err := f.Stat()
	if err != nil || !private(info, false) || info.Size() > limit {
		return nil, invalid
	}
	data, err := io.ReadAll(io.LimitReader(f, limit+1))
	if err != nil || int64(len(data)) != info.Size() {
		return nil, invalid
	}
	return data, nil
}

type pair struct {
	dir     *os.File
	path    string
	expires time.Time
	keys    map[string][]byte
}

func (p *pair) current() bool {
	info, err := os.Lstat(p.path)
	original, statErr := p.dir.Stat()
	_, marker := os.Lstat(filepath.Join(p.path, "retired"))
	return err == nil && statErr == nil && private(info, true) && os.SameFile(info, original) &&
		errors.Is(marker, os.ErrNotExist) && time.Now().Before(p.expires)
}

func openPair(path string, retire bool) (*pair, error) {
	dir, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_DIRECTORY, 0)
	if err != nil {
		return nil, invalid
	}
	ok := false
	defer func() {
		if !ok {
			dir.Close()
		}
	}()
	info, err := dir.Stat()
	if err != nil || !private(info, true) {
		return nil, invalid
	}
	exp, err := protected(filepath.Join(path, "oq-relay.expires"), 16)
	if err != nil {
		return nil, err
	}
	ts, err := strconv.ParseInt(string(exp), 10, 64)
	if err != nil || ts <= 0 {
		return nil, invalid
	}
	p := &pair{dir: dir, path: path, expires: time.Unix(ts, 0), keys: make(map[string][]byte)}
	if retire {
		err := writeNew(filepath.Join(path, "retired"), nil)
		if err != nil && !errors.Is(err, os.ErrExist) {
			return nil, err
		}
		if err := dir.Sync(); err != nil {
			return nil, err
		}
	}
	deadline := time.Now().Add(3 * time.Second)
	for {
		err = syscall.Flock(int(dir.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
		if err == nil {
			break
		}
		if !retire || !errors.Is(err, syscall.EWOULDBLOCK) || time.Now().After(deadline) {
			return nil, errors.New("relay directory busy or locking unavailable; check running service")
		}
		time.Sleep(50 * time.Millisecond)
	}
	if !retire {
		if !p.current() || time.Until(p.expires) > lifetime {
			return nil, invalid
		}
		var prev []byte
		for _, role := range []string{"client", "hub"} {
			password, err := protected(filepath.Join(path, role+".password"), 64)
			if err != nil || len(password) != 64 || bytes.Equal(prev, password) {
				return nil, invalid
			}
			if _, err := hex.DecodeString(string(password)); err != nil {
				return nil, invalid
			}
			p.keys[role] = turn.GenerateAuthKey(role, realm, string(password))
			prev = password
		}
	}
	ok = true
	return p, nil
}

// Limit active TLS connections and keep the underlying sockets available
// for immediate shutdown, including during handshakes and blocked writes.
type listener struct {
	net.Listener
	config  *tls.Config
	mu      sync.Mutex
	closed  bool
	active  map[*session]bool
	stopped chan struct{}
}

type session struct {
	*tls.Conn
	raw   net.Conn
	owner *listener
	once  sync.Once
}

func (s *session) Close() error {
	s.once.Do(func() {
		s.raw.Close()
		s.owner.mu.Lock()
		delete(s.owner.active, s)
		s.owner.mu.Unlock()
	})
	return nil
}

func (s *session) Read(buf []byte) (int, error) {
	// Bound the entire handshake, including any blocked server writes.
	if !s.ConnectionState().HandshakeComplete {
		if err := s.raw.SetDeadline(time.Now().Add(10 * time.Second)); err != nil {
			return 0, err
		}
		if err := s.Handshake(); err != nil {
			return 0, err
		}
		if err := s.raw.SetDeadline(time.Time{}); err != nil {
			return 0, err
		}
	}
	if err := s.raw.SetReadDeadline(time.Now().Add(90 * time.Second)); err != nil {
		return 0, err
	}
	return s.Conn.Read(buf)
}

func (s *session) Write(buf []byte) (int, error) {
	if err := s.raw.SetWriteDeadline(time.Now().Add(15 * time.Second)); err != nil {
		return 0, err
	}
	return s.Conn.Write(buf)
}

func (l *listener) Accept() (net.Conn, error) {
	for {
		raw, err := l.Listener.Accept()
		if err != nil {
			l.Close()
			return nil, err
		}
		l.mu.Lock()
		if l.closed || len(l.active) >= 16 {
			l.mu.Unlock()
			raw.Close()
			continue
		}
		s := &session{Conn: tls.Server(raw, l.config), raw: raw, owner: l}
		l.active[s] = true
		l.mu.Unlock()
		return s, nil
	}
}

func (l *listener) Close() error {
	l.mu.Lock()
	if l.closed {
		l.mu.Unlock()
		<-l.stopped
		return nil
	}
	l.closed = true
	defer close(l.stopped)
	var sessions []*session
	for s := range l.active {
		sessions = append(sessions, s)
	}
	l.mu.Unlock()
	err := l.Listener.Close()
	for _, s := range sessions {
		s.Close()
	}
	return err
}

func serve(p *pair, bind, cert, key string) error {
	host, port, err := net.SplitHostPort(bind)
	ip := net.ParseIP(host)
	n, parseErr := strconv.ParseUint(port, 10, 16)
	if err != nil || parseErr != nil || n == 0 || ip == nil || ip.IsUnspecified() || ip.IsMulticast() {
		return errors.New("specify a concrete local IP and nonzero TCP port")
	}
	pem, err := protected(key, 65536)
	if err != nil {
		return errors.New("provide a private TLS key file owned by this user")
	}
	chain, err := os.ReadFile(cert)
	if err != nil {
		return err
	}
	certificate, err := tls.X509KeyPair(chain, pem)
	if err != nil {
		return errors.New("check TLS certificate and key")
	}
	raw, err := net.Listen("tcp", bind)
	if err != nil {
		return err
	}
	return serveOn(p, raw, certificate)
}

func serveOn(p *pair, raw net.Listener, certificate tls.Certificate) error {
	l := &listener{Listener: raw, active: make(map[*session]bool), stopped: make(chan struct{}),
		config: &tls.Config{MinVersion: tls.VersionTLS13, CurvePreferences: []tls.CurveID{tls.X25519MLKEM768},
			Certificates: []tls.Certificate{certificate}, SessionTicketsDisabled: true}}
	defer l.Close()
	if !p.current() {
		return invalid
	}
	server, err := turn.NewServer(turn.ServerConfig{
		Realm: realm, StrictAddressFamily: true,
		LoggerFactory: &logging.DefaultLoggerFactory{Writer: io.Discard},
		AuthHandler: func(a *turn.RequestAttributes) (string, []byte, bool) {
			k, ok := p.keys[a.Username]
			return a.Username, k, ok && a.Realm == realm && time.Now().Before(p.expires)
		},
		ListenerConfigs: []turn.ListenerConfig{{
			Listener: l, RelayAddressGenerator: &switchboard{},
			PermissionHandler: func(_ net.Addr, peer net.IP) bool {
				return peer.Equal(address("client")) || peer.Equal(address("hub"))
			},
		}},
	})
	if err != nil {
		return err
	}
	defer server.Close()
	fmt.Println("Pair relay listening until", p.expires.UTC().Format(time.RFC3339))
	timer := time.NewTicker(250 * time.Millisecond)
	defer timer.Stop()
	maximum := time.NewTimer(time.Until(p.expires))
	defer maximum.Stop()
	for {
		select {
		case <-l.stopped:
			return errors.New("relay listener stopped")
		case <-maximum.C:
			return nil
		case <-timer.C:
			if !p.current() {
				return nil
			}
		}
	}
}

func run(args []string) error {
	if len(args) == 2 && args[0] == "init" {
		if err := initPair(args[1]); err != nil {
			return err
		}
		fmt.Println("Created separate client.password and hub.password for 24 hours. Transfer each privately.")
		return nil
	}
	if (len(args) == 2 && args[0] == "retire") || (len(args) == 5 && args[0] == "serve") {
		p, err := openPair(args[1], args[0] == "retire")
		if err != nil {
			return err
		}
		defer p.dir.Close()
		if args[0] == "retire" {
			fmt.Println("Relay retired. Revoke dashboard access on the hub separately.")
			return nil
		}
		return serve(p, args[2], args[3], args[4])
	}
	return errors.New(usage)
}

func main() {
	if err := run(os.Args[1:]); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
