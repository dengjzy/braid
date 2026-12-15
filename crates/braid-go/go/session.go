package main

import (
	"context"
	"errors"
	"net"
	"net/netip"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

const (
	startWait  = 25 * time.Second
	statusWait = 3 * time.Second
	writeWait  = 2 * time.Second
	relayFlag  = 0x02
)

var (
	nextID    atomic.Uint64
	sessions  sync.Map // uint64 -> *session. IDs are not pointers and never recycled.
	stateDirs sync.Map // live identity directories stay leased through shutdown
)

type session struct {
	ctx    context.Context
	cancel context.CancelFunc
	// Start and release own the write lock. Readers, writes and status calls
	// may run together. Cancel never takes this lock: ReadFrom may be waiting.
	mu          sync.RWMutex
	engine      *engine
	dir         string
	port        uint16
	interrupted chan error
	relays      atomic.Pointer[map[netip.Addr]bool]
}

func allocate() uint64 {
	id := nextID.Add(1)
	ctx, cancel := context.WithCancel(context.Background())
	sessions.Store(id, &session{ctx: ctx, cancel: cancel})
	return id
}

func lookup(id uint64) *session {
	v, _ := sessions.Load(id)
	s, _ := v.(*session)
	return s
}

func (s *session) claim(dir string) error {
	path, err := filepath.Abs(dir)
	if err != nil {
		return errors.New("invalid state_dir")
	}
	if err := os.MkdirAll(path, 0700); err != nil {
		return errors.New("could not create channel state directory")
	}
	path, err = filepath.EvalSymlinks(path)
	if err != nil {
		return errors.New("invalid channel state directory")
	}
	if runtime.GOOS == "windows" {
		path = strings.ToLower(path)
	}
	if _, used := stateDirs.LoadOrStore(path, struct{}{}); used {
		return errors.New("channel state_dir is already in use or shutdown was not confirmed")
	}
	s.dir = path
	return nil
}

func (s *session) start(p startParams) (netip.AddrPort, int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.ctx.Err() != nil || s.engine != nil {
		return netip.AddrPort{}, 0, errors.New("invalid channel state")
	}
	ctx, cancel := context.WithTimeout(s.ctx, startWait)
	defer cancel()
	// Register ownership before any SDK side effects. Even an error or panic
	// halfway through startup uses the normal release path and directory lease.
	e := &engine{}
	s.engine = e
	defer s.interruptOnCancel(e)
	if err := s.openEngine(ctx, p); err != nil {
		return netip.AddrPort{}, 0, err
	}
	if len(e.packets) == 0 || e.initial.addressChanged {
		return netip.AddrPort{}, 0, errors.New("engine did not provide a stable UDP address")
	}
	if ctx.Err() != nil {
		return netip.AddrPort{}, 0, errors.New("channel startup cancelled or timed out")
	}
	addr := udpAddrPort(e.packets[0].LocalAddr())
	if !addr.IsValid() || addr.Port() == 0 {
		return netip.AddrPort{}, 0, errors.New("engine did not provide a UDP address")
	}
	// Cache the family selection instead of consulting the SDK per write.
	for _, pc := range e.packets {
		local := udpAddrPort(pc.LocalAddr())
		if !local.IsValid() || local.Port() != addr.Port() || local.Addr().IsUnspecified() {
			return netip.AddrPort{}, 0, errors.New("inconsistent engine listener addresses")
		}
		if local.Addr().Is4() {
			e.v4 = pc
		} else {
			e.v6 = pc
		}
	}
	s.port = addr.Port()
	s.update(&e.initial)
	e.initial = snapshot{}
	return addr, len(e.packets), nil
}

func (s *session) interruptOnCancel(e *engine) {
	s.interrupted = make(chan error, 1)
	// Closing PacketConns interrupts blocked ReadFrom and WriteTo on *this*
	// instance. SDK shutdown runs after the last caller leaves the read lock.
	context.AfterFunc(s.ctx, func() {
		var err error
		defer func() {
			if recover() != nil {
				err = errors.New("socket close failed")
			}
			s.interrupted <- err
		}()
		err = e.closePackets()
	})
}

func release(id uint64) error {
	v, ok := sessions.LoadAndDelete(id)
	if !ok {
		return nil
	}
	s := v.(*session)
	s.cancel()
	s.mu.Lock()
	defer s.mu.Unlock()
	var err error
	if e := s.engine; e != nil {
		err = <-s.interrupted
		if e.shutdown != nil {
			err = errors.Join(err, e.shutdown())
		}
		s.engine = nil
	}
	if err == nil && s.dir != "" {
		stateDirs.Delete(s.dir)
	}
	return err
}

// Peer paths are a hint from the most recent real snapshot, never a change to
// the UDP wire format.
func (s *session) update(st *snapshot) {
	st.normalize(s.port)
	relays := make(map[netip.Addr]bool)
	if st.Online {
		for _, peer := range st.Peers {
			if peer.Online && peer.Path == "relay" {
				relays[peer.IP] = true
			}
		}
	}
	s.relays.Store(&relays)
}

func (s *session) query() (snapshot, error) {
	ctx, cancel := context.WithTimeout(s.ctx, statusWait)
	defer cancel()
	st, err := s.engine.status(ctx)
	if err != nil || ctx.Err() != nil {
		st = snapshot{Detail: "engine status unavailable"}
		s.update(&st)
		return st, errors.New(st.Detail)
	}
	s.update(&st)
	if st.addressChanged {
		// The bound listeners can no longer carry traffic. End this instance
		// so the channel manager can bind the newly assigned overlay address.
		s.cancel()
	}
	return st, nil
}

func (s *session) socket(ip netip.Addr) net.PacketConn {
	if ip.Is4() {
		return s.engine.v4
	}
	return s.engine.v6
}
