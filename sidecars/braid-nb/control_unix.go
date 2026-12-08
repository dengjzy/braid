//go:build !windows

package main

import (
	"net"
	"time"
)

func dialControl(path string) (net.Conn, error) {
	return net.DialTimeout("unix", path, 5*time.Second)
}
