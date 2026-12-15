// Package main is a c-archive. It has no executable entry point or control socket.
package main

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"net/netip"
	"net/url"
	"os"
	"slices"
	"strings"
)

// Only these fields cross the ABI. IPC credentials and endpoints are never used.
type startParams struct {
	Driver       string          `json:"driver"`
	NodeName     string          `json:"node_name"`
	StateDir     string          `json:"state_dir"`
	ListenPort   uint16          `json:"listen_port"`
	DriverConfig json.RawMessage `json:"driver_config"`
}

type peerEndpoint struct {
	IP       netip.Addr `json:"underlay_ip"`
	Port     uint16     `json:"port"`
	Hostname string     `json:"hostname"`
	Online   bool       `json:"online"`
	Path     string     `json:"path"`
	RTTMS    *float64   `json:"rtt_ms,omitempty"`
}

type snapshot struct {
	Online         bool           `json:"online"`
	Detail         string         `json:"detail"`
	KeyExpiry      string         `json:"key_expiry,omitempty"`
	Peers          []peerEndpoint `json:"peers,omitempty"`
	addressChanged bool
}

func (s *snapshot) normalize(port uint16) {
	for i := range s.Peers {
		s.Peers[i].Port = port
	}
	slices.SortFunc(s.Peers, func(a, b peerEndpoint) int { return a.IP.Compare(b.IP) })
}

type engine struct {
	packets  []net.PacketConn
	v4, v6   net.PacketConn
	initial  snapshot
	status   func(context.Context) (snapshot, error)
	shutdown func() error
	mock     bool
}

func (e *engine) closePackets() error {
	var err error
	for _, pc := range e.packets {
		if closeErr := pc.Close(); closeErr != nil && !errors.Is(closeErr, net.ErrClosed) {
			err = closeErr
		}
	}
	return err
}

func (s *session) openEngine(ctx context.Context, p startParams) error {
	var cfg map[string]json.RawMessage
	if json.Unmarshal(p.DriverConfig, &cfg) != nil || cfg == nil {
		return errors.New("invalid driver_config")
	}
	if p.Driver != "tailscale" && p.Driver != "netbird" {
		return errors.New("unsupported Go driver")
	}
	// encoding/json matches struct keys case-insensitively. Use an exact key
	// and a literal JSON boolean so a typo can never enable the mock.
	raw, present := cfg["mock_loopback"]
	if present && string(raw) != "true" && string(raw) != "false" {
		return errors.New("mock_loopback must be a boolean")
	}
	if string(raw) == "true" {
		return s.engine.openMock(cfg["mock_bind_addr"])
	}
	if _, present := cfg["mock_bind_addr"]; present {
		return errors.New("mock_bind_addr requires mock_loopback=true")
	}
	if strings.TrimSpace(p.NodeName) == "" || strings.TrimSpace(p.StateDir) == "" {
		return errors.New("node_name and state_dir are required in engine mode")
	}
	if p.Driver == "tailscale" {
		return s.openTailscale(ctx, p)
	}
	return s.openNetbird(ctx, p)
}

func (e *engine) openMock(bind json.RawMessage) error {
	addr := "127.0.0.1:0"
	if bind != nil && (string(bind) == "null" || json.Unmarshal(bind, &addr) != nil) {
		return errors.New("mock_bind_addr must be a string")
	}
	ap, err := netip.ParseAddrPort(addr)
	if err != nil || !ap.Addr().IsLoopback() || ap.Addr().Zone() != "" {
		return errors.New("mock_bind_addr must be a numeric loopback UDP address")
	}
	pc, err := net.ListenUDP("udp", net.UDPAddrFromAddrPort(ap))
	if err != nil {
		return errors.New("could not bind mock underlay UDP socket")
	}
	s := snapshot{Online: true, Detail: "mock_loopback"}
	e.packets = []net.PacketConn{pc}
	e.initial = s
	e.mock = true
	e.status = func(context.Context) (snapshot, error) { return s, nil }
	return nil
}

func validServer(raw string) bool {
	if raw == "" {
		return true
	}
	u, err := url.Parse(raw)
	return err == nil && (u.Scheme == "https" || u.Scheme == "http") && u.Hostname() != "" && u.User == nil
}

func readCredential(value, file, name string) (string, error) {
	if value != "" && file != "" {
		return "", errors.New("specify only one of " + name + " and " + name + "_file")
	}
	if file != "" {
		info, err := os.Stat(file)
		if err != nil || !info.Mode().IsRegular() || info.Size() > 1<<20 {
			return "", errors.New("could not read " + name + "_file")
		}
		contents, err := os.ReadFile(file)
		if err != nil {
			return "", errors.New("could not read " + name + "_file")
		}
		value = string(contents)
	}
	value = strings.TrimSpace(value)
	if file != "" && value == "" {
		return "", errors.New(name + "_file is empty")
	}
	return value, nil
}

func udpAddrPort(addr net.Addr) netip.AddrPort {
	if udp, ok := addr.(*net.UDPAddr); ok && udp != nil {
		ap := udp.AddrPort()
		return netip.AddrPortFrom(ap.Addr().Unmap(), ap.Port())
	}
	if addr != nil {
		ap, _ := netip.ParseAddrPort(addr.String())
		return ap
	}
	return netip.AddrPort{}
}
