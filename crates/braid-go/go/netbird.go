package main

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/netip"
	"path/filepath"
	"strconv"
	"time"

	"github.com/netbirdio/netbird/client/embed"
)

type netbirdConfig struct {
	SetupKey      string `json:"setup_key"`
	SetupKeyFile  string `json:"setup_key_file"`
	ManagementURL string `json:"management_url"`
}

func (s *session) openNetbird(ctx context.Context, p startParams) error {
	e := s.engine
	var cfg netbirdConfig
	if err := json.Unmarshal(p.DriverConfig, &cfg); err != nil {
		return errors.New("invalid NetBird configuration")
	}
	key, err := readCredential(cfg.SetupKey, cfg.SetupKeyFile, "setup_key")
	if err != nil {
		return err
	}
	if key == "" {
		return errors.New("NetBird embed requires setup_key or setup_key_file")
	}
	if !validServer(cfg.ManagementURL) {
		return errors.New("invalid NetBird management_url")
	}
	if err := s.claim(p.StateDir); err != nil {
		return err
	}
	if ctx.Err() != nil {
		return errors.New("channel startup cancelled")
	}
	wireguardPort := 0 // The Braid UDP port belongs to the overlay listener, not WireGuard.
	client, err := embed.New(embed.Options{
		DeviceName: p.NodeName, SetupKey: key, ManagementURL: cfg.ManagementURL,
		ConfigPath: filepath.Join(p.StateDir, "netbird.json"),
		// Host restoration state stays in memory. Only the identity is persistent.
		NoUserspace: false, DisableClientRoutes: true, BlockLANAccess: true,
		WireguardPort: &wireguardPort,
		// SDK log entries can contain private URLs and enrollment details.
		LogLevel: "panic", LogOutput: io.Discard,
	})
	if err != nil {
		return errors.New("could not initialize NetBird (check management URL and state directory)")
	}
	// A failed or cancelled Start may have acquired only part of the SDK.
	e.shutdown = func() error {
		err := client.Stop(context.Background())
		if errors.Is(err, embed.ErrClientNotStarted) {
			return nil
		}
		return err
	}
	if err := client.Start(ctx); err != nil {
		if ctx.Err() != nil {
			return errors.New("NetBird startup timed out waiting for the engine")
		}
		return errors.New("NetBird startup failed (check setup key, management URL and network access)")
	}
	// Upstream ListenUDP picks the primary overlay IP and ignores the host
	// part. WriteTo on that same PacketConn preserves Braid's source port.
	pc, err := client.ListenUDP(":" + strconv.Itoa(int(p.ListenPort)))
	if err != nil {
		return errors.New("could not bind NetBird overlay UDP socket")
	}
	e.packets = append(e.packets, pc)
	localIP := udpAddrPort(pc.LocalAddr()).Addr()
	e.status = func(context.Context) (snapshot, error) { return netbirdStatus(client, localIP) }
	e.initial, err = e.status(ctx)
	if err != nil {
		return errors.New("could not query initial NetBird status")
	}
	return nil
}

func netbirdStatus(client *embed.Client, localIP netip.Addr) (snapshot, error) {
	st, err := client.Status()
	if err != nil {
		return snapshot{}, err
	}
	s := snapshot{Online: st.ManagementState.Connected && st.SignalState.Connected, Detail: "connected"}
	switch {
	case !st.ManagementState.Connected:
		s.Detail = "management disconnected"
	case !st.SignalState.Connected:
		s.Detail = "signal disconnected"
	case parseOverlayIP(st.LocalPeerState.IP) != localIP:
		s.addressChanged = true
		s.Online, s.Detail = false, "NetBird overlay address changed, restart channel"
	}
	for _, p := range st.Peers {
		// Only report addresses on the family the local listener can use.
		ip := parseOverlayIP(p.IP)
		if localIP.Is6() {
			ip = parseOverlayIP(p.IPv6)
		}
		if !ip.IsValid() || ip.Is4() != localIP.Is4() {
			continue
		}
		peer := netbirdPeer(ip, p.FQDN, p.ConnStatus == embed.PeerStatusConnected, p.Relayed, p.Latency)
		s.Peers = append(s.Peers, peer)
	}
	return s, nil
}

func netbirdPeer(ip netip.Addr, hostname string, online, relayed bool, latency time.Duration) peerEndpoint {
	p := peerEndpoint{IP: ip, Hostname: hostname, Online: online, Path: "unknown"}
	if online {
		p.Path = "direct"
		if relayed {
			p.Path = "relay"
		}
		if latency > 0 {
			ms := float64(latency) / float64(time.Millisecond)
			p.RTTMS = &ms
		}
	}
	return p
}

func parseOverlayIP(value string) netip.Addr {
	if prefix, err := netip.ParsePrefix(value); err == nil {
		return prefix.Addr().Unmap()
	}
	ip, _ := netip.ParseAddr(value)
	return ip.Unmap()
}
