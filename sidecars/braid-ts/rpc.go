package main

import (
	"bufio"
	"context"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/netip"
	"strings"
	"time"
	"unicode/utf8"
)

const (
	rpcVersion  = "2.0"
	maxLine     = 1 << 20
	startWait   = 25 * time.Second // allow time to reply before the core startup deadline
	statusWait  = 3 * time.Second
	statusEvery = 5 * time.Second
)

type rpcRequest struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id"`
	Method  string          `json:"method"`
	Params  json.RawMessage `json:"params"`
}

type rpcError struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
}

type rpcResponse struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id"`
	Result  any             `json:"result,omitempty"`
	Error   *rpcError       `json:"error,omitempty"`
}

type notification struct {
	JSONRPC string `json:"jsonrpc"`
	Method  string `json:"method"`
	Params  any    `json:"params"`
}

type startResult struct {
	Driver          string         `json:"driver"`
	Version         string         `json:"version"`
	SidecarDataAddr netip.AddrPort `json:"sidecar_data_addr"`
	SelfUnderlayIP  netip.Addr     `json:"self_underlay_ip"`
	ListenPort      uint16         `json:"listen_port"`
	Capabilities    capabilities   `json:"capabilities"`
}

type statusResult struct {
	Online          bool           `json:"online"`
	SelfUnderlayIP  netip.Addr     `json:"self_underlay_ip"`
	SidecarDataAddr netip.AddrPort `json:"sidecar_data_addr"`
	Version         string         `json:"version"`
	Detail          string         `json:"detail"`
	KeyExpiry       string         `json:"key_expiry,omitempty"`
}

type peersResult struct {
	Peers []peerEndpoint `json:"peers"`
}

type eventParams struct {
	Kind    string         `json:"kind"`
	Message string         `json:"message"`
	Peers   []peerEndpoint `json:"peers"`
}

type logParams struct {
	Level   string `json:"level"`
	Message string `json:"message"`
}

// readControl only delivers complete LF-terminated lines, including the
// full 1 MiB limit before the delimiter.
func readControl(ctx context.Context, r io.Reader, lines chan<- []byte, done chan<- error) {
	reader := bufio.NewReaderSize(r, maxLine+1)
	for {
		line, err := reader.ReadSlice('\n')
		if err != nil {
			if errors.Is(err, bufio.ErrBufferFull) {
				err = errors.New("control line exceeds 1 MiB")
			} else if errors.Is(err, io.EOF) && len(line) != 0 {
				err = errors.New("unterminated control line")
			}
			done <- err
			return
		}
		select {
		case lines <- append([]byte(nil), line[:len(line)-1]...):
		case <-ctx.Done():
			return
		}
	}
}

type control struct {
	conn     net.Conn
	bridge   *bridge
	failures <-chan string
	started  startResult
	last     snapshot
	problem  string
	broken   bool
}

func serveControl(conn net.Conn) error {
	defer conn.Close()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	lines, done := make(chan []byte), make(chan error, 1)
	go readControl(ctx, conn, lines, done)
	c := control{conn: conn}
	defer func() {
		if c.bridge != nil && !c.broken {
			c.bridge.close()
		}
	}()
	ticker := time.NewTicker(statusEvery)
	defer ticker.Stop()
	for {
		select {
		case line := <-lines:
			stop, err := c.handle(ctx, line)
			if stop || err != nil {
				return err
			}
		case err := <-done:
			if errors.Is(err, io.EOF) {
				return nil
			}
			return err
		case <-ticker.C:
			if c.bridge != nil && !c.broken {
				if err := c.refresh(ctx); err != nil {
					return err
				}
			}
		case failure := <-c.failures:
			c.failures = nil
			c.broken = true
			c.bridge.close()
			if err := c.record(snapshot{detail: failure}, failure); err != nil {
				return err
			}
		}
	}
}

func (c *control) send(message any) error {
	line, err := json.Marshal(message)
	if err != nil {
		return err
	}
	if len(line) > maxLine {
		return errors.New("control reply exceeds 1 MiB")
	}
	if err := c.conn.SetWriteDeadline(time.Now().Add(5 * time.Second)); err != nil {
		return err
	}
	_, err = c.conn.Write(append(line, '\n'))
	return err
}

func (c *control) reply(id json.RawMessage, result any, failure *rpcError) error {
	if id == nil { // A JSON-RPC notification has no reply.
		return nil
	}
	return c.send(rpcResponse{rpcVersion, id, result, failure})
}

func (c *control) event(kind, message string) error {
	return c.send(notification{rpcVersion, "event", eventParams{kind, message, c.last.peers}})
}

func (c *control) handle(ctx context.Context, line []byte) (bool, error) {
	null := json.RawMessage("null")
	if !utf8.Valid(line) || !json.Valid(line) {
		return false, c.reply(null, nil, &rpcError{-32700, "parse error"})
	}
	var req rpcRequest
	if json.Unmarshal(line, &req) != nil || req.JSONRPC != rpcVersion || req.Method == "" || !validID(req.ID) {
		return false, c.reply(null, nil, &rpcError{-32600, "invalid request"})
	}
	invalidParams := &rpcError{-32602, "invalid params"}
	switch req.Method {
	case "start":
		var p startParams
		var token [tokenSize]byte
		if !isObject(req.Params) || json.Unmarshal(req.Params, &p) != nil || !isObject(p.DriverConfig) ||
			len(p.TokenHex) != 2*tokenSize || p.TokenHex != strings.ToLower(p.TokenHex) ||
			!p.CoreDataAddr.Addr().Is4() || !p.CoreDataAddr.Addr().IsLoopback() || p.CoreDataAddr.Port() == 0 {
			return false, c.reply(req.ID, nil, invalidParams)
		}
		if _, err := hex.Decode(token[:], []byte(p.TokenHex)); err != nil {
			return false, c.reply(req.ID, nil, invalidParams)
		}
		return false, c.start(ctx, req.ID, p, token)
	case "status", "peers", "stop":
		if len(req.Params) != 0 {
			var fields map[string]json.RawMessage
			if !isObject(req.Params) || json.Unmarshal(req.Params, &fields) != nil || len(fields) != 0 {
				return false, c.reply(req.ID, nil, invalidParams)
			}
		}
	default:
		return false, c.reply(req.ID, nil, &rpcError{-32601, "method not found"})
	}
	switch req.Method {
	case "stop":
		return true, c.reply(req.ID, struct {
			OK bool `json:"ok"`
		}{true}, nil)
	case "peers", "status":
		if c.bridge != nil && !c.broken {
			if err := c.refresh(ctx); err != nil {
				return false, err
			}
		}
		if req.Method == "peers" {
			peers := c.last.peers
			if peers == nil {
				peers = []peerEndpoint{}
			}
			return false, c.reply(req.ID, peersResult{peers}, nil)
		}
		if c.bridge == nil {
			return false, c.reply(req.ID, nil, &rpcError{-32000, "sidecar not started"})
		}
		s := c.started
		return false, c.reply(req.ID, statusResult{
			Online:          c.last.online,
			SelfUnderlayIP:  s.SelfUnderlayIP,
			SidecarDataAddr: s.SidecarDataAddr,
			Version:         version,
			Detail:          c.last.detail,
			KeyExpiry:       c.last.keyExpiry,
		}, nil)
	}
	panic("unreachable RPC method")
}

func validID(id json.RawMessage) bool {
	if len(id) == 0 {
		return true
	}
	first := id[0]
	return first == '"' || first == 'n' || first == '-' || (first >= '0' && first <= '9')
}

func isObject(raw json.RawMessage) bool { return len(raw) > 0 && raw[0] == '{' }

func (c *control) start(ctx context.Context, id json.RawMessage, p startParams, token [tokenSize]byte) error {
	if c.bridge != nil {
		return c.reply(id, nil, &rpcError{-32000, "sidecar already started"})
	}
	ipc, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		return c.reply(id, nil, &rpcError{-32000, "could not bind loopback IPC socket"})
	}
	startup, cancel := context.WithTimeout(ctx, startWait)
	defer cancel()
	e, err := openEngine(startup, p)
	if err != nil {
		_ = ipc.Close()
		if err := c.reply(id, nil, &rpcError{-32000, err.Error()}); err != nil {
			return err
		}
		return c.send(notification{rpcVersion, "event", eventParams{"error", err.Error(), []peerEndpoint{}}})
	}
	underlay := udpAddrPort(e.packets[0].LocalAddr())
	c.started = startResult{driver, version, ipc.LocalAddr().(*net.UDPAddr).AddrPort(), underlay.Addr(), underlay.Port(), driverCapabilities}
	c.bridge = &bridge{ipc: ipc, engine: e, core: p.CoreDataAddr, token: token, failed: make(chan string, 1)}
	c.failures = c.bridge.failed
	c.last = e.initial
	c.last.normalize(c.started.ListenPort)
	c.updateRelayHints()
	c.bridge.start()
	if err := c.reply(id, c.started, nil); err != nil {
		return err
	}
	if err := c.event("ready", "underlay UDP listener ready"); err != nil {
		return err
	}
	if c.last.online {
		if err := c.event("online", "underlay connected"); err != nil {
			return err
		}
	}
	return c.send(notification{rpcVersion, "log", logParams{"info", "listening on " + underlay.String()}})
}

func (c *control) refresh(ctx context.Context) error {
	query, cancel := context.WithTimeout(ctx, statusWait)
	defer cancel()
	s, err := c.bridge.engine.status(query)
	if err != nil {
		return c.record(snapshot{detail: "engine status unavailable", peers: c.last.peers}, "engine status unavailable")
	}
	return c.record(s, "")
}

func (c *control) record(s snapshot, problem string) error {
	s.normalize(c.started.ListenPort)
	prev, prevProblem := c.last, c.problem
	c.last, c.problem = s, problem
	c.updateRelayHints()
	if problem != "" && problem != prevProblem {
		if err := c.event("error", problem); err != nil {
			return err
		}
	}
	if prev.online != s.online {
		kind, message := "offline", "underlay disconnected"
		if s.online {
			kind, message = "online", "underlay connected"
		}
		if err := c.event(kind, message); err != nil {
			return err
		}
	}
	roster, path := peerChanges(prev.peers, s.peers)
	if roster {
		if err := c.event("peer_changed", "underlay peer roster or availability changed"); err != nil {
			return err
		}
	}
	if path {
		return c.event("path_changed", "underlay peer path changed")
	}
	return nil
}

func (c *control) updateRelayHints() {
	relays := make(map[netip.Addr]bool)
	if c.last.online {
		for _, peer := range c.last.peers {
			if peer.Online && peer.Path == "relay" {
				relays[peer.IP] = true
			}
		}
	}
	c.bridge.relayPeers.Store(&relays)
}
