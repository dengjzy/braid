package main

import (
	"net"
	"net/netip"
	"sync"
	"sync/atomic"
)

type bridge struct {
	ipc    *net.UDPConn
	engine *engine
	core   netip.AddrPort
	token  [tokenSize]byte
	failed chan string
	wg     sync.WaitGroup

	// These are sampled peer paths, not per-packet engine metadata.
	relayPeers atomic.Pointer[map[netip.Addr]bool]
}

func (b *bridge) start() {
	var ipv4, ipv6 net.PacketConn
	for _, pc := range b.engine.packets {
		if udpAddrPort(pc.LocalAddr()).Addr().Is4() {
			ipv4 = pc
		} else {
			ipv6 = pc
		}
		b.wg.Go(func() { b.fromUnderlay(pc) })
	}
	b.wg.Go(func() { b.fromCore(ipv4, ipv6) })
}

func (b *bridge) close() {
	_ = b.ipc.Close()
	b.engine.closePackets()
	b.wg.Wait()
	b.engine.stop()
}

func (b *bridge) fromCore(ipv4, ipv6 net.PacketConn) {
	// Read whole UDP datagrams so oversize traffic is dropped, not mistaken
	// for a valid truncated frame or a fatal short-buffer socket error.
	var buf [65536]byte
	for {
		n, src, err := b.ipc.ReadFromUDPAddrPort(buf[:])
		if err != nil {
			b.fail("loopback UDP reader stopped")
			return
		}
		if src != b.core {
			continue
		}
		p, ok := decodeIPC(buf[:n], b.token)
		if !ok || p.flags&flagTCPFallback != 0 || p.peer.Port() == 0 {
			continue
		}
		pc := ipv6
		if p.peer.Addr().Is4() {
			pc = ipv4
		}
		if pc != nil {
			// Individual UDP sends can fail (e.g. a route is temporarily
			// unavailable). Core's end-to-end probes handle packet loss.
			_, _ = pc.WriteTo(p.payload, net.UDPAddrFromAddrPort(p.peer))
		}
	}
}

func (b *bridge) fromUnderlay(pc net.PacketConn) {
	var buf [65536]byte
	var frame [headerIPv6 + maxPayload]byte
	for {
		n, src, err := pc.ReadFrom(buf[:])
		if err != nil {
			b.fail("underlay UDP reader stopped")
			return
		}
		addr := udpAddrPort(src)
		var flags byte
		if relays := b.relayPeers.Load(); relays != nil && (*relays)[addr.Addr()] {
			flags = flagRelayPath
		}
		if data := encodeIPC(frame[:0], b.token, ipcPacket{flags, addr, buf[:n]}); data != nil {
			_, _ = b.ipc.WriteToUDPAddrPort(data, b.core)
		}
	}
}

func (b *bridge) fail(message string) {
	select {
	case b.failed <- message:
	default:
	}
}
