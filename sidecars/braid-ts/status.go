package main

import (
	"net/netip"
	"slices"
)

type peerEndpoint struct {
	IP       netip.Addr `json:"underlay_ip"`
	Port     uint16     `json:"port"`
	Hostname string     `json:"hostname"`
	Online   bool       `json:"online"`
	Path     string     `json:"path"`
	RTTMS    *float64   `json:"rtt_ms,omitempty"`
}

type snapshot struct {
	online bool
	detail string
	// keyExpiry is the node key expiry reported by the control plane, if any.
	keyExpiry string
	peers     []peerEndpoint
}

func (s *snapshot) normalize(port uint16) {
	if s.peers == nil {
		s.peers = []peerEndpoint{}
	}
	for i := range s.peers {
		s.peers[i].Port = port
	}
	slices.SortFunc(s.peers, func(a, b peerEndpoint) int { return a.IP.Compare(b.IP) })
}

func peerChanges(before, after []peerEndpoint) (rosterChanged, pathChanged bool) {
	previous := make(map[netip.Addr]peerEndpoint, len(before))
	for _, p := range before {
		previous[p.IP] = p
	}
	rosterChanged = len(before) != len(after)
	for _, p := range after {
		old, exists := previous[p.IP]
		if !exists || p.Hostname != old.Hostname || p.Online != old.Online || p.Port != old.Port {
			rosterChanged = true
		}
		if exists && p.Path != old.Path {
			pathChanged = true
		}
	}
	return rosterChanged, pathChanged
}
