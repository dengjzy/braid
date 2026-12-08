//! Core-side protocol harness: real child processes, no Core implementation required.
#![cfg(unix)]

use braid_proto::{
    ipc::{IpcDatagram, MAX_IPC_PAYLOAD},
    rpc::{
        self, EventKind, Notification, NotificationMethod, PeersResult, Request, Response, RpcId,
        StartParams, StartResult, StatusResult, StopResult, MAX_NDJSON_LINE_LEN,
    },
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, BufReader, Write},
    net::{SocketAddr, UdpSocket},
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

const BIN: &str = match (
    option_env!("CARGO_BIN_EXE_braid-et"),
    option_env!("CARGO_BIN_EXE_braid-vnt"),
    option_env!("CARGO_BIN_EXE_braid-zt"),
) {
    (Some(bin), _, _) | (_, Some(bin), _) | (_, _, Some(bin)) => bin,
    _ => panic!("no sidecar binary"),
};
const TIMEOUT: Duration = Duration::from_secs(40);

struct Process(Child);

impl Process {
    fn wait(&mut self) {
        let until = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                return;
            }
            assert!(Instant::now() < until, "sidecar did not exit");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Core {
    _dir: tempfile::TempDir,
    control: BufReader<UnixStream>,
    child: Process,
    udp: UdpSocket,
    token: [u8; 16],
}

fn local_udp() -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket
}

impl Core {
    fn launch(token: [u8; 16]) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        std::fs::create_dir_all(&root).unwrap();
        let dir = tempfile::tempdir_in(root).unwrap();
        let path = dir.path().join("c.sock");
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let child = Process(
            Command::new(BIN)
                .arg("--control-sock")
                .arg(path)
                .spawn()
                .unwrap(),
        );
        let until = Instant::now() + Duration::from_secs(5);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock && Instant::now() < until => {
                    thread::sleep(Duration::from_millis(10))
                }
                Err(err) => panic!("accept: {err}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        Self {
            _dir: dir,
            child,
            control: BufReader::new(stream),
            udp: local_udp(),
            token,
        }
    }

    fn send(&mut self, request: Request) {
        self.control
            .get_mut()
            .write_all(&rpc::encode_ndjson(&request).unwrap())
            .unwrap();
    }

    fn line<T: DeserializeOwned>(&mut self) -> T {
        let mut line = vec![];
        self.control.read_until(b'\n', &mut line).unwrap();
        rpc::decode_ndjson(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
    }

    fn reply<T: DeserializeOwned>(&mut self, id: impl Into<RpcId>) -> Response<T> {
        let response: Response<T> = self.line();
        assert_eq!(response.id, id.into());
        response
    }

    fn params(&self, config: Value, port: u16) -> StartParams {
        StartParams {
            node_name: format!("node-{}", self.token[0]),
            state_dir: self._dir.path().join("state").display().to_string(),
            core_data_addr: self.udp.local_addr().unwrap(),
            ipc_token_hex: hex::encode(self.token),
            listen_port: port,
            driver_config: config.as_object().unwrap().clone(),
        }
    }

    fn start(&mut self, config: Value, port: u16) -> StartResult {
        self.send(Request::start(1, self.params(config, port)));
        let info: StartResult = self.reply(1).into_result().unwrap();
        assert_eq!(info.driver, crate_driver());
        assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(info.sidecar_data_addr.ip().to_string(), "127.0.0.1");
        assert!(
            info.capabilities.udp
                && info.capabilities.userspace_no_tun
                && !info.capabilities.tcp_fallback
        );
        let log: Notification = self.line();
        assert!(matches!(log.method, NotificationMethod::Log(_)));
        let event: Notification = self.line();
        assert!(matches!(event.method, NotificationMethod::Event(e) if e.kind == EventKind::Ready));
        info
    }

    fn stop(&mut self) {
        self.send(Request::stop("stop-id"));
        assert!(
            self.reply::<StopResult>("stop-id")
                .into_result()
                .unwrap()
                .ok
        );
        self.child.wait();
    }

    fn send_udp(&self, addr: SocketAddr, peer_addr: SocketAddr, payload: &[u8]) {
        self.udp
            .send_to(
                &IpcDatagram {
                    token: self.token,
                    flags: 0,
                    peer_addr,
                    payload: payload.to_vec(),
                }
                .encode()
                .unwrap(),
                addr,
            )
            .unwrap();
    }

    fn recv_udp(&self, from: SocketAddr, peer: SocketAddr, payload: &[u8]) {
        let mut bytes = [0; 2048];
        let (n, addr) = self.udp.recv_from(&mut bytes).unwrap();
        assert_eq!(addr, from);
        assert_eq!(
            IpcDatagram::decode_with_token(&bytes[..n], &self.token).unwrap(),
            IpcDatagram {
                token: self.token,
                flags: 0,
                peer_addr: peer,
                payload: payload.to_vec(),
            }
        );
    }
}

fn crate_driver() -> &'static str {
    match env!("CARGO_PKG_NAME") {
        "braid-et" => "easytier",
        "braid-vnt" => "vnt",
        "braid-zt" => "zerotier",
        _ => unreachable!(),
    }
}

fn endpoint(info: &StartResult) -> SocketAddr {
    SocketAddr::new(info.self_underlay_ip, info.listen_port)
}

fn mock() -> Value {
    json!({"mock_loopback": true, "mock_bind_addr": "127.0.0.1:0"})
}

#[test]
fn self_test_does_not_connect_to_control_socket() {
    let output = Command::new(BIN)
        .args(["--control-sock", "/nonexistent/braid.sock", "--self-test"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("loopback IPC OK"));
}

#[test]
fn mock_two_processes_preserve_udp_endpoints_and_opaque_payloads() {
    let mut a = Core::launch([0x12; 16]);
    let mut b = Core::launch([0x34; 16]);
    a.send(Request::status(0));
    assert!(!a.reply::<StatusResult>(0).into_result().unwrap().online);
    let ai = a.start(mock(), 7733);
    let bi = b.start(mock(), 7733);
    a.send(Request::status(2));
    let status: StatusResult = a.reply(2).into_result().unwrap();
    assert!(status.online);
    assert_eq!(status.self_underlay_ip, ai.self_underlay_ip);
    assert_eq!(status.sidecar_data_addr, ai.sidecar_data_addr);
    a.send(Request::peers(3));
    assert!(a
        .reply::<PeersResult>(3)
        .into_result()
        .unwrap()
        .peers
        .is_empty());
    a.send(Request::start(4, a.params(mock(), 0)));
    assert_eq!(
        a.reply::<StartResult>(4).into_result().unwrap_err().code,
        -32000
    );
    a.send_udp(
        ai.sidecar_data_addr,
        endpoint(&bi),
        &[0xbd; MAX_IPC_PAYLOAD],
    );
    b.recv_udp(
        bi.sidecar_data_addr,
        endpoint(&ai),
        &[0xbd; MAX_IPC_PAYLOAD],
    );
    b.send_udp(bi.sidecar_data_addr, endpoint(&ai), &[]);
    a.recv_udp(ai.sidecar_data_addr, endpoint(&bi), &[]);
    a.stop();
    b.stop();
    // Stop does not leave either UDP port bound.
    UdpSocket::bind(ai.sidecar_data_addr).unwrap();
    UdpSocket::bind(endpoint(&ai)).unwrap();
}

#[test]
fn mock_carries_ipv6_underlay_addresses_over_ipv4_ipc() {
    let mut a = Core::launch([7; 16]);
    let mut b = Core::launch([9; 16]);
    let config = json!({"mock_loopback": true, "mock_bind_addr": "[::1]:0"});
    let ai = a.start(config.clone(), 0);
    let bi = b.start(config, 0);
    assert!(ai.self_underlay_ip.is_ipv6() && bi.self_underlay_ip.is_ipv6());
    a.send_udp(ai.sidecar_data_addr, endpoint(&bi), b"ipv6");
    b.recv_udp(bi.sidecar_data_addr, endpoint(&ai), b"ipv6");
    a.stop();
    b.stop();
}

#[test]
fn rejects_wrong_token_source_bad_framing_and_oversized_datagrams() {
    let mut core = Core::launch([3; 16]);
    let info = core.start(mock(), 0);
    let peer = local_udp();
    let peer_addr = peer.local_addr().unwrap();
    let bytes = IpcDatagram {
        token: core.token,
        flags: 0,
        peer_addr,
        payload: b"valid".to_vec(),
    }
    .encode()
    .unwrap();
    let mut wrong_token = bytes.clone();
    wrong_token[0] ^= 1;
    let mut bad_family = bytes.clone();
    bad_family[17] = 5;
    let mut bad_flags = bytes.clone();
    bad_flags[16] = 0x80;
    let mut too_long = bytes.clone();
    too_long.resize(24 + MAX_IPC_PAYLOAD + 1, 0);
    for bogus in [
        &wrong_token[..],
        &bad_family,
        &bad_flags,
        &too_long,
        &bytes[..23],
    ] {
        core.udp.send_to(bogus, info.sidecar_data_addr).unwrap();
    }
    peer.send_to(&bytes, info.sidecar_data_addr).unwrap(); // good token, wrong sender
    core.send_udp(info.sidecar_data_addr, peer_addr, b"sentinel");
    let mut out = [0; 2048];
    let (n, from) = peer.recv_from(&mut out).unwrap();
    assert_eq!(from, endpoint(&info));
    assert_eq!(&out[..n], b"sentinel");
    peer.send_to(&[7; MAX_IPC_PAYLOAD + 1], endpoint(&info))
        .unwrap();
    peer.send_to(b"return sentinel", endpoint(&info)).unwrap();
    core.recv_udp(info.sidecar_data_addr, peer_addr, b"return sentinel");
    core.stop();
}

#[test]
fn ndjson_recovers_from_bad_requests_and_bounds_lines() {
    let mut core = Core::launch([1; 16]);
    for (line, id, code) in [
        (&b"{!}\n"[..], RpcId::Null, -32700),
        (
            b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"unknown\",\"params\":{}}\n",
            42.into(),
            -32601,
        ),
        (
            b"{\"jsonrpc\":\"2.0\",\"id\":\"bad\",\"method\":\"start\",\"params\":{}}\n",
            "bad".into(),
            -32602,
        ),
    ] {
        core.control.get_mut().write_all(line).unwrap();
        assert_eq!(
            core.reply::<Value>(id).into_result().unwrap_err().code,
            code
        );
    }
    core.send(Request::start(
        8,
        core.params(
            json!({"mock_loopback": true, "mock_bind_addr": "0.0.0.0:0"}),
            0,
        ),
    ));
    assert_eq!(
        core.reply::<Value>(8).into_result().unwrap_err().code,
        -32000
    );
    core.control
        .get_mut()
        .write_all(&vec![b' '; MAX_NDJSON_LINE_LEN + 1])
        .unwrap();
    assert_eq!(
        core.reply::<Value>(RpcId::Null)
            .into_result()
            .unwrap_err()
            .code,
        -32700
    );
    core.child.wait();
}

#[test]
fn closing_control_stream_terminates_sidecar() {
    let mut core = Core::launch([1; 16]);
    let info = core.start(mock(), 0);
    core.control
        .get_ref()
        .shutdown(std::net::Shutdown::Both)
        .unwrap();
    core.child.wait();
    UdpSocket::bind(endpoint(&info)).unwrap();
}

#[cfg(feature = "embed")]
fn exchange(a: &Core, ai: &StartResult, b: &Core, bi: &StartResult, payload: &[u8]) {
    let mut buf = [0; 2048];
    b.udp
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        a.send_udp(ai.sidecar_data_addr, endpoint(bi), payload);
        match b.udp.recv_from(&mut buf) {
            Ok((n, from)) => {
                assert_eq!(from, bi.sidecar_data_addr);
                let frame = IpcDatagram::decode_with_token(&buf[..n], &b.token).unwrap();
                assert_eq!(frame.peer_addr, endpoint(ai));
                assert_eq!(frame.payload, payload);
                return;
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) && Instant::now() < until => {}
            Err(err) => panic!("{} to {}: {err}", endpoint(ai), endpoint(bi)),
        }
    }
}

#[cfg(feature = "embed")]
#[test]
#[ignore = "requires BRAID_TEST_VNTS_BIN pointing at a local vnts v1.2.12 binary"]
fn legacy_vnt_two_real_instances_exchange_udp_without_tun() {
    let server_bin = std::fs::canonicalize(
        std::env::var_os("BRAID_TEST_VNTS_BIN").expect("set BRAID_TEST_VNTS_BIN"),
    )
    .unwrap();
    let reserved = local_udp();
    let server_addr = reserved.local_addr().unwrap();
    drop(reserved);
    let mut a = Core::launch([17; 16]);
    let mut b = Core::launch([18; 16]);
    let mut relay = Process(
        Command::new(server_bin)
            .args([
                "--port",
                &server_addr.port().to_string(),
                "--gateway",
                "10.175.0.1",
                "--netmask",
                "255.255.255.0",
                "--log-path",
                "/dev/null",
            ])
            .env("HOME", a._dir.path())
            .current_dir(a._dir.path())
            .spawn()
            .unwrap(),
    );
    thread::sleep(Duration::from_secs(1));
    assert!(
        relay.0.try_wait().unwrap().is_none(),
        "vnts exited before registration"
    );
    let ai = a.start(
        json!({"server": server_addr, "token": "local-test-only", "device_id": "sidecar-a",
        "ip": "10.175.0.2", "password": "local-test-password"}),
        7733,
    );
    let bi = b.start(
        json!({"server": server_addr, "token": "local-test-only", "device_id": "sidecar-b",
        "ip": "10.175.0.3", "password": "local-test-password"}),
        7734,
    );
    exchange(&a, &ai, &b, &bi, &[0xae; 1232]);
    exchange(&b, &bi, &a, &ai, b"reverse independent datagram");
    a.stop();
    b.stop();
}
