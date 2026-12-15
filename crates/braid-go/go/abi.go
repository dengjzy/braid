package main

/*
#include <stdint.h>

// Host byte order for port. The IP contains 4 or 16 network-order octets.
// This struct is local to the ABI and never transmitted on the network.
typedef struct {
    uint8_t ip[16];
    uint16_t port;
    uint8_t family;
    uint8_t flags;
} BraidGoEndpoint;
*/
import "C"

import (
	"encoding/json"
	"net"
	"net/netip"
	"time"
	"unsafe"
)

// All buffers belong to the caller and are borrowed for one synchronous call.
// No Go pointer escapes to Rust. Negative codes and the startup diagnostic are
// deliberately independent of raw SDK errors and panic values.
const (
	closed        = -1
	invalid       = -2
	socketError   = -3
	statusError   = -4
	internalError = -5
	tooLarge      = -6
)

func guard(rc *C.int) {
	if recover() != nil {
		*rc = internalError
	}
}

func endpoint(out *C.BraidGoEndpoint, ap netip.AddrPort, flags byte) {
	*out = C.BraidGoEndpoint{port: C.uint16_t(ap.Port()), family: 6, flags: C.uint8_t(flags)}
	if ap.Addr().Is4() {
		out.family = 4
	}
	for i, b := range ap.Addr().AsSlice() {
		out.ip[i] = C.uint8_t(b)
	}
}

//export BraidGoNew
func BraidGoNew() (id C.uint64_t) {
	defer func() {
		if recover() != nil {
			id = 0
		}
	}()
	return C.uint64_t(allocate())
}

//export BraidGoStart
func BraidGoStart(id C.uint64_t, input *C.uint8_t, n C.uint32_t, local *C.BraidGoEndpoint, problem *C.uint8_t, capacity C.uint32_t) (rc C.int) {
	defer guard(&rc)
	s := lookup(uint64(id))
	if s == nil {
		return closed
	}
	if input == nil || local == nil || problem == nil || n == 0 || capacity == 0 {
		return invalid
	}
	var p startParams
	if err := json.Unmarshal(unsafe.Slice((*byte)(unsafe.Pointer(input)), int(n)), &p); err != nil {
		return invalid
	}
	addr, count, err := s.start(p)
	if err != nil {
		copy(unsafe.Slice((*byte)(unsafe.Pointer(problem)), int(capacity)), err.Error())
		return invalid
	}
	endpoint(local, addr, 0)
	return C.int(count)
}

//export BraidGoRead
func BraidGoRead(id C.uint64_t, index C.uint8_t, output *C.uint8_t, capacity C.uint32_t, src *C.BraidGoEndpoint) (rc C.int) {
	defer guard(&rc)
	s := lookup(uint64(id))
	if s == nil {
		return closed
	}
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.ctx.Err() != nil || s.engine == nil {
		return closed
	}
	if int(index) >= len(s.engine.packets) || src == nil || output == nil || capacity < 65536 {
		return invalid
	}
	// Read the entire datagram into the Rust receive buffer. net.PacketConn
	// does not retain the slice after returning.
	buf := unsafe.Slice((*byte)(unsafe.Pointer(output)), int(capacity))
	pc := s.engine.packets[index]
	for {
		n, addr, err := pc.ReadFrom(buf)
		if s.ctx.Err() != nil {
			return closed
		}
		if err != nil {
			return socketError
		}
		ap := udpAddrPort(addr)
		if !ap.IsValid() || ap.Port() == 0 || (s.engine.mock && !ap.Addr().IsLoopback()) {
			continue
		}
		var flags byte
		if hints := s.relays.Load(); hints != nil && (*hints)[ap.Addr()] {
			flags = relayFlag
		}
		endpoint(src, ap, flags)
		return C.int(n)
	}
}

//export BraidGoWrite
func BraidGoWrite(id C.uint64_t, input *C.uint8_t, n C.uint32_t, dest *C.BraidGoEndpoint) (rc C.int) {
	defer guard(&rc)
	s := lookup(uint64(id))
	if s == nil {
		return closed
	}
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.ctx.Err() != nil || s.engine == nil {
		return closed
	}
	if dest == nil || dest.port == 0 || (input == nil && n != 0) || n > 65527 || dest.flags & ^C.uint8_t(relayFlag) != 0 {
		return invalid
	}
	var bytes [16]byte
	for i, v := range dest.ip {
		bytes[i] = byte(v)
	}
	var ip netip.Addr
	switch dest.family {
	case 4:
		ip = netip.AddrFrom4([4]byte(bytes[:4]))
	case 6:
		ip = netip.AddrFrom16(bytes).Unmap()
	default:
		return invalid
	}
	if ip.IsUnspecified() || (s.engine.mock && !ip.IsLoopback()) {
		return invalid
	}
	pc := s.socket(ip)
	if pc == nil {
		return invalid
	}
	if err := pc.SetWriteDeadline(time.Now().Add(writeWait)); err != nil {
		return socketError
	}
	payload := unsafe.Slice((*byte)(unsafe.Pointer(input)), int(n))
	addr := net.UDPAddrFromAddrPort(netip.AddrPortFrom(ip, uint16(dest.port)))
	written, err := pc.WriteTo(payload, addr)
	if err != nil || written != len(payload) {
		return socketError
	}
	return C.int(written)
}

//export BraidGoQuery
func BraidGoQuery(id C.uint64_t, peers C.uint8_t, output *C.uint8_t, capacity C.uint32_t) (rc C.int) {
	defer guard(&rc)
	s := lookup(uint64(id))
	if s == nil {
		return closed
	}
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.ctx.Err() != nil || s.engine == nil {
		return closed
	}
	if output == nil {
		return invalid
	}
	st, err := s.query()
	if err != nil {
		return statusError
	}
	if peers == 0 {
		st.Peers = nil
	}
	data, err := json.Marshal(st)
	if err != nil {
		return statusError
	}
	if len(data) > int(capacity) {
		return tooLarge
	}
	return C.int(copy(unsafe.Slice((*byte)(unsafe.Pointer(output)), int(capacity)), data))
}

//export BraidGoCancel
func BraidGoCancel(id C.uint64_t) (rc C.int) {
	defer guard(&rc)
	if s := lookup(uint64(id)); s != nil {
		s.cancel()
	}
	return 0
}

//export BraidGoRelease
func BraidGoRelease(id C.uint64_t) (rc C.int) {
	defer guard(&rc)
	if err := release(uint64(id)); err != nil {
		return socketError
	}
	return 0
}

// Required by Go's c-archive build mode. Never called.
func main() {}
