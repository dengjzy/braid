package main

import (
	"bytes"
	"encoding/hex"
	"net/netip"
	"testing"
)

var testToken = [tokenSize]byte{0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff}

func TestIPCLayout(t *testing.T) {
	for _, tt := range []struct {
		name, peer, wire string
	}{
		{"IPv4", "100.101.2.4:7733", "00112233445566778899aabbccddeeff0304646502041e3512ff"},
		{"IPv6", "[2001:db8::a:b]:7733", "00112233445566778899aabbccddeeff030620010db80000000000000000000a000b1e3512ff"},
	} {
		t.Run(tt.name, func(t *testing.T) {
			want, err := hex.DecodeString(tt.wire)
			if err != nil {
				t.Fatal(err)
			}
			original := ipcPacket{0x03, netip.MustParseAddrPort(tt.peer), []byte{0x12, 0xff}}
			got := encodeIPC(nil, testToken, original)
			if !bytes.Equal(got, want) {
				t.Fatalf("encoded %x; want %x", got, want)
			}
			decoded, ok := decodeIPC(want, testToken)
			if !ok || decoded.peer != original.peer || decoded.flags != original.flags || !bytes.Equal(decoded.payload, original.payload) {
				t.Fatalf("decode = %+v, %v", decoded, ok)
			}
			for i := 0; i < len(want)-len(original.payload); i++ {
				if _, ok := decodeIPC(want[:i], testToken); ok {
					t.Errorf("accepted truncated header of %d bytes", i)
				}
			}
			if p, ok := decodeIPC(want[:len(want)-len(original.payload)], testToken); !ok || len(p.payload) != 0 {
				t.Fatal("did not accept an empty payload")
			}
		})
	}
}

func TestIPCRejectsInvalidFrames(t *testing.T) {
	good := encodeIPC(nil, testToken, ipcPacket{peer: netip.MustParseAddrPort("127.0.0.1:7733"), payload: make([]byte, maxPayload)})
	if _, ok := decodeIPC(good, testToken); !ok {
		t.Fatal("did not accept 1500 bytes")
	}
	for _, tt := range []struct {
		name  string
		frame []byte
	}{
		{"wrong token", changeByte(good, 4, 0)},
		{"invalid family", changeByte(good, 17, 0x05)},
		{"reserved flags", changeByte(good, 16, 0x80)},
		{"oversize", append(bytes.Clone(good), 0xff)},
	} {
		t.Run(tt.name, func(t *testing.T) {
			if _, ok := decodeIPC(tt.frame, testToken); ok {
				t.Fatal("accepted invalid IPC frame")
			}
		})
	}
}

func changeByte(src []byte, index int, b byte) []byte {
	copy := bytes.Clone(src)
	copy[index] = b
	return copy
}
