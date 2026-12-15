package main

import (
	"net/netip"
	"testing"
	"time"

	"tailscale.com/ipn"
	"tailscale.com/ipn/ipnstate"
	"tailscale.com/types/key"
)

// Pure SDK status fixtures. No managed network, login, or identity is involved.
func TestTailscaleSnapshot(t *testing.T) {
	e := &engine{}
	if err := e.openMock(nil); err != nil {
		t.Fatal(err)
	}
	defer e.closePackets()
	ap := udpAddrPort(e.packets[0].LocalAddr())
	expiry := time.Date(2030, 1, 1, 9, 30, 0, 0, time.FixedZone("local", 3600))
	a, b := netip.MustParseAddr("127.0.0.2"), netip.MustParseAddr("::1")
	peer := &ipnstate.PeerStatus{Online: true, Active: true, Relay: "relay", HostName: "test", TailscaleIPs: []netip.Addr{b, a}}
	st := &ipnstate.Status{
		BackendState: ipn.Running.String(),
		TailscaleIPs: []netip.Addr{ap.Addr()},
		Self:         &ipnstate.PeerStatus{KeyExpiry: &expiry},
		Peer:         map[key.NodePublic]*ipnstate.PeerStatus{{}: peer},
	}
	s := &session{port: ap.Port()}
	got := tailscaleSnapshot(st, e.packets)
	s.update(&got)
	if !got.Online || got.KeyExpiry != "2030-01-01T08:30:00Z" || len(got.Peers) != 2 {
		t.Fatalf("bad snapshot: %+v", got)
	}
	if got.Peers[0].IP != a || got.Peers[1].IP != b || got.Peers[1].Port != ap.Port() || got.Peers[0].Hostname != "test" {
		t.Fatalf("bad peer normalization: %+v", got.Peers)
	}
	if !(*s.relays.Load())[a] || !(*s.relays.Load())[b] {
		t.Fatal("missing relay hint")
	}
	st.Self.KeyExpiry = nil
	if noExpiry := tailscaleSnapshot(st, e.packets); !noExpiry.Online || noExpiry.KeyExpiry != "" {
		t.Fatal("node without an expiry was not handled")
	}
	st.TailscaleIPs = nil
	got = tailscaleSnapshot(st, e.packets)
	s.update(&got)
	if got.Online || !got.addressChanged || len(*s.relays.Load()) != 0 {
		t.Fatal("kept stale relay hints after a bound address changed")
	}
	peer.Expired = true
	got = tailscaleSnapshot(st, e.packets)
	if got.Peers[0].Online || got.Peers[0].Path != "unknown" {
		t.Fatal("expired peer reported reachable")
	}
}

func TestTailscalePath(t *testing.T) {
	for _, item := range []struct {
		peer ipnstate.PeerStatus
		path string
	}{
		{ipnstate.PeerStatus{Online: true, CurAddr: "endpoint", Relay: "home"}, "direct"},
		{ipnstate.PeerStatus{Online: true, PeerRelay: "via-peer"}, "relay"},
		{ipnstate.PeerStatus{Online: true, Relay: "home"}, "unknown"},
		{ipnstate.PeerStatus{Active: true, CurAddr: "old"}, "unknown"},
	} {
		if got := tailscalePath(&item.peer); got != item.path {
			t.Errorf("got %s, want %s", got, item.path)
		}
	}
}

func TestNetbirdPeer(t *testing.T) {
	ip := parseOverlayIP("127.0.0.5/8")
	if ip.String() != "127.0.0.5" || parseOverlayIP("::ffff:127.0.0.5") != ip || parseOverlayIP("unassigned").IsValid() {
		t.Fatal("invalid overlay address normalization")
	}
	p := netbirdPeer(ip, "test", true, true, 1250*time.Microsecond)
	if !p.Online || p.Path != "relay" || p.RTTMS == nil || *p.RTTMS != 1.25 {
		t.Fatalf("invalid relay RTT: %+v", p)
	}
	p = netbirdPeer(ip, "test", false, true, time.Second)
	if p.Path != "unknown" || p.RTTMS != nil {
		t.Fatal("stale disconnected peer metrics")
	}
	p = netbirdPeer(ip, "test", true, false, 0)
	if p.Path != "direct" || p.RTTMS != nil {
		t.Fatal("zero-valued RTT reported")
	}
}
