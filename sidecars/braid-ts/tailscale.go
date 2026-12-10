package main

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"net/netip"
	"os"
	"slices"
	"time"

	"tailscale.com/client/local"
	"tailscale.com/ipn"
	"tailscale.com/ipn/ipnstate"
	"tailscale.com/tsnet"
)

const (
	driver       = "tailscale"
	engineModule = "tailscale.com"
)

type tailscaleConfig struct {
	AuthKey     string `json:"auth_key"`
	AuthKeyFile string `json:"auth_key_file"`
	ControlURL  string `json:"control_url"`
	Ephemeral   bool   `json:"ephemeral"`
}

func openRealEngine(ctx context.Context, p startParams) (*engine, error) {
	var cfg tailscaleConfig
	if err := json.Unmarshal(p.DriverConfig, &cfg); err != nil {
		return nil, errors.New("invalid Tailscale configuration")
	}
	key, err := readCredential(cfg.AuthKey, cfg.AuthKeyFile, "auth_key")
	if err != nil {
		return nil, err
	}
	if err := os.MkdirAll(p.StateDir, 0700); err != nil {
		return nil, errors.New("could not create Tailscale state directory")
	}
	// tsnet normally falls back to these environment variables. Only use
	// credentials and control URL supplied by core (or an existing identity).
	for _, name := range []string{"TS_AUTHKEY", "TS_AUTH_KEY", "TS_CLIENT_SECRET", "TS_CLIENT_ID", "TS_ID_TOKEN", "TS_AUDIENCE", "TS_CONTROL_URL"} {
		if err := os.Unsetenv(name); err != nil {
			return nil, errors.New("could not clear inherited Tailscale configuration")
		}
	}
	srv := &tsnet.Server{
		Hostname: p.NodeName, Dir: p.StateDir, AuthKey: key, ControlURL: cfg.ControlURL, Ephemeral: cfg.Ephemeral,
		// Do not put upstream URLs, prompts or raw upstream errors on the wire.
		UserLogf: func(string, ...any) {},
	}
	e := &engine{shutdown: func() { _ = srv.Close() }}
	ok := false
	defer func() {
		if !ok {
			e.close()
		}
	}()
	st, err := srv.Up(ctx)
	if err != nil {
		if ctx.Err() != nil {
			return nil, errors.New("Tailscale startup timed out waiting for the tailnet")
		}
		return nil, errors.New("Tailscale startup failed; check auth, control URL and state directory")
	}
	lc, err := srv.LocalClient()
	if err != nil {
		return nil, errors.New("could not open Tailscale local status client")
	}
	port := p.ListenPort
	ip4, ip6 := srv.TailscaleIPs()
	// tsnet.ListenPacket requires a concrete IP in this pin. Bind each
	// assigned family to the same port, with IPv4 preferred for start/status.
	for _, ip := range []netip.Addr{ip4, ip6} {
		if !ip.IsValid() {
			continue
		}
		pc, err := srv.ListenPacket("udp", netip.AddrPortFrom(ip, port).String())
		if err != nil {
			return nil, errors.New("could not bind Tailscale overlay UDP socket")
		}
		e.packets = append(e.packets, pc)
		port = udpAddrPort(pc.LocalAddr()).Port()
	}
	if len(e.packets) == 0 {
		return nil, errors.New("Tailscale did not assign an overlay IP")
	}
	e.initial = tailscaleSnapshot(st, e.packets)
	e.status = func(ctx context.Context) (snapshot, error) { return tailscaleStatus(ctx, lc, e.packets) }
	ok = true
	return e, nil
}

func tailscaleStatus(ctx context.Context, lc *local.Client, packets []net.PacketConn) (snapshot, error) {
	st, err := lc.Status(ctx)
	if err != nil {
		return snapshot{}, err
	}
	return tailscaleSnapshot(st, packets), nil
}

func tailscaleSnapshot(st *ipnstate.Status, packets []net.PacketConn) snapshot {
	s := snapshot{online: st.BackendState == ipn.Running.String(), detail: st.BackendState}
	if st.Self != nil && !st.Self.KeyExpiry.IsZero() {
		s.keyExpiry = st.Self.KeyExpiry.UTC().Format(time.RFC3339)
	}
	if s.online {
		for _, pc := range packets {
			ip := udpAddrPort(pc.LocalAddr()).Addr()
			if !slices.Contains(st.TailscaleIPs, ip) {
				s.online, s.detail = false, "Tailscale overlay address changed; restart sidecar"
				break
			}
		}
	}
	for _, peer := range st.Peer {
		if peer == nil {
			continue
		}
		for _, ip := range peer.TailscaleIPs {
			if ip.IsValid() {
				s.peers = append(s.peers, peerEndpoint{IP: ip, Hostname: peer.HostName, Online: peer.Online && !peer.Expired, Path: tailscalePath(peer)})
			}
		}
	}
	return s
}

func tailscalePath(p *ipnstate.PeerStatus) string {
	if !p.Online || p.Expired {
		return "unknown"
	}
	if p.CurAddr != "" {
		return "direct"
	}
	// Relay alone is the home DERP, not evidence of an idle peer's path.
	if p.PeerRelay != "" || (p.Active && p.Relay != "") {
		return "relay"
	}
	return "unknown"
}
