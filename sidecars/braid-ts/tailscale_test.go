package main

import (
	"testing"

	"tailscale.com/ipn/ipnstate"
)

func TestTailscalePeerPath(t *testing.T) {
	for _, tt := range []struct {
		peer ipnstate.PeerStatus
		want string
	}{
		{ipnstate.PeerStatus{Online: true, CurAddr: "endpoint", Relay: "home-derp"}, "direct"},
		{ipnstate.PeerStatus{Online: true, Active: true, Relay: "home-derp"}, "relay"},
		{ipnstate.PeerStatus{Online: true, PeerRelay: "peer-relay"}, "relay"},
		{ipnstate.PeerStatus{Online: true, Relay: "home-derp"}, "unknown"},
		{ipnstate.PeerStatus{Active: true, CurAddr: "old-endpoint"}, "unknown"},
	} {
		if got := tailscalePath(&tt.peer); got != tt.want {
			t.Errorf("path = %q, want %q", got, tt.want)
		}
	}
}
