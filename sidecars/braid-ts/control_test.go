package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/netip"
	"os"
	"os/exec"
	"testing"
	"time"
)

// Invoke the real CLI from a child test process, without building a second binary.
func TestSidecarProcess(t *testing.T) {
	if os.Getenv("BRAID_SIDECAR_TEST_CHILD") != "1" {
		return
	}
	for i, arg := range os.Args {
		if arg == "--" {
			os.Args = append(os.Args[:1], os.Args[i+1:]...)
			main()
			os.Exit(0)
		}
	}
	os.Exit(2)
}

type testCore struct {
	ctrl    net.Conn
	reader  *bufio.Reader
	udp     *net.UDPConn
	process *exec.Cmd
	started startResult
	token   [tokenSize]byte
}

func newTestCore(t *testing.T, token [tokenSize]byte) *testCore {
	t.Helper()
	listener := testControlListener(t)
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	t.Cleanup(cancel)
	cmd := exec.CommandContext(ctx, os.Args[0], "-test.run=^TestSidecarProcess$", "--", "--control-sock", listener.Addr().String())
	cmd.Env = append(os.Environ(), "BRAID_SIDECAR_TEST_CHILD=1")
	cmd.Stderr = os.Stderr
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	p := &testCore{process: cmd, token: token}
	t.Cleanup(func() {
		if p.process != nil {
			_ = p.process.Process.Kill()
			_ = p.process.Wait()
		}
	})
	type accepted struct {
		conn net.Conn
		err  error
	}
	accept := make(chan accepted)
	go func() {
		conn, err := listener.Accept()
		select {
		case accept <- accepted{conn, err}:
		case <-ctx.Done():
			if conn != nil {
				_ = conn.Close()
			}
		}
	}()
	select {
	case a := <-accept:
		if a.err != nil {
			t.Fatal(a.err)
		}
		p.ctrl = a.conn
	case <-ctx.Done():
		t.Fatal("sidecar did not connect to control listener")
	}
	t.Cleanup(func() { _ = p.ctrl.Close() })
	p.reader = bufio.NewReader(p.ctrl)
	p.udp = listenTestUDP(t)
	return p
}

func listenTestUDP(t *testing.T) *net.UDPConn {
	t.Helper()
	pc, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = pc.Close() })
	return pc
}

func (p *testCore) sendLine(t *testing.T, frame []byte) {
	t.Helper()
	if err := p.ctrl.SetWriteDeadline(time.Now().Add(3 * time.Second)); err != nil {
		t.Fatal(err)
	}
	if _, err := p.ctrl.Write(append(frame, '\n')); err != nil {
		t.Fatal(err)
	}
}

type receivedRPC struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id"`
	Method  string          `json:"method"`
	Result  json.RawMessage `json:"result"`
	Params  json.RawMessage `json:"params"`
	Error   *rpcError       `json:"error"`
}

func (p *testCore) read(t *testing.T) receivedRPC {
	t.Helper()
	if err := p.ctrl.SetReadDeadline(time.Now().Add(3 * time.Second)); err != nil {
		t.Fatal(err)
	}
	line, err := p.reader.ReadBytes('\n')
	if err != nil {
		t.Fatal(err)
	}
	var msg receivedRPC
	if err := json.Unmarshal(line, &msg); err != nil || msg.JSONRPC != "2.0" {
		t.Fatalf("invalid RPC message %s: %v", line, err)
	}
	return msg
}

func (p *testCore) sendRPC(t *testing.T, id, method string, params any) {
	t.Helper()
	frame, err := json.Marshal(struct {
		JSONRPC string          `json:"jsonrpc"`
		ID      json.RawMessage `json:"id"`
		Method  string          `json:"method"`
		Params  any             `json:"params"`
	}{"2.0", json.RawMessage(id), method, params})
	if err != nil {
		t.Fatal(err)
	}
	p.sendLine(t, frame)
}

func (p *testCore) reply(t *testing.T, id string, code int, result any) {
	t.Helper()
	msg := p.read(t)
	if msg.Method != "" || string(msg.ID) != id {
		t.Fatalf("expected response to %s; got %+v", id, msg)
	}
	if code != 0 {
		if msg.Error == nil || msg.Error.Code != code || msg.Error.Message == "" || msg.Result != nil {
			t.Fatalf("expected error %d; got %+v", code, msg)
		}
		return
	}
	if msg.Error != nil || msg.Result == nil {
		t.Fatalf("expected result; got %+v", msg)
	}
	if err := json.Unmarshal(msg.Result, result); err != nil {
		t.Fatal(err)
	}
}

func (p *testCore) notify(t *testing.T, method, label string) {
	t.Helper()
	msg := p.read(t)
	if msg.Method != method || msg.ID != nil || msg.Result != nil || msg.Error != nil {
		t.Fatalf("expected %s notification; got %+v", method, msg)
	}
	if method == "event" {
		var ev eventParams
		if json.Unmarshal(msg.Params, &ev) != nil || ev.Kind != label || ev.Message == "" || ev.Peers == nil {
			t.Fatalf("invalid %s event: %s", label, msg.Params)
		}
	} else {
		var log logParams
		if json.Unmarshal(msg.Params, &log) != nil || log.Level != label || log.Message == "" {
			t.Fatalf("invalid %s log: %s", label, msg.Params)
		}
	}
}

func (p *testCore) mockParams(bind string) startParams {
	cfg, _ := json.Marshal(localConfig{MockLoopback: true, MockBindAddr: bind})
	return startParams{"mock-node", "unused", p.udp.LocalAddr().(*net.UDPAddr).AddrPort(), hex.EncodeToString(p.token[:]), 7733, cfg}
}

func (p *testCore) start(t *testing.T, bind string) {
	t.Helper()
	// Exercise an ID that would lose precision if decoded through float64.
	const id = "9223372036854775807"
	p.sendRPC(t, id, "start", p.mockParams(bind))
	p.reply(t, id, 0, &p.started)
	s := p.started
	if s.Driver != driver || s.Version != version || s.Capabilities != driverCapabilities ||
		!s.SelfUnderlayIP.IsLoopback() || !s.SidecarDataAddr.Addr().Is4() || !s.SidecarDataAddr.Addr().IsLoopback() ||
		s.SidecarDataAddr.Port() == 0 || s.ListenPort == 0 {
		t.Fatalf("bad start result: %+v", s)
	}
	p.notify(t, "event", "ready")
	p.notify(t, "event", "online")
	p.notify(t, "log", "info")
}

func (p *testCore) stop(t *testing.T) {
	t.Helper()
	p.sendRPC(t, "4", "stop", struct{}{})
	var result struct {
		OK bool `json:"ok"`
	}
	p.reply(t, "4", 0, &result)
	if !result.OK {
		t.Fatal("stop did not acknowledge success")
	}
	p.wait(t)
}

func (p *testCore) wait(t *testing.T) {
	t.Helper()
	cmd := p.process
	p.process = nil
	if err := cmd.Wait(); err != nil {
		t.Fatalf("sidecar did not exit cleanly: %v", err)
	}
}

func TestControlLifecycle(t *testing.T) {
	p := newTestCore(t, testToken)
	p.sendLine(t, []byte(`{not JSON`))
	p.reply(t, "null", -32700, nil)
	p.sendRPC(t, `"unknown"`, "unknown", struct{}{})
	p.reply(t, `"unknown"`, -32601, nil)
	p.sendRPC(t, "null", "status", struct{}{})
	p.reply(t, "null", -32000, nil)
	invalid := p.mockParams("")
	invalid.TokenHex = "ff"
	p.sendRPC(t, "1", "start", invalid)
	p.reply(t, "1", -32602, nil)
	p.sendRPC(t, "1", "start", p.mockParams("0.0.0.0:0"))
	p.reply(t, "1", -32000, nil)
	p.notify(t, "event", "error")
	p.start(t, "")
	p.sendRPC(t, "1", "start", p.mockParams(""))
	p.reply(t, "1", -32000, nil)
	p.sendRPC(t, `"status"`, "status", struct{}{})
	var status statusResult
	p.reply(t, `"status"`, 0, &status)
	if !status.Online || status.Detail != "mock_loopback" || status.Version != version ||
		status.SelfUnderlayIP != p.started.SelfUnderlayIP || status.SidecarDataAddr != p.started.SidecarDataAddr {
		t.Fatalf("bad status: %+v", status)
	}
	p.sendRPC(t, "3", "peers", struct{}{})
	var peers peersResult
	p.reply(t, "3", 0, &peers)
	if peers.Peers == nil || len(peers.Peers) != 0 {
		t.Fatalf("mock peers must be []: %#v", peers)
	}
	p.stop(t)
}

func TestControlEOF(t *testing.T) {
	p := newTestCore(t, testToken)
	p.start(t, "")
	_ = p.ctrl.Close()
	p.wait(t)
}

func TestControlLineLimit(t *testing.T) {
	for _, tt := range []struct {
		name string
		body []byte
		read bool
		end  error
	}{
		{"limit", append(bytes.Repeat([]byte{' '}, maxLine), '\n'), true, io.EOF},
		{"over limit", append(bytes.Repeat([]byte{' '}, maxLine+1), '\n'), false, nil},
		{"truncated", []byte(`{"jsonrpc":"2.0"}`), false, nil},
	} {
		t.Run(tt.name, func(t *testing.T) {
			lines, done := make(chan []byte, 1), make(chan error, 1)
			readControl(context.Background(), bytes.NewReader(tt.body), lines, done)
			if err := <-done; tt.end != nil && !errors.Is(err, tt.end) || tt.end == nil && (err == nil || errors.Is(err, io.EOF)) {
				t.Fatalf("unexpected reader result: %v", err)
			}
			if tt.read && len(lines) != 1 || !tt.read && len(lines) != 0 {
				t.Fatal("line delivery did not match expectation")
			}
		})
	}
}

func TestMockForwarding(t *testing.T) {
	for _, tt := range []struct{ name, bind string }{{"IPv4", "127.0.0.1:0"}, {"IPv6", "[::1]:0"}} {
		t.Run(tt.name, func(t *testing.T) {
			if tt.name == "IPv6" {
				pc, err := net.ListenUDP("udp6", &net.UDPAddr{IP: net.IPv6loopback})
				if err != nil {
					t.Skipf("IPv6 loopback unavailable: %v", err)
				}
				_ = pc.Close()
			}
			a := newTestCore(t, testToken)
			bToken := testToken
			bToken[0] = 0xff
			b := newTestCore(t, bToken)
			a.start(t, tt.bind)
			b.start(t, tt.bind)
			if a.started.SelfUnderlayIP.Is6() != (tt.name == "IPv6") || b.started.SelfUnderlayIP != a.started.SelfUnderlayIP {
				t.Fatal("sidecar did not bind the requested address family")
			}
			forward := func(sender, receiver *testCore, payload []byte, reject bool) {
				t.Helper()
				remote := netip.AddrPortFrom(receiver.started.SelfUnderlayIP, receiver.started.ListenPort)
				good := encodeIPC(nil, sender.token, ipcPacket{peer: remote, payload: payload})
				send := func(source *net.UDPConn, frame []byte) {
					t.Helper()
					if _, err := source.WriteToUDPAddrPort(frame, sender.started.SidecarDataAddr); err != nil {
						t.Fatal(err)
					}
				}
				if reject {
					// Compare the first packet received with the distinct valid
					// payload below, so leaked invalid packets cannot pass.
					badPayload := encodeIPC(nil, sender.token, ipcPacket{peer: remote, payload: []byte("must not forward")})
					send(sender.udp, changeByte(badPayload, 0, sender.token[0]^0xff))
					send(sender.udp, changeByte(badPayload, 17, 0x07))
					send(sender.udp, badPayload[:headerIPv4-1])
					send(sender.udp, append(badPayload, make([]byte, maxPayload)...))
					send(listenTestUDP(t), badPayload)
				}
				send(sender.udp, good)
				if err := receiver.udp.SetReadDeadline(time.Now().Add(3 * time.Second)); err != nil {
					t.Fatal(err)
				}
				var buf [2048]byte
				n, src, err := receiver.udp.ReadFromUDPAddrPort(buf[:])
				if err != nil {
					t.Fatal(err)
				}
				origin := netip.AddrPortFrom(sender.started.SelfUnderlayIP, sender.started.ListenPort)
				got, ok := decodeIPC(buf[:n], receiver.token)
				if src != receiver.started.SidecarDataAddr || !ok || got.peer != origin || got.flags != 0 || !bytes.Equal(got.payload, payload) {
					t.Fatalf("bad packet from %v: got %+v, payload length %d", src, got.peer, len(got.payload))
				}
				if reject {
					if err := receiver.udp.SetReadDeadline(time.Now().Add(50 * time.Millisecond)); err != nil {
						t.Fatal(err)
					}
					_, _, err := receiver.udp.ReadFromUDPAddrPort(buf[:])
					var timeout net.Error
					if !errors.As(err, &timeout) || !timeout.Timeout() {
						t.Fatalf("expected no extra packet after valid datagram, got %v", err)
					}
				}
			}
			forward(a, b, bytes.Repeat([]byte{0x15, 0xff, 0x00}, maxPayload/3), true)
			forward(b, a, nil, false)
			a.stop(t)
			b.stop(t)
		})
	}
}
