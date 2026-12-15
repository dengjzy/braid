package main

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"net/netip"
	"os"
	"path/filepath"
	"slices"
	"time"

	"tailscale.com/client/local"
	"tailscale.com/ipn"
	"tailscale.com/ipn/ipnstate"
	"tailscale.com/tsnet"
)

type tailscaleConfig struct {
	AuthKey     string `json:"auth_key"`
	AuthKeyFile string `json:"auth_key_file"`
	ControlURL  string `json:"control_url"`
	Ephemeral   bool   `json:"ephemeral"`
}

func (s *session) openTailscale(ctx context.Context, p startParams) error {
	e := s.engine
	var cfg tailscaleConfig
	if err := json.Unmarshal(p.DriverConfig, &cfg); err != nil {
		return errors.New("invalid Tailscale configuration")
	}
	key, err := readCredential(cfg.AuthKey, cfg.AuthKeyFile, "auth_key")
	if err != nil {
		return err
	}
	if key == "" {
		// An existing identity can be reused without an enrollment key.
		state, err := os.Stat(filepath.Join(p.StateDir, "tailscaled.state"))
		if err != nil || !state.Mode().IsRegular() || state.Size() == 0 {
			return errors.New("Tailscale needs auth_key, auth_key_file or an existing identity")
		}
	}
	if !validServer(cfg.ControlURL) {
		return errors.New("invalid Tailscale control_url")
	}
	if err := s.claim(p.StateDir); err != nil {
		return err
	}
	if ctx.Err() != nil {
		return errors.New("channel startup cancelled")
	}
	srv := &tsnet.Server{
		Hostname: p.NodeName, Dir: p.StateDir, AuthKey: key, ControlURL: cfg.ControlURL, Ephemeral: cfg.Ephemeral,
		// Do not expose upstream URLs, prompts or raw SDK errors.
		UserLogf: func(string, ...any) {},
	}
	e.shutdown = srv.Close
	st, err := srv.Up(ctx)
	if err != nil {
		if ctx.Err() != nil {
			return errors.New("Tailscale startup timed out waiting for the tailnet")
		}
		return errors.New("Tailscale startup failed (check auth, control URL and state directory)")
	}
	lc, err := srv.LocalClient()
	if err != nil {
		return errors.New("could not open Tailscale local status client")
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
			return errors.New("could not bind Tailscale overlay UDP socket")
		}
		e.packets = append(e.packets, pc)
		port = udpAddrPort(pc.LocalAddr()).Port()
	}
	if len(e.packets) == 0 {
		return errors.New("Tailscale did not assign an overlay IP")
	}
	e.initial = tailscaleSnapshot(st, e.packets)
	e.status = func(ctx context.Context) (snapshot, error) { return tailscaleStatus(ctx, lc, e.packets) }
	return nil
}

func tailscaleStatus(ctx context.Context, lc *local.Client, packets []net.PacketConn) (snapshot, error) {
	st, err := lc.Status(ctx)
	if err != nil {
		return snapshot{}, err
	}
	return tailscaleSnapshot(st, packets), nil
}

func tailscaleSnapshot(st *ipnstate.Status, packets []net.PacketConn) snapshot {
	s := snapshot{Online: st.BackendState == ipn.Running.String(), Detail: st.BackendState}
	if st.Self != nil && st.Self.KeyExpiry != nil && !st.Self.KeyExpiry.IsZero() {
		s.KeyExpiry = st.Self.KeyExpiry.UTC().Format(time.RFC3339)
	}
	if s.Online {
		for _, pc := range packets {
			ip := udpAddrPort(pc.LocalAddr()).Addr()
			if !slices.Contains(st.TailscaleIPs, ip) {
				s.addressChanged = true
				s.Online, s.Detail = false, "Tailscale overlay address changed, restart channel"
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
				s.Peers = append(s.Peers, peerEndpoint{IP: ip, Hostname: peer.HostName, Online: peer.Online && !peer.Expired, Path: tailscalePath(peer)})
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
