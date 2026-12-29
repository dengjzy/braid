//! Exercise the real CLI against a single fake status reply, without making network requests.
#![cfg(unix)]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::Command;

const KEYS: [&str; 8] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

#[test]
fn via_child_probe() {
    if std::env::var_os("BRAID_VIA_TEST_CHILD").is_none() {
        return;
    }
    for key in &KEYS[..4] {
        assert_eq!(std::env::var(key).unwrap(), "http://127.0.0.1:48319");
    }
    for key in &KEYS[4..6] {
        assert_eq!(std::env::var(key).unwrap(), "socks5h://127.0.0.1:48319");
    }
    for key in &KEYS[6..] {
        assert!(std::env::var_os(key).is_none());
    }
    std::process::exit(37);
}

#[test]
fn via_passes_program_arguments_and_overrides_only_child_proxy_settings() {
    let path = std::env::temp_dir().join(format!("braid-via-{}.sock", std::process::id()));
    let listener = UnixListener::bind(&path).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["method"], "status");
        let reply = json!({"jsonrpc":"2.0", "id":request["id"], "result":{
            "node":"client", "overlay_ip":"10.173.0.2",
            "exit_node":{"mode":"proxy", "use_node":"gateway", "proxy_active":true,
                "os_route_active":false, "local_proxy_listen":"127.0.0.1:7736",
                "local_proxy_bound":"127.0.0.1:48319"},
            "peers":{"gateway":{"ip":"10.173.0.3", "can_exit":true, "session_ids":[1,2],
                "links":[{"id":"direct", "state":"up", "mode":"active_probe",
                    "primary":true, "backup":false, "loss_rate":0.0, "jitter_ms":0.0,
                    "relay":false, "tcp":false}]}}
        }});
        writeln!(stream, "{reply}").unwrap();
    });
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_braid"));
    cmd.args(["via", "--admin-sock"])
        .arg(&path)
        .arg("--")
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "via_child_probe"])
        .env("BRAID_VIA_TEST_CHILD", "1");
    for key in KEYS {
        cmd.env(key, "*");
    }
    let output = cmd.output().unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(output.status.code(), Some(37), "{output:?}");
    server.join().unwrap();
}

#[test]
fn via_requires_delimiter_and_a_program() {
    for args in [&["via", "--"][..], &["via", "program"][..]] {
        let output = Command::new(env!("CARGO_BIN_EXE_braid"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
    }
}
