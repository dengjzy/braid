package main

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"net/netip"
	"os"
	"strings"
)

type startParams struct {
	NodeName     string          `json:"node_name"`
	StateDir     string          `json:"state_dir"`
	CoreDataAddr netip.AddrPort  `json:"core_data_addr"`
	TokenHex     string          `json:"ipc_token_hex"`
	ListenPort   uint16          `json:"listen_port"`
	DriverConfig json.RawMessage `json:"driver_config"`
}

type localConfig struct {
	MockLoopback bool   `json:"mock_loopback"`
	MockBindAddr string `json:"mock_bind_addr"`
}

type engine struct {
	packets  []net.PacketConn
	initial  snapshot
	status   func(context.Context) (snapshot, error)
	shutdown func()
}

func (e *engine) closePackets() {
	for _, pc := range e.packets {
		_ = pc.Close()
	}
}

func (e *engine) stop() {
	if e.shutdown != nil {
		e.shutdown()
	}
}

func (e *engine) close() {
	e.closePackets()
	e.stop()
}

func openEngine(ctx context.Context, p startParams) (*engine, error) {
	var cfg localConfig
	if err := json.Unmarshal(p.DriverConfig, &cfg); err != nil {
		return nil, errors.New("invalid mock loopback configuration")
	}
	if cfg.MockLoopback {
		addr := cfg.MockBindAddr
		if addr == "" {
			addr = "127.0.0.1:0"
		}
		ap, err := netip.ParseAddrPort(addr)
		if err != nil || !ap.Addr().IsLoopback() || ap.Addr().Zone() != "" {
			return nil, errors.New("mock_bind_addr must be a numeric loopback UDP address")
		}
		pc, err := net.ListenUDP("udp", net.UDPAddrFromAddrPort(ap))
		if err != nil {
			return nil, errors.New("could not bind mock underlay UDP socket")
		}
		s := snapshot{online: true, detail: "mock_loopback"}
		return &engine{
			packets: []net.PacketConn{pc}, initial: s,
			status: func(context.Context) (snapshot, error) { return s, nil },
		}, nil
	}
	if p.NodeName == "" || p.StateDir == "" {
		return nil, errors.New("node_name and state_dir are required in engine mode")
	}
	return openRealEngine(ctx, p)
}

// Keep credentials, file paths, and raw upstream errors out of control logs.
func readCredential(value, file, name string) (string, error) {
	if value != "" && file != "" {
		return "", errors.New("specify only one of " + name + " and " + name + "_file")
	}
	if file != "" {
		contents, err := os.ReadFile(file)
		if err != nil {
			return "", errors.New("could not read " + name + "_file")
		}
		value = string(contents)
	}
	value = strings.TrimSpace(value)
	if file != "" && value == "" {
		return "", errors.New(name + "_file is empty")
	}
	return value, nil
}

func udpAddrPort(addr net.Addr) netip.AddrPort {
	if udp, ok := addr.(*net.UDPAddr); ok {
		ap := udp.AddrPort()
		return netip.AddrPortFrom(ap.Addr().Unmap(), ap.Port())
	}
	if addr != nil {
		ap, _ := netip.ParseAddrPort(addr.String())
		return ap
	}
	return netip.AddrPort{}
}
