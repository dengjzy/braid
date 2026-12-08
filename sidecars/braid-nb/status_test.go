package main

import (
	"bufio"
	"net"
	"net/netip"
	"testing"
)

func TestStatusEvents(t *testing.T) {
	core, sidecar := net.Pipe()
	defer core.Close()
	defer sidecar.Close()
	p := testCore{ctrl: core, reader: bufio.NewReader(core)}
	c := control{conn: sidecar, bridge: &bridge{}, started: startResult{ListenPort: 7733}}
	direct := peerEndpoint{IP: netip.MustParseAddr("100.101.2.4"), Hostname: "nas", Online: true, Path: "direct"}
	relay := direct
	relay.Path = "relay"
	for _, tt := range []struct {
		state   snapshot
		problem string
		events  []string
		hint    bool
	}{
		{snapshot{online: true, peers: []peerEndpoint{direct}}, "", []string{"online", "peer_changed"}, false},
		{snapshot{online: true, peers: []peerEndpoint{relay}}, "", []string{"path_changed"}, true},
		{snapshot{online: true, peers: []peerEndpoint{relay}}, "", nil, true},
		{snapshot{}, "test bridge failure", []string{"error", "offline", "peer_changed"}, false},
	} {
		finished := make(chan error, 1)
		go func() { finished <- c.record(tt.state, tt.problem) }()
		for _, kind := range tt.events {
			p.notify(t, "event", kind)
		}
		if err := <-finished; err != nil {
			t.Fatal(err)
		}
		if relays := c.bridge.relayPeers.Load(); (*relays)[direct.IP] != tt.hint {
			t.Fatal("incorrect cached relay hint")
		}
	}
}
