package main

import (
	"crypto/rand"
	"fmt"
	"net"
	"testing"

	"github.com/Microsoft/go-winio"
)

func testControlListener(t *testing.T) net.Listener {
	t.Helper()
	var nonce [16]byte
	if _, err := rand.Read(nonce[:]); err != nil {
		t.Fatal(err)
	}
	l, err := winio.ListenPipe(fmt.Sprintf(`\\.\pipe\braid-test-%x`, nonce), nil)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = l.Close() })
	return l
}
