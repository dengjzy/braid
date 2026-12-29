//! Real native views and byte-level HTTP contract, all on disposable fixtures.
use super::{
    api::{Client, Report, Status},
    model::{State, Tab},
    view,
};
use rune::{Env, Runtime};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    time::Duration,
};

fn fixture() -> Status {
    serde_json::from_str(
        r#"{
      "node":"local","overlay_ip":"10.4.3.1","exit_node":{"tun_name":"lab0"},
      "peers":{
        "one":{"ip":"10.4.3.2","session_ids":[1,2],"links":[
          {"state":"up","primary":true,"rtt_ms":0,"loss_rate":0.2,"id":"direct/a"},
          {"state":"down","id":"direct/b"},
          {"state":"up","backup":true,"id":"vnt/a"},
          {"state":"asleep","id":"zerotier/c"}]},
        "two":{"ip":"10.4.3.3","links":[{"state":"up","primary":true,"id":"direct/c"}]}
      }
    }"#,
    )
    .unwrap()
}

#[test]
fn only_current_encrypted_primary_is_reachable() {
    let st = fixture();
    let p = &st.peers["one"];
    assert!(p.reachable());
    assert_eq!(p.primary().unwrap().rtt(), "0.0 ms");
    assert_eq!(p.primary().unwrap().loss(), "20.0%");
    assert_eq!(p.backup().unwrap().id, "vnt/a");
    assert!(!st.peers["two"].reachable());
    assert!(p.links[3].asleep());
}

#[test]
fn native_view_handles_real_names_tabs_and_multiple_addresses() {
    let mut rt = Runtime::new(
        State::from_status(Client(0), Ok(fixture())),
        view::view,
        (1180., 780.),
        Env::new(false, 1.),
    );
    rt.frame(0.);
    assert!(rt.find("peer-one").is_some());
    assert!(rt.find("peer-two").is_some());
    assert!(rt.find("link-direct/a").is_some() && rt.find("link-direct/b").is_some());
    rt.click("diagnostics");
    assert!(rt.state.panel == Tab::Diagnostics);
    rt.click("events");
    assert!(rt.state.panel == Tab::Events);
    rt.click("peer-two");
    assert_eq!(rt.state.selected, "two");
    assert!(rt.find("primary").is_none());
    assert!(rt.find("link-direct/c").is_some());
}

#[test]
fn disconnected_has_neither_cached_rows_nor_probe() {
    let mut rt = Runtime::new(
        State::from_status(Client(0), Err("unavailable")),
        view::view,
        (430., 760.),
        Env::new(false, 1.),
    );
    rt.frame(0.);
    assert!(rt.find("devices").is_none() && rt.find("probe").is_none());
}

#[test]
fn missing_skipped_and_timed_out_are_distinct() {
    let r: Report = serde_json::from_str(
        r#"{"peer":"one","rounds":[
        {"links":{"direct/a":0,"direct/b":null},"fused_ms":0},
        {"links":{"direct/b":null},"skipped":{"direct/b":"sleeping","fused":"no_session"}},
        {"links":{"direct/a":null},"fused_ms":null}
    ]}"#,
    )
    .unwrap();
    assert_eq!(r.summary("direct/a"), "1 / 2");
    assert_eq!(r.summary("direct/b"), "0/1 · 跳过 1");
    assert_eq!(r.summary("direct/c"), "无数据");
    assert_eq!(r.summary("fused"), "1/2 · 跳过 1");
}

fn serve(
    reply: &'static str,
    check: impl FnOnce(String, String) + Send + 'static,
) -> (Client, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(&socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut headers).unwrap() > 0);
        }
        assert!(headers.contains(&format!("Host: {address}\r\n")));
        assert!(headers.contains(&format!("Origin: http://{address}\r\n")));
        assert!(headers.contains("Content-Type: application/json\r\n"));
        let length: usize = headers
            .lines()
            .find_map(|line| line.strip_prefix("Content-Length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        check(headers, String::from_utf8(body).unwrap());
        socket.write_all(reply.as_bytes()).unwrap();
    });
    (Client(address.port()), handle)
}
#[test]
fn post_serializes_peer_and_count() {
    let (client, worker) = serve(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 26\r\n\r\n{\"peer\":\"one\",\"rounds\":[]}",
        |headers, body| {
            assert!(headers.starts_with("POST /api/ping HTTP/1.1"));
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&body).unwrap(),
                serde_json::json!({"peer":"one","count":3})
            );
        },
    );
    assert_eq!(client.ping("one").unwrap().peer, "one");
    worker.join().unwrap();
}
#[test]
fn rejects_redirects_and_wrong_content_lengths() {
    for reply in [
        "HTTP/1.1 301 Moved\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n[]",
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 3\r\n\r\n[]",
    ] {
        let (client, worker) = serve(reply, |headers, body| {
            assert!(headers.starts_with("GET /api/events?limit=100 HTTP/1.1"));
            assert!(body.is_empty());
        });
        assert!(client.events().is_err());
        worker.join().unwrap();
    }
}

#[test]
fn native_navigation_uses_only_matching_web_sections() {
    let mut state = State::from_status(Client(12345), Ok(fixture()));
    state.events = Ok(vec![]);
    let mut rt = Runtime::new(state, view::view, (1180., 780.), Env::new(false, 1.));
    rt.frame(0.);
    for (button, section) in [
        ("add", "home"),
        ("channels", "components"),
        ("settings", "settings"),
        ("diagnostic-web", "network"),
        ("events-web", "events"),
    ] {
        match button {
            "diagnostic-web" => rt.click("diagnostics"),
            "events-web" => rt.click("events"),
            _ => {}
        }
        rt.click(button);
        assert_eq!(
            rt.take_url_requests(),
            [format!("http://127.0.0.1:12345/#{section}")]
        );
    }
}

#[test]
fn live_path_detail_copy_and_mobile_selection_work_without_network() {
    let mut rt = Runtime::new(
        State::from_status(Client(0), Ok(fixture())),
        view::view,
        (420., 790.),
        Env::new(false, 1.),
    );
    rt.frame(0.);
    rt.click("copy-ip");
    assert!(rt.state.copied);
    rt.click("primary");
    assert_eq!(rt.state.expanded.as_deref(), Some("direct/a"));
    rt.click("link-direct/a");
    assert!(rt.state.expanded.is_none());
    rt.click("back");
    rt.click("peer-two");
    assert!(!rt.state.copied);
    assert_eq!(rt.state.selected, "two");
}

#[test]
fn tunnel_availability_and_peer_reachability_remain_distinct() {
    let mut st = fixture();
    assert_eq!(view::connection(&st, &st.peers["one"]).0, "私网已连接");
    st.exit_node.as_mut().unwrap().tun_name = None;
    assert_eq!(view::connection(&st, &st.peers["one"]).0, "仅管理模式");
    st.exit_node = None;
    assert_eq!(view::connection(&st, &st.peers["one"]).0, "通道已连通");
    assert_eq!(view::connection(&st, &st.peers["two"]).0, "连接中");
}
