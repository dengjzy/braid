#[path = "../common/http.rs"]
mod http;

use super::start_pair;
use braid_core::config::{BraidConfig, ExitMode};
use braid_core::engine::{BraidEngine, EngineStatus};
use braid_core::webui::WebUi;
use http::{request, Response};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::Path;
use tokio::net::{TcpListener, TcpStream};

async fn panel(engine: &BraidEngine, path: &Path) -> WebUi {
    WebUi::start(
        "127.0.0.1:0".parse().unwrap(),
        engine.handle(),
        &BraidConfig::load(path).unwrap(),
        path.parent().unwrap(),
        path,
    )
    .await
    .unwrap()
}

async fn edit(ui: &WebUi, fields: Value) -> Response {
    request(ui.addr(), "POST", "/api/exit-node", Some(&fields)).await
}

async fn update(ui: &WebUi, fields: Value) -> Value {
    let result = edit(ui, fields).await;
    assert_eq!(result.status, 200, "{}", result.body);
    let body = result.json();
    assert_eq!(body["ok"], true);
    assert_eq!(body["restart_required"], false);
    assert_eq!(body["exit_node"]["os_route_active"], false);
    assert_eq!(body["exit_node"]["os_route_error"], Value::Null);
    body["exit_node"].clone()
}

#[tokio::test]
async fn exit_settings_persist_and_apply_live() {
    let pair = start_pair().await;
    let dell = panel(&pair.dell, &pair.dell_path).await;
    let ubuntu = panel(&pair.ubuntu, &pair.ubuntu_path).await;

    let wrong_method = request(dell.addr(), "GET", "/api/exit-node", None).await;
    assert_eq!(wrong_method.status, 405);
    assert_eq!(wrong_method.header("allow"), Some("POST"));
    let rejected = edit(&ubuntu, json!({"advertise": false, "use_node": "dell"})).await;
    assert_eq!(rejected.status, 400);
    assert_eq!(
        rejected.json()["error"],
        "node dell is not advertising exit node capability"
    );
    assert!(
        BraidConfig::load(&pair.ubuntu_path)
            .unwrap()
            .exit_node
            .advertise
    );

    let advertise = update(&dell, json!({"advertise": true})).await;
    assert_eq!(advertise["advertise"], true);
    let both_roles = edit(&dell, json!({"use_node": "ubuntu"})).await;
    assert_eq!(both_roles.status, 400);
    assert!(both_roles.json()["error"]
        .as_str()
        .unwrap()
        .contains("cannot advertise and select"));
    let disk = BraidConfig::load(&pair.dell_path).unwrap().exit_node;
    assert!(disk.advertise);
    assert_eq!(disk.use_node, None);

    let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let preferred = occupied.local_addr().unwrap();
    let proxy = update(
        &dell,
        json!({
            "advertise": false, "use_node": "ubuntu", "mode": "proxy",
            "allow_lan": false, "local_proxy_listen": preferred
        }),
    )
    .await;
    assert_eq!(proxy["use_node"], "ubuntu");
    assert_eq!(proxy["mode"], "proxy");
    assert_eq!(proxy["proxy_active"], true);
    assert_eq!(proxy["proxy_error"], Value::Null);
    let bound: SocketAddr = serde_json::from_value(proxy["local_proxy_bound"].clone()).unwrap();
    assert_eq!(bound.ip(), preferred.ip());
    assert_ne!(bound.port(), 0);
    assert_ne!(bound, preferred);
    TcpStream::connect(bound).await.unwrap();
    let view = request(dell.addr(), "GET", "/api/status", None)
        .await
        .json();
    assert_eq!(view["exit_node"]["local_proxy_bound"], json!(bound));
    assert_eq!(view["exit_node"]["local_proxy_listen"], json!(preferred));
    let disk = BraidConfig::load(&pair.dell_path).unwrap().exit_node;
    assert_eq!(disk.local_proxy_listen, Some(preferred));
    assert_eq!(disk.use_node.as_deref(), Some("ubuntu"));
    assert_eq!(disk.mode, ExitMode::Proxy);
    assert!(!disk.allow_lan);
    assert!(!disk.advertise);

    // Once clients have the published address, reconciliation must keep it stable.
    drop(occupied);
    let updated = update(&dell, json!({"mode": "tun"})).await;
    assert_eq!(updated["local_proxy_bound"], json!(bound));
    let (tun, port) = tokio::join!(
        update(&dell, json!({"mode": "tun", "local_proxy_listen": null})),
        update(&dell, json!({"exit_proxy_port": 7788})),
    );
    assert_eq!(tun["mode"], "tun");
    assert_eq!(tun["local_proxy_bound"], Value::Null);
    assert_eq!(port["exit_proxy_port"], 7788);
    for path in ["/api/config", "/api/status"] {
        let response = request(dell.addr(), "GET", path, None).await;
        assert_eq!(response.status, 200);
        let view = response.json();
        if path == "/api/config" {
            assert_eq!(view["restart_required"], false);
        } else {
            serde_json::from_value::<EngineStatus>(view.clone()).expect("status round-trip");
            assert_eq!(view["peers"]["ubuntu"]["can_exit"], true);
            assert_eq!(view["exit_node"]["proxy_active"], false);
        }
        assert_eq!(view["exit_node"]["mode"], "tun");
        assert_eq!(view["exit_node"]["exit_proxy_port"], 7788);
        assert_eq!(view["exit_node"]["local_proxy_listen"], Value::Null);
    }
    let disk = BraidConfig::load(&pair.dell_path).unwrap().exit_node;
    assert_eq!(disk.local_proxy_listen, None);
    assert_eq!(disk.mode, ExitMode::Tun);
    assert_eq!(disk.exit_proxy_port, 7788);
    let invalid = edit(&dell, json!({"use_node": "unknown"})).await;
    assert_eq!(invalid.status, 400);
    assert_eq!(BraidConfig::load(&pair.dell_path).unwrap().exit_node, disk);
    let cleared = update(&dell, json!({"clear_use_node": true})).await;
    assert_eq!(cleared["use_node"], Value::Null);
    assert_eq!(
        BraidConfig::load(&pair.dell_path)
            .unwrap()
            .exit_node
            .use_node,
        None
    );

    drop((dell, ubuntu));
    pair.dell.shutdown().await.unwrap();
    pair.ubuntu.shutdown().await.unwrap();
}

#[tokio::test]
async fn exit_check_is_explicit_fixed_and_tied_to_the_live_selection() {
    let pair = start_pair().await;
    let ui = panel(&pair.dell, &pair.dell_path).await;
    let endpoint = "/api/exit-node/check";
    let before = std::fs::read(&pair.dell_path).unwrap();
    let check = json!({"peer": "ubuntu", "mode": "tun"});
    assert_eq!(request(ui.addr(), "GET", endpoint, None).await.status, 405);
    assert_eq!(
        request(ui.addr(), "POST", endpoint, Some(&check))
            .await
            .status,
        409
    );
    let injected = json!({"peer":"ubuntu","mode":"proxy","target":"127.0.0.1:9999"});
    assert_eq!(
        request(ui.addr(), "POST", endpoint, Some(&injected))
            .await
            .status,
        400
    );
    let invalid = edit(
        &ui,
        json!({"use_node":"ubuntu","mode":"proxy","local_proxy_listen":null}),
    )
    .await;
    assert_eq!(invalid.status, 400);
    assert_eq!(before, std::fs::read(&pair.dell_path).unwrap());
    update(&ui, json!({"use_node":"ubuntu","mode":"tun"})).await;
    let result = request(ui.addr(), "POST", endpoint, Some(&check)).await;
    assert_eq!(result.status, 400);
    assert!(result.body.contains("route is not installed"));
    pair.dell.shutdown().await.unwrap();
    pair.ubuntu.shutdown().await.unwrap();
}
