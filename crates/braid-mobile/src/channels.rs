//! Import only in-process channel settings. No executable, file or update paths.
use anyhow::{ensure, Context, Result};
use braid_core::config::BraidConfig;
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
};

pub fn apply(path: &Path, text: &str) -> Result<String> {
    ensure!(text.len() <= 8192, "配置过长");
    let (name, body) = text.trim().split_once(':').context("格式为 通道名:配置")?;
    let name = name.trim().to_ascii_lowercase();
    let body = body.trim();
    if name == "relay" {
        braid_core::profile::set_relay(path, body)?;
        return Ok("中继已更新，请确认两端使用相同地址并重新连接".into());
    }
    let fields: &[&str] = match name.as_str() {
        "tailscale" => &["auth_key"],
        "netbird" => &["setup_key"],
        "zerotier" => &["network_id"],
        "easytier" => &["network_name", "network_secret", "ip", "peers"],
        "vnt" => &["server", "token", "ip", "password"],
        _ => anyhow::bail!("未知通道"),
    };
    ensure!(!body.is_empty(), "请输入配置，或输入 off 停用");
    let _guard = braid_core::update_server::config_edit_lock();
    let mut doc: Value = serde_yaml::from_str(&fs::read_to_string(path)?)?;
    if body == "off" {
        doc["drivers"][&name] = json!({"enabled":false});
    } else {
        let mut settings = if fields.len() == 1 {
            json!({(fields[0]):body})
        } else {
            serde_json::from_str(body).map_err(|_| anyhow::anyhow!("需要 JSON 对象"))?
        };
        let map = settings.as_object().context("需要配置对象")?;
        ensure!(
            map.keys().all(|k| fields.contains(&k.as_str())),
            "不支持的配置项"
        );
        for &field in fields {
            if field == "peers" || field == "password" {
                continue;
            }
            ensure!(
                map.get(field)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty()),
                "缺少 {field}"
            );
        }
        if name == "zerotier" {
            ensure!(
                body.len() == 16 && body.bytes().all(|b| b.is_ascii_hexdigit()),
                "需要 16 位网络 ID"
            )
        }
        if fields.contains(&"ip") {
            settings["ip"]
                .as_str()
                .context("请输入虚拟 IPv4 地址")?
                .parse::<Ipv4Addr>()
                .context("请输入虚拟 IPv4 地址")?;
        }
        if name == "vnt" {
            if let Some(addr) = settings["server"]
                .as_str()
                .and_then(|s| s.strip_prefix("tcp://"))
                .map(str::to_owned)
            {
                settings["server"] = json!(addr);
                settings["tcp"] = json!(true);
            }
            settings["server"]
                .as_str()
                .context("服务器格式为 IP:端口")?
                .parse::<SocketAddr>()
                .context("服务器格式为 IP:端口")?;
            if let Some(v) = settings.get("password") {
                ensure!(v.is_string(), "密码必须是文本")
            }
            settings["device_id"] = json!(doc["node"]);
        }
        if name == "easytier" {
            if let Some(peers) = settings.get("peers") {
                ensure!(
                    peers.as_array().is_some_and(|a| a.len() <= 8
                        && a.iter().all(|p| p
                            .as_str()
                            .is_some_and(|s| s.starts_with("tcp://") || s.starts_with("udp://")))),
                    "仅支持 TCP 或 UDP 节点列表"
                );
            }
        }
        doc["drivers"][&name] = json!({"enabled":true,"listen_port":7733,"driver_config":settings});
    }
    let output = serde_yaml::to_string(&doc)?;
    BraidConfig::from_yaml(&output)
        .and_then(|cfg| cfg.validate())
        .map_err(|_| anyhow::anyhow!("配置无效"))?;
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("profile path")?)?;
    file.write_all(output.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(format!("{name} 已保存，重新连接后生效"))
}
#[test]
fn independent() {
    let d = tempfile::tempdir().unwrap();
    let p = braid_core::profile::init(d.path()).unwrap();
    for item in [
        "netbird:test",
        "tailscale:test",
        "zerotier:abcdefabcdef1234",
        r#"easytier:{"network_name":"a","network_secret":"b","ip":"10.1.0.3"}"#,
        r#"vnt:{"server":"127.0.0.1:7000","ip":"10.2.0.3","token":"test"}"#,
    ] {
        apply(&p, item).unwrap();
    }
    let cfg = BraidConfig::load(&p).unwrap();
    assert!(cfg.drivers.direct.enabled);
    assert_eq!(cfg.drivers.enabled_libraries().count(), 5);
    let old = fs::read(&p).unwrap();
    assert!(apply(&p, r#"vnt:{"mock_loopback":true}"#).is_err());
    assert_eq!(old, fs::read(&p).unwrap());
    apply(&p, "vnt:off").unwrap();
    assert_eq!(BraidConfig::load(&p).unwrap().drivers.enabled_libraries().count(), 4);
}
