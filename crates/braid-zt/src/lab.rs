//! Optional interoperability test, started by tests/zt_interop.py in a
//! disposable Linux network namespace. No public root or real identity.
use super::*;
use braid_proto::channel::FLAG_RELAY_PATH;
use rand::RngCore;
use std::fs::{self, read_to_string};

const SIZES: [usize; 3] = [32, 512, 1380];

fn payload(size: usize) -> Vec<u8> {
    let mut bytes = vec![0; size];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes
}

async fn connect(dir: &Path, identity: &Path) -> Result<Node> {
    let me = Local::load(identity)?;
    let moon = read_to_string(dir.join("moon.public"))?;
    let mut parts = moon.trim().split(':');
    let mut id = [0; 5];
    hex::decode_to_slice(parts.next().context("no moon id")?, &mut id)?;
    ensure!(parts.next() == Some("0"));
    let mut public = [0; 64];
    hex::decode_to_slice(parts.next().context("no moon key")?, &mut public)?;
    let root = Root {
        id,
        key: me.agree(&public)?,
        addr: "10.98.1.2:9993".parse()?,
    };
    Node::connect_via(me, vec![root]).await
}

async fn reopen(mut node: Node, net: u64, case: &str, dir: &Path) -> Result<(Node, Policy)> {
    let busy = case == "busy-port";
    let before = node.config(net).await?.ip;
    let Node { me, udp, root, .. } = node;
    let addr = udp.local_addr()?;
    drop(udp);
    let _occupied = if busy {
        Some(UdpSocket::bind(addr).await?)
    } else {
        None
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut next = if case == "cold-port" {
        // Discard process-local state and load only the previously bound port.
        port::save(dir, addr.port());
        let saved = port::read(dir).context("missing saved port")?;
        let hint = PortHint(std::sync::Mutex::new(Some((me.id, saved))));
        Node::connect_with_hint(me, vec![root], &hint).await?
    } else {
        Node::connect_via(me, vec![root]).await?
    };
    ensure!(
        (next.udp.local_addr()? != addr) == busy,
        "incorrect wake port"
    );
    let cfg = next.config(net).await?;
    ensure!(cfg.ip == before, "managed IP changed on wake");
    Ok((next, cfg))
}

async fn direct_round(first: &Engine, other: &Engine) -> Result<bool> {
    // Queue both first packets before receiving either one. A response to a
    // new application request must not warm up the reverse direction.
    let forward = payload(512);
    let reverse = payload(512);
    first.send_to(&forward, other.local_addr()).await?;
    other.send_to(&reverse, first.local_addr()).await?;
    let mut direct = true;
    for (src, dst, expected) in [(first, other, forward), (other, first, reverse)] {
        let mut buf = [0; 1500];
        let (len, from, flags) = dst.recv_from(&mut buf).await?;
        ensure!(
            from == src.local_addr() && buf[..len] == expected,
            "wrong P2P payload"
        );
        direct &= flags & FLAG_RELAY_PATH == 0;
    }
    Ok(direct)
}

async fn idle_p2p(dir: &Path, first: &Engine, other: &Engine) -> Result<()> {
    timeout(Duration::from_secs(30), async {
        while !direct_round(first, other).await? {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("no bidirectional direct path before idle")??;
    fs::write(dir.join("direct-ready"), b"ok")?;
    timeout(Duration::from_secs(10), async {
        while !dir.join("root-stopped").exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .context("lab root did not stop")?;
    // Match the core router's idle probe interval. No new root rendezvous
    // may mask the loss of an already verified direct endpoint.
    tokio::time::sleep(Duration::from_secs(20)).await;
    ensure!(first.is_online() && other.is_online(), "early channel exit");
    ensure!(
        timeout(Duration::from_secs(5), direct_round(first, other))
            .await
            .context("missing first P2P packet after idle")??,
        "first packet after idle used relay"
    );
    Ok(())
}

async fn rust_pair(dir: &Path, net: u64, first: &Engine, case: &str) -> Result<()> {
    let root_only = matches!(case, "root-only" | "standby-only");
    let mut node = connect(dir, &dir.join("second")).await?;
    let cfg = node.config(net).await?;
    node.relay_only = root_only;
    let mut other = Engine::start(node, cfg, 7734).await?;
    ensure!(first.local_addr() != other.local_addr());
    if case == "idle-p2p" {
        idle_p2p(dir, first, &other).await?;
        return other.shutdown().await;
    }
    if root_only {
        // Neither peer has sent a payload or looked up the other. Keep both
        // signed configurations, but remove the controller before discovery.
        fs::write(dir.join("configured"), b"ok")?;
        timeout(Duration::from_secs(10), async {
            while !dir.join("controller-stopped").exists() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .context("lab controller did not stop")?;
        ensure!(first.is_online() && other.is_online(), "early channel exit");
    }
    for size in SIZES {
        for (src, dst) in [(first, &other), (&other, first)] {
            let bytes = payload(size);
            src.send_to(&bytes, dst.local_addr()).await?;
            let mut buf = [0; 1500];
            let (len, from, flags) = timeout(Duration::from_secs(18), dst.recv_from(&mut buf))
                .await
                .context("missing Rust peer UDP payload")??;
            ensure!(
                !root_only || flags == FLAG_RELAY_PATH,
                "expected root relay"
            );
            ensure!(
                from == src.local_addr() && buf[..len] == bytes,
                "wrong Rust peer data"
            );
        }
    }
    other.shutdown().await
}

#[tokio::test]
#[ignore = "use python3 tests/agent.py zt"]
async fn official_udp() -> Result<()> {
    let outside = std::path::PathBuf::from(std::env::var("BRAID_OUTSIDE_NET")?);
    ensure!(fs::read_link("/proc/self/ns/net")? != outside);
    let dev = read_to_string("/proc/net/dev")?;
    let names: Vec<_> = dev
        .lines()
        .skip(2)
        .filter_map(|l| l.split_once(':').map(|x| x.0.trim()))
        .collect();
    ensure!(names.len() == 2 && names.contains(&"lo") && names.contains(&"enlab"));
    let dir = std::path::PathBuf::from(std::env::var("BRAID_ZT_LAB")?);
    let case = std::env::var("BRAID_ZT_CASE")?;
    let net = u64::from_str_radix(&read_to_string(dir.join("network"))?, 16)?;
    let mut node = connect(&dir, &dir).await?;
    let (mut node, cfg) = if matches!(case.as_str(), "wake" | "busy-port" | "cold-port") {
        reopen(node, net, &case, &dir).await?
    } else {
        let cfg = node.config(net).await?;
        (node, cfg)
    };
    let root_only = matches!(case.as_str(), "root-only" | "standby-only");
    // Keep the actual signed configuration and the authenticated test root.
    // Only the first client has a silent primary when discovery starts.
    let _silent = if case == "standby-only" {
        let sink = UdpSocket::bind("127.0.0.1:0").await?;
        let silent = Root {
            id: [0; 5],
            addr: sink.local_addr()?,
            key: Zeroizing::new([0; 32]),
        };
        let live = std::mem::replace(&mut node.root, silent);
        node.standby.push((live, RootCheck::Previous));
        Some(sink)
    } else {
        None
    };
    let relay = root_only || matches!(case.as_str(), "busy-port" | "relay-native-first");
    node.relay_only = relay;
    let started = Instant::now();
    let mut engine = Engine::start(node, cfg, 7734).await?;
    if case == "expire" {
        fs::write(dir.join("configured"), b"ok")?;
        timeout(Duration::from_secs(165), async {
            while engine.is_online() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .context("unrenewed configuration stayed active")?;
        ensure!(started.elapsed() >= Duration::from_secs(150), "early exit");
        ensure!(
            engine.shutdown_with_reason().await == Some("ZeroTier controller refresh timed out"),
            "missing controller expiry diagnostic"
        );
        return Ok(());
    }
    if matches!(case.as_str(), "rust-pair" | "idle-p2p") || root_only {
        rust_pair(&dir, net, &engine, &case).await?;
        return engine.shutdown().await;
    }
    let ip: Ipv4Addr = read_to_string(dir.join("target"))?.parse()?;
    let peer = SocketAddr::new(ip.into(), 7734);
    ensure!(
        engine.send_to(&[0; 1381], peer).await.unwrap_err().kind()
            == std::io::ErrorKind::InvalidInput,
        "wrong error for oversized datagram"
    );
    let mut buf = [0; 1500];
    if case.ends_with("native-first") {
        fs::write(dir.join("ready.tmp"), engine.local_addr().ip().to_string())?;
        fs::rename(dir.join("ready.tmp"), dir.join("ready"))?;
        timeout(Duration::from_secs(25), async {
            while !dir.join("done").exists() {
                if let Ok(packet) =
                    timeout(Duration::from_millis(200), engine.recv_from(&mut buf)).await
                {
                    let (len, from, flags) = packet?;
                    ensure!(from == peer && SIZES.contains(&len), "wrong native probe");
                    ensure!(!relay || flags == FLAG_RELAY_PATH, "expected relay");
                    engine.send_to(&buf[..len], peer).await?;
                }
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("native-first UDP did not complete")??;
    } else {
        // Warm up once, then compare three distinct echoes. In the soak test
        // keep sending beyond the 150s hard expiry of an unrenewed policy.
        let sizes = std::iter::once(32).chain(SIZES.into_iter().cycle());
        for (round, size) in sizes.take(if case == "renew" { 25 } else { 4 }).enumerate() {
            if round >= 4 {
                tokio::time::sleep(Duration::from_secs(10)).await;
                ensure!(
                    engine.is_online(),
                    "channel stopped during controller renewal"
                );
            }
            let bytes = payload(size);
            engine.send_to(&bytes, peer).await?;
            let wait = if round == 0 { 18 } else { 3 };
            let (len, from, flags) = timeout(Duration::from_secs(wait), engine.recv_from(&mut buf))
                .await
                .context("missing official UDP echo")??;
            ensure!(from == peer && buf[..len] == bytes, "wrong echo");
            ensure!(!relay || flags == FLAG_RELAY_PATH, "expected relay");
        }
    }
    engine.shutdown().await
}
