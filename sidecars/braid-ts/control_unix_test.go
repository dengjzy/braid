//go:build !windows

package main

import (
	"net"
	"os"
	"path/filepath"
	"testing"
)

func testControlListener(t *testing.T) net.Listener {
	t.Helper()
	// Keep the path below sockaddr_un.sun_path even on macOS.
	dir, err := os.MkdirTemp("", "br")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	l, err := net.Listen("unix", filepath.Join(dir, "rpc"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = l.Close() })
	return l
}
