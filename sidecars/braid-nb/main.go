package main

import (
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"runtime/debug"
)

const version = "0.1.0"

type capabilities struct {
	UDP            bool `json:"udp"`
	TCPFallback    bool `json:"tcp_fallback"`
	UserspaceNoTUN bool `json:"userspace_no_tun"`
}

var driverCapabilities = capabilities{UDP: true, UserspaceNoTUN: true}

func main() {
	if err := run(os.Args[1:], os.Stdout, os.Stderr); err != nil {
		fmt.Fprintf(os.Stderr, "%s: %v\n", driver, err)
		os.Exit(1)
	}
}

func run(args []string, stdout, stderr io.Writer) error {
	flags := flag.NewFlagSet(driver, flag.ContinueOnError)
	flags.SetOutput(stderr)
	control := flags.String("control-sock", "", "core Unix socket or Windows Named Pipe")
	selfTest := flags.Bool("self-test", false, "report build and driver capabilities and exit")
	if err := flags.Parse(args); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			return nil
		}
		return err
	}
	if flags.NArg() != 0 {
		return errors.New("unexpected positional arguments")
	}
	if *selfTest {
		info, ok := debug.ReadBuildInfo()
		if ok {
			for _, dep := range info.Deps {
				if dep.Path == engineModule {
					return json.NewEncoder(stdout).Encode(struct {
						Driver        string       `json:"driver"`
						Version       string       `json:"version"`
						EngineVersion string       `json:"engine_version"`
						Capabilities  capabilities `json:"capabilities"`
					}{driver, version, dep.Version, driverCapabilities})
				}
			}
		}
		return errors.New("embedded engine missing from build info")
	}
	if *control == "" {
		return errors.New("--control-sock is required")
	}
	conn, err := dialControl(*control)
	if err != nil {
		return fmt.Errorf("connect control socket: %w", err)
	}
	return serveControl(conn)
}
