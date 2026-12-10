use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use braid_core::config::DriverKind;
use braid_core::transport::{SidecarOptions, SidecarSupervisor};
use braid_proto::ipc::{IpcDatagram, IPC_TOKEN_LEN, MAX_IPC_PAYLOAD};
use braid_proto::rpc::{
    decode_ndjson, encode_ndjson, DriverCapabilities, Notification, PeersResult, Request, Response,
    StartParams, StartResult, StatusResult, StopResult,
};
use serde::de::DeserializeOwned;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UdpSocket, UnixListener, UnixStream};
use tokio::process::Command;
use tokio::time::{sleep, timeout};

const DEADLINE: Duration = Duration::from_secs(10);

pub(super) fn mock_sidecar_tempdir() -> TempDir {
    // Keep the control socket path below Darwin's Unix socket path limit.
    tempfile::tempdir_in("/tmp").unwrap()
}

pub(super) fn mock_sidecar_options(
    driver: DriverKind,
    root: &Path,
    node_name: &str,
    bind_addr: SocketAddr,
) -> SidecarOptions {
    let name = driver.binary_name();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("braid-core must be under the workspace crates directory");
    let module = repo.join("sidecars").join(name);
    let binary = module.join("bin").join(name);
    assert!(
        binary.is_file(),
        "missing Go sidecar {}. Build it with `cd {:?} && mkdir -p bin && go build -o bin/{name} .`",
        binary.display(),
        module
    );
    SidecarOptions {
        binary,
        sha256: None,
        socket_dir: root.join("sock"),
        node_name: node_name.into(),
        state_dir: root.join(node_name).join(driver.as_str()),
        listen_port: bind_addr.port(),
        driver_config: [
            ("mock_loopback".into(), json!(true)),
            ("mock_bind_addr".into(), json!(bind_addr)),
        ]
        .into_iter()
        .collect(),
        env: Default::default(),
    }
}

pub(super) async fn verify_rpc_and_udp_ipc_interop() {
    for driver in [DriverKind::Tailscale, DriverKind::Netbird] {
        for ip in [
            IpAddr::from(Ipv4Addr::LOCALHOST),
            IpAddr::from(Ipv6Addr::LOCALHOST),
        ] {
            let root = mock_sidecar_tempdir();
            let bind = SocketAddr::new(ip, 0);
            let first =
                SidecarSupervisor::spawn(mock_sidecar_options(driver, root.path(), "first", bind))
                    .await
                    .unwrap();
            let second =
                SidecarSupervisor::spawn(mock_sidecar_options(driver, root.path(), "second", bind))
                    .await
                    .unwrap();
            let (first_addr, second_addr) = tokio::join!(
                check_start_and_rpc(&first, driver, ip),
                check_start_and_rpc(&second, driver, ip),
            );
            assert_ne!(first_addr, second_addr);
            assert_ne!(first.snapshot().pid, second.snapshot().pid);

            for (sender, sender_addr, receiver, receiver_addr, payload) in [
                (
                    &first,
                    first_addr,
                    &second,
                    second_addr,
                    vec![0xe5; MAX_IPC_PAYLOAD],
                ),
                (
                    &second,
                    second_addr,
                    &first,
                    first_addr,
                    b"reverse\x00\xff".to_vec(),
                ),
            ] {
                assert_eq!(
                    sender.send_to(&payload, receiver_addr, 0).await.unwrap(),
                    payload.len(),
                );
                let received = receive(receiver).await;
                assert_eq!(received.peer_addr, sender_addr);
                assert_eq!(received.flags, 0);
                assert_eq!(received.payload, payload);
            }

            assert_invalid_token_dropped(root.path(), driver, bind, &second, second_addr).await;

            // The supervisor requires a stop acknowledgement and a zero exit code.
            let (first_stop, second_stop) = tokio::join!(first.stop(), second.stop());
            first_stop.unwrap();
            second_stop.unwrap();
            assert!(first.snapshot().pid.is_none());
            assert!(second.snapshot().pid.is_none());
        }
    }
}

async fn check_start_and_rpc(
    supervisor: &SidecarSupervisor,
    driver: DriverKind,
    ip: IpAddr,
) -> SocketAddr {
    let start: StartResult = timeout(DEADLINE, async {
        loop {
            let snapshot = supervisor.snapshot();
            assert!(
                snapshot.last_error.is_none(),
                "{driver} start failed: {snapshot:?}"
            );
            if let Some(start) = snapshot.start {
                assert!(snapshot.pid.is_some());
                break start;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{driver} did not start on {ip}"));
    let core_addr = supervisor.local_addr().unwrap();
    assert_eq!(core_addr.ip(), Ipv4Addr::LOCALHOST);
    assert_eq!(start.driver, driver.as_str());
    assert!(!start.version.is_empty());
    assert_eq!(start.sidecar_data_addr.ip(), Ipv4Addr::LOCALHOST);
    assert_ne!(start.sidecar_data_addr.port(), 0);
    assert_ne!(start.sidecar_data_addr, core_addr);
    assert_eq!(start.self_underlay_ip, ip);
    assert_ne!(start.listen_port, 0);
    assert_eq!(
        start.capabilities,
        DriverCapabilities {
            udp: true,
            tcp_fallback: false,
            userspace_no_tun: true,
        }
    );

    let status: StatusResult = supervisor.status().await.unwrap();
    assert_eq!(
        status,
        StatusResult {
            online: true,
            self_underlay_ip: start.self_underlay_ip,
            sidecar_data_addr: start.sidecar_data_addr,
            version: start.version,
            detail: "mock_loopback".into(),
            key_expiry: None,
        }
    );
    let peers: PeersResult = supervisor.peers().await.unwrap();
    assert!(peers.peers.is_empty(), "mock mode has no discovery peers");
    SocketAddr::new(start.self_underlay_ip, start.listen_port)
}

async fn receive(supervisor: &SidecarSupervisor) -> IpcDatagram {
    timeout(DEADLINE, supervisor.recv())
        .await
        .expect("sidecar did not forward a UDP payload")
        .unwrap()
}

async fn assert_invalid_token_dropped(
    root: &Path,
    driver: DriverKind,
    bind: SocketAddr,
    receiver: &SidecarSupervisor,
    receiver_addr: SocketAddr,
) {
    // Control this core socket so both packets pass Go's UDP source check.
    let options = mock_sidecar_options(driver, root, "token-test", bind);
    let control_path = root.join("token-test.sock");
    let listener = UnixListener::bind(&control_path).unwrap();
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut child = Command::new(options.binary)
        .arg("--control-sock")
        .arg(control_path)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (connection, _) = timeout(DEADLINE, listener.accept())
        .await
        .expect("Go sidecar did not connect to the token test control socket")
        .unwrap();
    let mut control = BufReader::new(connection);
    let token = [0x35; IPC_TOKEN_LEN];
    let start: StartResult = rpc(
        &mut control,
        Request::start(
            1,
            StartParams {
                node_name: options.node_name,
                state_dir: options.state_dir.to_str().unwrap().into(),
                core_data_addr: udp.local_addr().unwrap(),
                ipc_token_hex: hex::encode(token),
                listen_port: options.listen_port,
                driver_config: options.driver_config,
            },
        ),
    )
    .await;

    let mut bad_token = token;
    bad_token[0] ^= 1;
    let accepted = b"valid token";
    for (token, payload) in [(bad_token, b"invalid token".as_slice()), (token, accepted)] {
        let bytes = IpcDatagram {
            token,
            flags: 0,
            peer_addr: receiver_addr,
            payload: payload.to_vec(),
        }
        .encode()
        .unwrap();
        udp.send_to(&bytes, start.sidecar_data_addr).await.unwrap();
    }
    let received = receive(receiver).await;
    assert_eq!(
        received.peer_addr,
        SocketAddr::new(start.self_underlay_ip, start.listen_port)
    );
    assert_eq!(received.payload, accepted);
    assert!(
        timeout(Duration::from_millis(100), receiver.recv())
            .await
            .is_err(),
        "{driver} forwarded an extra datagram after invalid-token input"
    );

    let stop: StopResult = rpc(&mut control, Request::stop(2)).await;
    assert!(stop.ok);
    assert_eq!(
        timeout(DEADLINE, child.wait())
            .await
            .unwrap()
            .unwrap()
            .code(),
        Some(0)
    );
}

async fn rpc<T: DeserializeOwned>(control: &mut BufReader<UnixStream>, request: Request) -> T {
    timeout(DEADLINE, async {
        control
            .get_mut()
            .write_all(&encode_ndjson(&request).unwrap())
            .await
            .unwrap();
        let mut line = Vec::new();
        loop {
            assert_ne!(control.read_until(b'\n', &mut line).await.unwrap(), 0);
            if let Ok(response) = decode_ndjson::<Response<T>>(&line) {
                assert_eq!(response.id, request.id);
                return response.into_result().unwrap();
            }
            decode_ndjson::<Notification>(&line).unwrap();
            line.clear();
        }
    })
    .await
    .expect("Go sidecar RPC timed out")
}
