#![cfg(all(unix, not(feature = "single-process")))]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, UdpSocket};
use std::os::unix::{fs::PermissionsExt, net::UnixStream};
use std::path::PathBuf;
use std::time::Duration;

use braid_core::transport::{SidecarOptions, SidecarSupervisor};
use braid_proto::ipc::{IpcDatagram, FLAG_RELAY_PATH, IPC_TOKEN_LEN};
use braid_proto::rpc::{
    decode_ndjson, encode_ndjson, DriverCapabilities, EventKind, EventNotification,
    LogNotification, Notification, NotificationMethod, PathKind, PeerEndpoint, PeersResult,
    Request, RequestMethod, Response, StartResult, StatusResult, StopResult,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::time::{sleep, timeout};

const DEADLINE: Duration = Duration::from_secs(5);
const CHILD_SOCKET: &str = "BRAID_TEST_SIDECAR_CONTROL_SOCKET";

#[tokio::test]
async fn sidecar_bridges_control_and_udp_and_stops_gracefully() {
    let fixture = Fixture::new();
    let mut options = fixture.options();
    options
        .driver_config
        .insert("exchange_udp".into(), json!(true));
    let supervisor = SidecarSupervisor::spawn(options).await.unwrap();
    let ready = timeout(DEADLINE, supervisor.recv_notification())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ready.method,
        NotificationMethod::Event(event) if event.kind == EventKind::Ready
    ));
    wait_until(|| supervisor.snapshot().start.is_some()).await;
    let start = supervisor.snapshot().start.unwrap();
    assert_eq!(start.driver, "test");
    assert_eq!(start.listen_port, 7733);
    assert!(start.capabilities.userspace_no_tun);

    let status = supervisor.status().await.unwrap();
    assert!(status.online);
    assert_eq!(status.version, "test-version");
    assert_eq!(status.sidecar_data_addr, start.sidecar_data_addr);
    let log = timeout(DEADLINE, supervisor.recv_notification())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        log.method,
        NotificationMethod::Log(log) if log.message == "mock status requested"
    ));
    let peers = supervisor.peers().await.unwrap().peers;
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].hostname, "nas");
    let peer = (peers[0].underlay_ip, peers[0].port).into();

    assert_eq!(supervisor.send_to(b"outbound", peer, 0).await.unwrap(), 8);
    let reply = timeout(DEADLINE, supervisor.recv()).await.unwrap().unwrap();
    assert_eq!(reply.peer_addr, peer);
    assert_eq!(reply.flags, FLAG_RELAY_PATH);
    assert_eq!(reply.payload, b"inbound");
    assert!(timeout(Duration::from_millis(100), supervisor.recv())
        .await
        .is_err());

    supervisor.stop().await.unwrap();
    assert!(supervisor.snapshot().pid.is_none());
    assert!(fixture.state.join("stopped").is_file());
    assert_eq!(fs::read_dir(&fixture.sockets).unwrap().count(), 0);
}

#[tokio::test]
async fn sidecar_restarts_after_crash_and_drop_stops_replacement() {
    let fixture = Fixture::new();
    let mut options = fixture.options();
    options
        .driver_config
        .insert("crash_once".into(), json!(true));
    let supervisor = SidecarSupervisor::spawn(options).await.unwrap();
    wait_until(|| supervisor.snapshot().start.is_some()).await;
    let first_pid = supervisor.snapshot().pid.unwrap();
    assert!(supervisor.status().await.is_err());
    let event = timeout(DEADLINE, async {
        loop {
            if let NotificationMethod::Event(event) =
                supervisor.recv_notification().await.unwrap().method
            {
                if event.kind == EventKind::Offline {
                    break event;
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(event.peers.is_empty());
    wait_until(|| {
        let snapshot = supervisor.snapshot();
        snapshot.restart_count == 1 && snapshot.start.is_some()
    })
    .await;
    assert_ne!(supervisor.snapshot().pid, Some(first_pid));
    assert!(supervisor.status().await.unwrap().online);
    drop(supervisor);
    wait_until(|| {
        fixture.state.join("stopped").is_file()
            && fs::read_dir(&fixture.sockets).unwrap().count() == 0
    })
    .await;
}

#[tokio::test]
async fn sidecar_rejects_a_hash_mismatch_before_executing() {
    let fixture = Fixture::new();
    let mut options = fixture.options();
    options.sha256 = Some("00".repeat(32));
    let supervisor = SidecarSupervisor::spawn(options).await.unwrap();
    wait_until(|| supervisor.snapshot().last_error.is_some()).await;
    let snapshot = supervisor.snapshot();
    assert!(snapshot.pid.is_none());
    assert!(snapshot.last_error.unwrap().contains("SHA-256 mismatch"));
    assert!(!fixture.state.join("started").exists());
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn stop_during_startup_releases_child_and_control_socket() {
    let fixture = Fixture::new();
    let mut options = fixture.options();
    options
        .driver_config
        .insert("stall_start".into(), json!(true));
    let supervisor = SidecarSupervisor::spawn(options).await.unwrap();
    wait_until(|| fixture.state.join("started").is_file()).await;
    let starting = supervisor.snapshot();
    let pid = starting.pid.unwrap();
    assert!(starting.start.is_none());

    timeout(DEADLINE, supervisor.stop()).await.unwrap().unwrap();
    assert!(supervisor.snapshot().pid.is_none());
    assert_eq!(fs::read_dir(&fixture.sockets).unwrap().count(), 0);
    if cfg!(target_os = "linux") {
        assert!(!PathBuf::from(format!("/proc/{pid}")).exists());
    }
}

async fn wait_until(condition: impl Fn() -> bool) {
    timeout(DEADLINE, async {
        while !condition() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("sidecar did not reach the expected state");
}

struct Fixture {
    _root: TempDir,
    sockets: PathBuf,
    state: PathBuf,
    script: PathBuf,
    sha256: String,
}

impl Fixture {
    fn new() -> Self {
        // Darwin's Unix socket paths are limited to 104 bytes.
        let root = tempfile::tempdir().unwrap();
        let sockets = root.path().join("sock");
        let state = root.path().join("state");
        let script = root.path().join("sidecar");
        let harness = std::env::current_exe().unwrap();
        let quoted = harness.to_str().unwrap().replace('\'', "'\\''");
        let source = format!(
            "#!/bin/sh\n[ \"$1\" = --control-sock ] || exit 2\n{CHILD_SOCKET}=\"$2\" exec '{quoted}' --exact mock_sidecar_process\n"
        );
        fs::write(&script, &source).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let sha256 = hex::encode(Sha256::digest(source));
        Self {
            _root: root,
            sockets,
            state,
            script,
            sha256,
        }
    }

    fn options(&self) -> SidecarOptions {
        SidecarOptions {
            binary: self.script.clone(),
            sha256: Some(self.sha256.clone()),
            socket_dir: self.sockets.clone(),
            node_name: "laptop".into(),
            state_dir: self.state.clone(),
            listen_port: 7733,
            driver_config: Default::default(),
            env: Default::default(),
        }
    }
}

// The shell wrapper executes this test in the supervised child process.
#[test]
fn mock_sidecar_process() {
    let Some(path) = std::env::var_os(CHILD_SOCKET).map(PathBuf::from) else {
        return;
    };
    let metadata = fs::metadata(path.parent().unwrap()).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    let mut socket = UnixStream::connect(path).unwrap();
    socket.set_read_timeout(Some(DEADLINE)).unwrap();
    let mut reader = BufReader::new(socket.try_clone().unwrap());
    let request = read_request(&mut reader);
    let RequestMethod::Start(params) = request.method else {
        panic!("the first request must be start");
    };
    assert_eq!(params.node_name, "laptop");
    assert_eq!(params.listen_port, 7733);
    assert_eq!(params.core_data_addr.ip(), Ipv4Addr::LOCALHOST);
    assert_ne!(params.core_data_addr.port(), 0);
    let token: [u8; IPC_TOKEN_LEN] = hex::decode(params.ipc_token_hex)
        .unwrap()
        .try_into()
        .unwrap();
    let state = PathBuf::from(params.state_dir);
    assert_eq!(
        fs::metadata(&state).unwrap().permissions().mode() & 0o777,
        0o700
    );
    fs::write(state.join("started"), b"start").unwrap();
    if params.driver_config.get("stall_start") == Some(&json!(true)) {
        loop {
            std::thread::park();
        }
    }
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    udp.set_read_timeout(Some(DEADLINE)).unwrap();
    udp.connect(params.core_data_addr).unwrap();
    let data_addr = udp.local_addr().unwrap();
    let self_ip = Ipv4Addr::LOCALHOST.into();
    let peer = PeerEndpoint {
        underlay_ip: "192.0.2.10".parse().unwrap(),
        port: 7733,
        hostname: "nas".into(),
        online: true,
        path: PathKind::Relay,
        rtt_ms: Some(25.0),
    };
    write_message(
        &mut socket,
        &Notification::event(EventNotification {
            kind: EventKind::Ready,
            message: "mock ready".into(),
            peers: vec![peer.clone()],
        }),
    );
    write_message(
        &mut socket,
        &Response::success(
            request.id,
            StartResult {
                driver: "test".into(),
                version: "test-version".into(),
                sidecar_data_addr: data_addr,
                self_underlay_ip: self_ip,
                listen_port: params.listen_port,
                capabilities: DriverCapabilities {
                    udp: true,
                    tcp_fallback: false,
                    userspace_no_tun: true,
                },
            },
        ),
    );

    loop {
        let request = read_request(&mut reader);
        match request.method {
            RequestMethod::Status(_) => {
                let crash = state.join("crashed");
                if params.driver_config.get("crash_once") == Some(&json!(true)) && !crash.exists() {
                    fs::write(crash, b"crashed").unwrap();
                    std::process::exit(23);
                }
                write_message(
                    &mut socket,
                    &Notification::log(LogNotification {
                        level: "info".into(),
                        message: "mock status requested".into(),
                    }),
                );
                write_message(
                    &mut socket,
                    &Response::success(
                        request.id,
                        StatusResult {
                            online: true,
                            self_underlay_ip: self_ip,
                            sidecar_data_addr: data_addr,
                            version: "test-version".into(),
                            detail: "mock connected".into(),
                            key_expiry: None,
                        },
                    ),
                );
            }
            RequestMethod::Peers(_) => {
                write_message(
                    &mut socket,
                    &Response::success(
                        request.id,
                        PeersResult {
                            peers: vec![peer.clone()],
                        },
                    ),
                );
                if params.driver_config.get("exchange_udp") == Some(&json!(true)) {
                    exchange_udp(&udp, &peer, token);
                }
            }
            RequestMethod::Stop(_) => {
                write_message(
                    &mut socket,
                    &Response::success(request.id, StopResult { ok: true }),
                );
                fs::write(state.join("stopped"), b"stop").unwrap();
                return;
            }
            RequestMethod::Start(_) => panic!("duplicate start"),
        }
    }
}

fn read_request(reader: &mut impl BufRead) -> Request {
    let mut line = Vec::new();
    assert_ne!(reader.read_until(b'\n', &mut line).unwrap(), 0);
    decode_ndjson(&line).unwrap()
}

fn write_message(writer: &mut impl Write, message: &impl serde::Serialize) {
    writer.write_all(&encode_ndjson(message).unwrap()).unwrap();
}

fn exchange_udp(udp: &UdpSocket, peer: &PeerEndpoint, token: [u8; IPC_TOKEN_LEN]) {
    let mut buffer = [0; 2048];
    let len = udp.recv(&mut buffer).unwrap();
    let received = IpcDatagram::decode_with_token(&buffer[..len], &token).unwrap();
    assert_eq!(received.peer_addr, (peer.underlay_ip, peer.port).into());
    assert_eq!(received.flags, 0);
    assert_eq!(received.payload, b"outbound");

    let mut bad_token = token;
    bad_token[0] ^= 1;
    let mut reply = IpcDatagram {
        token: bad_token,
        peer_addr: received.peer_addr,
        flags: FLAG_RELAY_PATH,
        payload: b"invalid token".to_vec(),
    };
    udp.send(&reply.encode().unwrap()).unwrap();
    reply.token = token;
    reply.payload = b"inbound".to_vec();
    udp.send(&reply.encode().unwrap()).unwrap();
}
