package main

import (
	"crypto/subtle"
	"encoding/binary"
	"net/netip"
)

const (
	tokenSize       = 16
	flagTCPFallback = 0x01
	flagRelayPath   = 0x02
	validFlags      = flagTCPFallback | flagRelayPath
	familyIPv4      = 0x04
	familyIPv6      = 0x06
	headerIPv4      = 24
	headerIPv6      = 36
	maxPayload      = 1500
)

type ipcPacket struct {
	flags   byte
	peer    netip.AddrPort
	payload []byte
}

// decodeIPC borrows the payload from the receive buffer.
func decodeIPC(frame []byte, token [tokenSize]byte) (ipcPacket, bool) {
	if len(frame) < headerIPv4 || subtle.ConstantTimeCompare(frame[:tokenSize], token[:]) != 1 || frame[16]&^validFlags != 0 {
		return ipcPacket{}, false
	}
	var addr netip.Addr
	var length int
	switch frame[17] {
	case familyIPv4:
		length = headerIPv4
		addr = netip.AddrFrom4([4]byte(frame[18:22]))
	case familyIPv6:
		length = headerIPv6
		if len(frame) < length {
			return ipcPacket{}, false
		}
		addr = netip.AddrFrom16([16]byte(frame[18:34]))
	default:
		return ipcPacket{}, false
	}
	if len(frame)-length > maxPayload {
		return ipcPacket{}, false
	}
	return ipcPacket{frame[16], netip.AddrPortFrom(addr, binary.BigEndian.Uint16(frame[length-2:length])), frame[length:]}, true
}

func encodeIPC(dst []byte, token [tokenSize]byte, p ipcPacket) []byte {
	if !p.peer.IsValid() || len(p.payload) > maxPayload || p.flags&^validFlags != 0 {
		return nil
	}
	dst = append(dst, token[:]...)
	dst = append(dst, p.flags)
	if p.peer.Addr().Is4() {
		dst = append(dst, familyIPv4)
		ip := p.peer.Addr().As4()
		dst = append(dst, ip[:]...)
	} else {
		dst = append(dst, familyIPv6)
		ip := p.peer.Addr().As16()
		dst = append(dst, ip[:]...)
	}
	dst = binary.BigEndian.AppendUint16(dst, p.peer.Port())
	return append(dst, p.payload...)
}
