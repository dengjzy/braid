//! Exchange public, self-signed endpoint cards out of band. No provider secrets.
use crate::{
    config::BraidConfig,
    derp,
    identity::{parse_public_key, Identity},
    ticket::{self, Ticket},
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use serde_yaml::Value;
use std::{fs, path::Path};
const DOMAIN: &[u8] = b"braid-mailbox-card-v1\0";
pub fn card(path: &Path) -> Result<String> {
    let cfg = BraidConfig::load(path)?;
    let id = Identity::load(cfg.private_key_path(path.parent().context("missing parent")?))?;
    let ticket = Ticket::of(&cfg, id.public_key_string(), vec![]);
    let bytes = serde_json::to_vec(&(ticket, derp::public(&id)))?;
    let sig = id.sign(&[DOMAIN, &bytes].concat());
    Ok(format!(
        "braid3:{}.{}",
        B64.encode(bytes),
        B64.encode(sig.to_bytes())
    ))
}
pub(crate) fn verify_card(path: &Path, code: &str) -> Result<(Ticket, String)> {
    ensure!(code.len() < 4096, "card too large");
    let (raw, sig) = code
        .trim()
        .strip_prefix("braid3:")
        .and_then(|v| v.split_once('.'))
        .context("expected braid3 card")?;
    let bytes = B64.decode(raw)?;
    let (t, key): (Ticket, String) = serde_json::from_slice(&bytes)?;
    let t = Ticket::decode(&t.encode())?;
    parse_public_key(&t.public_key)?.verify_strict(
        &[DOMAIN, &bytes].concat(),
        &ed25519_dalek::Signature::from_slice(&B64.decode(sig)?)?,
    )?;
    let cfg = BraidConfig::load(path)?;
    ensure!(!cfg.is_managed_network(), "受管网络请通过成员管理批准设备");
    ticket::validate_local(&cfg, &t)?;
    ticket::check_conflict(&cfg, &t)?;
    ensure!(
        t.direct.is_empty() && !t.node.contains('\n'),
        "invalid card"
    );
    Ok((t, key))
}
pub fn inspect(path: &Path, code: &str) -> Result<(Ticket, derp::Route)> {
    let (t, key) = verify_card(path, code)?;
    let cfg = BraidConfig::load(path)?;
    if let Some(old) = &cfg.drivers.direct.derp {
        ensure!(
            old.peer == t.node && old.key == key,
            "another relay peer is already configured"
        );
    }
    let id = Identity::load(cfg.private_key_path(path.parent().context("missing base")?))?;
    ensure!(t.public_key != id.public_key_string(), "self pairing");
    let route = derp::Route {
        server: cfg
            .drivers
            .direct
            .derp
            .as_ref()
            .map(|r| r.server.clone())
            .or(cfg.drivers.direct.relay_server)
            .context("请先配置中继地址，或使用局域网扫码")?,
        backups: cfg.drivers.direct.derp.as_ref().map(|r| r.backups.clone()).unwrap_or_default(),
        peer: t.node.clone(),
        key,
    };
    derp::Link::new(&route, &id)?;
    Ok((t, route))
}
pub fn accept(path: &Path, code: &str) -> Result<()> {
    let _guard = crate::config::config_edit_lock();
    let (t, route) = inspect(path, code)?;
    let cfg = BraidConfig::load(path)?;
    let mut doc: Value = serde_yaml::from_str(&fs::read_to_string(path)?)?;
    if !cfg.peers.contains_key(&t.node) {
        doc["peers"][t.node.as_str()] =
            serde_yaml::to_value(serde_json::json!({"ip":t.overlay_ip,"pubkey":t.public_key}))?;
    }
    doc["drivers"]["direct"]["derp"] = serde_yaml::to_value(route)?;
    let yaml = serde_yaml::to_string(&doc)?;
    BraidConfig::from_yaml(&yaml)?.validate()?;
    crate::config::rewrite(path, &yaml)?;
    Ok(())
}
pub(crate) fn accept_remote(
    path: &Path,
    card: &str,
    remote: &crate::pairing::Remote,
) -> Result<derp::Route> {
    let _guard = crate::config::config_edit_lock();
    let (peer, key) = verify_card(path, card)?;
    let cfg = BraidConfig::load(path)?;
    ensure!(cfg.drivers.direct.relays().count()<128 && !cfg.drivers.direct.relays().any(|r|r.peer==peer.node || r.key==key),"中继设备已存在或已满");
    let id = Identity::load(cfg.private_key_path(path.parent().context("missing base")?))?;
    ensure!(peer.public_key != id.public_key_string(), "不能添加自己");
    let route = derp::Route {
        server: remote.origin.clone(),
        backups: remote.backups.clone(),
        peer: peer.node.clone(),
        key,
    };
    derp::Link::new(&route, &id)?;
    let mut doc: Value = serde_yaml::from_str(&fs::read_to_string(path)?)?;
    if !cfg.peers.contains_key(&peer.node) {
        doc["peers"][peer.node.as_str()] = serde_yaml::to_value(
            serde_json::json!({"ip":peer.overlay_ip,"pubkey":peer.public_key}),
        )?;
    }
    // An invitation must never override a local opt-out or a custom server.
    let direct = &cfg.drivers.direct;
    if direct.stun_enabled.is_none() && direct.stun.is_none()
        && direct.stun_servers.is_empty() && !remote.stun.is_empty()
    {
        doc["drivers"]["direct"]["stun_servers"] = serde_yaml::to_value(&remote.stun)?;
    }
    if cfg.drivers.direct.derp.is_none(){
        doc["drivers"]["direct"]["derp"] = serde_yaml::to_value(&route)?;
    }else{
        let mut extra=cfg.drivers.direct.derp_peers;
        extra.push(route.clone());
        doc["drivers"]["direct"]["derp_peers"]=serde_yaml::to_value(extra)?;
    }
    let yaml = serde_yaml::to_string(&doc)?;
    BraidConfig::from_yaml(&yaml)?.validate()?;
    crate::config::rewrite(path, &yaml)?;
    Ok(route)
}
pub fn set_relay(path: &Path, origin: &str) -> Result<()> {
    let _guard = crate::config::config_edit_lock();
    let cfg = BraidConfig::load(path)?;
    let id = Identity::load(cfg.private_key_path(path.parent().context("missing base")?))?;
    let mut doc: Value = serde_yaml::from_str(&fs::read_to_string(path)?)?;
    let origin = origin.trim().to_owned();
    if let Some(mut route) = cfg.drivers.direct.derp {
        route.server = origin.clone();
        derp::Link::new(&route, &id)?;
        doc["drivers"]["direct"]["derp"] = serde_yaml::to_value(route)?;
    } else {
        derp::validate_origin(&origin)?;
    }
    doc["drivers"]["direct"]["relay_server"] = Value::String(origin);
    let yaml = serde_yaml::to_string(&doc)?;
    BraidConfig::from_yaml(&yaml)?.validate()?;
    crate::config::rewrite(path, &yaml)?;
    Ok(())
}

pub fn init(dir: &Path) -> Result<std::path::PathBuf> {
    fs::create_dir_all(dir)?;
    let path = dir.join("braid.yaml");
    if !path.exists() {
        let a = rand::random::<u8>();
        let b = rand::random::<u8>().clamp(1, 254);
        let yaml=format!("node: mobile-{a:02x}{b:02x}\noverlay:\n  cidr: 10.173.0.0/16\n  ip: 10.173.{a}.{b}\n  mtu: 1200\n  hosts_sync: false\ndrivers:\n  direct:\n    listen: '[::]:0'\n");
        let cfg = BraidConfig::from_yaml(&yaml)?;
        let key = cfg.private_key_path(dir);
        if !key.exists() {
            Identity::generate().write(&key)?;
        }
        ticket::write_private(&path, &yaml)?;
    }
    Ok(path)
}
#[cfg(test)]
fn configure_test_relay(path: &Path) {
    set_relay(path, "https://relay.example.org").unwrap();
}
#[test]
fn init_writes_private_config_permissions() {
    let d = tempfile::tempdir().unwrap();
    let path = init(&d.path().join("a")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn cards_roundtrip() {
    let d = tempfile::tempdir().unwrap();
    let a = init(&d.path().join("a")).unwrap();
    let b = init(&d.path().join("b")).unwrap();
    let mut x = card(&a).unwrap();
    assert!(accept(&b, &x).is_err());
    configure_test_relay(&a);
    configure_test_relay(&b);
    assert!(accept(&a, &x).is_err());
    accept(&b, &x).unwrap();
    accept(&b, &x).unwrap();
    assert!(set_relay(&b, "http://example.org").is_err());
    set_relay(&b, "https://relay.example.org").unwrap();
    accept(&b, &x).unwrap();
    assert_eq!(
        BraidConfig::load(&b)
            .unwrap()
            .drivers
            .direct
            .derp
            .unwrap()
            .server,
        "https://relay.example.org"
    );
    x.push('a');
    assert!(accept(&b, &x).is_err());
    assert!(BraidConfig::load(b).unwrap().drivers.direct.derp.is_some());
}

#[test]
fn remove_then_pair_again() {
    let d = tempfile::tempdir().unwrap();
    let a = init(&d.path().join("a")).unwrap();
    let b = init(&d.path().join("b")).unwrap();
    let c = init(&d.path().join("c")).unwrap();
    configure_test_relay(&a);
    let first = BraidConfig::load(&b).unwrap().node;
    accept(&a, &card(&b).unwrap()).unwrap();
    assert!(BraidConfig::remove_peer(&a, &first).unwrap());
    assert!(BraidConfig::load(&a).unwrap().drivers.direct.derp.is_none());
    accept(&a, &card(&c).unwrap()).unwrap();
    assert_eq!(
        BraidConfig::load(&a)
            .unwrap()
            .drivers
            .direct
            .derp
            .unwrap()
            .peer,
        BraidConfig::load(c).unwrap().node
    );
}
