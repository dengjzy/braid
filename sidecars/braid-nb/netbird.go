package main

import (
	"context"
	"encoding/json"
	"errors"
	"net/netip"
	"os"
	"path/filepath"
	"strconv"
	"time"

	"github.com/netbirdio/netbird/client/embed"
)

const (
	driver       = "netbird"
	engineModule = "github.com/netbirdio/netbird"
)

type netbirdConfig struct {
	SetupKey      string `json:"setup_key"`
	SetupKeyFile  string `json:"setup_key_file"`
	ManagementURL string `json:"management_url"`
}

func openRealEngine(ctx context.Context, p startParams) (*engine, error) {
	var cfg netbirdConfig
	if err := json.Unmarshal(p.DriverConfig, &cfg); err != nil {
		return nil, errors.New("invalid NetBird configuration")
	}
	key, err := readCredential(cfg.SetupKey, cfg.SetupKeyFile, "setup_key")
	if err != nil {
		return nil, err
	}
	if key == "" {
		return nil, errors.New("NetBird embed requires setup_key or setup_key_file")
	}
	if err := os.MkdirAll(p.StateDir, 0700); err != nil {
		return nil, errors.New("could not create NetBird state directory")
	}
	wireguardPort := 0 // The Braid UDP port belongs to the overlay listener, not WireGuard.
	client, err := embed.New(embed.Options{
		DeviceName: p.NodeName, SetupKey: key, ManagementURL: cfg.ManagementURL,
		ConfigPath:  filepath.Join(p.StateDir, "netbird.json"),
		StatePath:   filepath.Join(p.StateDir, "netbird-state.json"),
		NoUserspace: false, DisableClientRoutes: true, BlockLANAccess: true,
		WireguardPort: &wireguardPort,
		// Report sanitized status and log notifications rather than upstream
		// log entries that can contain URLs or authentication details.
		LogLevel: "panic",
	})
	if err != nil {
		return nil, errors.New("could not initialize NetBird; check management URL and state directory")
	}
	if err := client.Start(ctx); err != nil {
		if ctx.Err() != nil {
			return nil, errors.New("NetBird startup timed out waiting for the engine")
		}
		return nil, errors.New("NetBird startup failed; check setup key, management URL and network access")
	}
	e := &engine{shutdown: func() {
		stop, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		defer cancel()
		_ = client.Stop(stop)
	}}
	// Upstream ListenUDP picks the primary overlay IP and ignores the host
	// part. WriteTo on that same PacketConn preserves Braid's source port.
	pc, err := client.ListenUDP(":" + strconv.Itoa(int(p.ListenPort)))
	if err != nil {
		e.close()
		return nil, errors.New("could not bind NetBird overlay UDP socket")
	}
	e.packets = append(e.packets, pc)
	localIP := udpAddrPort(pc.LocalAddr()).Addr()
	e.status = func(context.Context) (snapshot, error) { return netbirdStatus(client, localIP) }
	e.initial, err = e.status(ctx)
	if err != nil {
		e.close()
		return nil, errors.New("could not query initial NetBird status")
	}
	return e, nil
}

func netbirdStatus(client *embed.Client, localIP netip.Addr) (snapshot, error) {
	st, err := client.Status()
	if err != nil {
		return snapshot{}, err
	}
	s := snapshot{online: st.ManagementState.Connected && st.SignalState.Connected, detail: "connected"}
	switch {
	case !st.ManagementState.Connected:
		s.detail = "management disconnected"
	case !st.SignalState.Connected:
		s.detail = "signal disconnected"
	case parseOverlayIP(st.LocalPeerState.IP) != localIP:
		s.online, s.detail = false, "NetBird overlay address changed; restart sidecar"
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
		peer := peerEndpoint{IP: ip, Hostname: p.FQDN, Online: p.ConnStatus == embed.PeerStatusConnected, Path: "unknown"}
		if peer.Online {
			peer.Path = "direct"
			if p.Relayed {
				peer.Path = "relay"
			}
			if p.Latency > 0 {
				ms := float64(p.Latency) / float64(time.Millisecond)
				peer.RTTMS = &ms
			}
		}
		s.peers = append(s.peers, peer)
	}
	return s, nil
}

func parseOverlayIP(value string) netip.Addr {
	if prefix, err := netip.ParsePrefix(value); err == nil {
		return prefix.Addr().Unmap()
	}
	ip, _ := netip.ParseAddr(value)
	return ip.Unmap()
}
