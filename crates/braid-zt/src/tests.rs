use super::*;

fn endpoint(id: u8) -> Local {
    Local {
        id: [id; 5],
        public: [id; 64],
        secret: x25519_dalek::StaticSecret::from([id; 32]),
    }
}

#[test]
fn bootstrap_matches_the_pinned_upstream_world() -> Result<()> {
    // Catch accidental substitutions with a local daemon's dynamic world file.
    assert_eq!(
        hex::encode(sha2::Sha256::digest(PLANET)),
        "d85620dee418cd7efc5558b6a50b2a8ac34792764d074fa55d752952e48da470"
    );
    assert_eq!(roots(&endpoint(1))?.len(), 4);
    Ok(())
}

#[tokio::test]
async fn wake_reuses_a_free_port_and_falls_back_if_occupied() -> Result<()> {
    let hint = PortHint::default();
    let first = hint.bind([1; 5]).await?;
    let addr = first.local_addr()?;
    drop(first);
    let busy = hint.bind([1; 5]).await?;
    ensure!(busy.local_addr()? == addr);
    let next = hint.bind([1; 5]).await?;
    let new_addr = next.local_addr()?;
    ensure!(new_addr != addr);
    hint.forget([1; 5], addr.port());
    hint.forget([2; 5], new_addr.port());
    drop(next);
    ensure!(hint.bind([1; 5]).await?.local_addr()? == new_addr);
    Ok(())
}

#[tokio::test]
async fn silent_planet_clears_the_unreachable_port_hint() -> Result<()> {
    let hint = PortHint::default();
    let sink = UdpSocket::bind("127.0.0.1:0").await?;
    let root = Root {
        id: [10; 5],
        addr: sink.local_addr()?,
        key: Zeroizing::new([11; 32]),
    };
    let failure = Node::connect_with_hint(endpoint(9), vec![root], &hint)
        .await
        .err()
        .context("silent root must time out")?;
    ensure!(failure
        .to_string()
        .contains("no authenticated planet reply"));
    ensure!(hint.0.lock().unwrap().is_none(), "failed port still pinned");
    Ok(())
}

/// Model a root that does not forward the controller's reply until the
/// reverse path is confirmed. Only loopback UDP and disposable keys are used.
#[tokio::test]
async fn startup_answers_reverse_challenges_while_awaiting_other_replies() -> Result<()> {
    let socket = UdpSocket::bind("127.0.0.1:0").await?;
    let addr = socket.local_addr()?;
    let me = endpoint(1);
    let root = endpoint(2);
    let controller = endpoint(3);
    let root_key = Zeroizing::new([4; 32]);
    let ctrl_key = Zeroizing::new([5; 32]);
    let upstream = Root {
        id: root.id,
        addr,
        key: root_key.clone(),
    };
    let client = async {
        let mut node = Node::connect_via(me, vec![upstream]).await?;
        let public = node.lookup(controller.id).await?;
        let config = node
            .request(controller.id, &ctrl_key, 11, b"test", Some(&public))
            .await?;
        ensure!(config == b"controller reply");
        Ok::<_, anyhow::Error>(())
    };
    let server = async {
        let mut buf = [0; 1500];
        let mut peer = None;
        for (expected, challenge) in [(1, 8), (4, 1), (11, 1)] {
            let (len, from) = socket.recv_from(&mut buf).await?;
            ensure!(*peer.get_or_insert(from) == from);
            let mut req = buf[..len].to_vec();
            let (sender, key) = if expected == 11 {
                (&controller, &ctrl_key)
            } else {
                (&root, &root_key)
            };
            decode(&mut req, key)?;
            ensure!(req[27] == expected);
            let id = req[13..18].try_into()?;
            let probe = if challenge == 8 {
                root.packet(id, 8, b"echo", &root_key)
            } else {
                root.hello(id, &root_key, Some(from))
            };
            let mut invalid = probe.clone();
            invalid[19] ^= 1;
            socket.send_to(&invalid, from).await?;
            socket.send_to(&probe, from).await?;
            let (len, src) = socket.recv_from(&mut buf).await?;
            let mut answer = buf[..len].to_vec();
            decode(&mut answer, &root_key)?;
            ensure!(src == from && answer[8..13] == root.id);
            ensure!(answer[27..29] == [3, challenge] && answer[29..37] == probe[..8]);
            if challenge == 1 {
                ensure!(answer[37..45] == probe[33..41] && answer[45..50] == VERSION);
            } else {
                ensure!(&answer[37..] == b"echo");
            }
            let mut data = vec![expected];
            data.extend(&req[..8]);
            if expected == 4 {
                data.extend(controller.id);
                data.push(0);
                data.extend(controller.public);
                data.push(0);
            }
            if expected == 11 {
                // A response from the relay itself is not a controller response.
                socket
                    .send_to(&root.packet(id, 3, &data, &root_key), from)
                    .await?;
                data.extend(b"controller reply");
            }
            socket
                .send_to(&sender.packet(id, 3, &data, key), from)
                .await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(2), async {
        tokio::try_join!(client, server)
    })
    .await??;
    Ok(())
}

#[derive(Clone, Copy)]
enum ConfigReply {
    Backup,
    LateSuccess,
    LateRejection,
    MismatchedController,
    NeedsHello,
}

#[tokio::test]
async fn retry_reintroduces_client_to_controller_after_unusable_reply() -> Result<()> {
    two_roots(ConfigReply::NeedsHello).await
}

#[tokio::test]
async fn startup_retries_config_via_another_authenticated_root() -> Result<()> {
    two_roots(ConfigReply::Backup).await
}

#[tokio::test]
async fn root_switch_accepts_a_delayed_controller_reply() -> Result<()> {
    two_roots(ConfigReply::LateSuccess).await
}

#[tokio::test]
async fn root_switch_honors_a_delayed_controller_rejection() -> Result<()> {
    two_roots(ConfigReply::LateRejection).await
}

#[tokio::test]
async fn standby_must_confirm_the_original_controller_identity() -> Result<()> {
    two_roots(ConfigReply::MismatchedController).await
}

// The fastest HELLO + WHOIS responder may be unable to relay the controller.
// A second authenticated root can still reach it on the same client socket.
async fn two_roots(reply: ConfigReply) -> Result<()> {
    let fast = UdpSocket::bind("127.0.0.1:0").await?;
    let slow = UdpSocket::bind("127.0.0.1:0").await?;
    let primary = endpoint(11);
    let backup = endpoint(12);
    let controller = endpoint(13);
    let client = endpoint(14);
    let client_id = client.id;
    let key1 = Zeroizing::new([15; 32]);
    let key2 = Zeroizing::new([16; 32]);
    let ctrl_key = Zeroizing::new([17; 32]);
    let roots = vec![
        Root {
            id: primary.id,
            addr: fast.local_addr()?,
            key: key1.clone(),
        },
        Root {
            id: backup.id,
            addr: slow.local_addr()?,
            key: key2.clone(),
        },
    ];
    let run = async {
        let mut node = Node::connect_via(client, roots).await?;
        ensure!(node.root.id == primary.id);
        let public = node.lookup(controller.id).await?;
        ensure!(public == controller.public);
        let response = node
            .request(controller.id, &ctrl_key, 11, b"network", Some(&public))
            .await;
        if matches!(reply, ConfigReply::LateRejection) {
            ensure!(response
                .unwrap_err()
                .to_string()
                .contains("request rejected"));
        } else {
            ensure!(response? == b"controller reply");
        }
        if matches!(reply, ConfigReply::Backup) {
            ensure!(node.root.id == backup.id);
        } else if matches!(
            reply,
            ConfigReply::LateSuccess | ConfigReply::MismatchedController
        ) {
            ensure!(node.root.id == primary.id);
        }
        Ok::<_, anyhow::Error>(())
    };
    let serve = async {
        let mut first = [0; 1500];
        let mut second = [0; 1500];
        let mut client_addr = None;
        let mut whois = [false; 2];
        let mut slow_hello = None;
        let mut attempts = Vec::<[u8; 8]>::new();
        let challenge = backup.packet(client_id, 8, b"echo", &key2);
        let mut answered = false;
        let mut introduced = false;
        loop {
            let (i, (len, from)) = tokio::select! {
                result = fast.recv_from(&mut first) => (0, result?),
                result = slow.recv_from(&mut second) => (1, result?),
            };
            ensure!(*client_addr.get_or_insert(from) == from);
            let (sock, root, key) = [(&fast, &primary, &key1), (&slow, &backup, &key2)][i];
            let mut packet = [first.as_slice(), second.as_slice()][i][..len].to_vec();
            if packet[8..13] == controller.id {
                decode(&mut packet, &ctrl_key)?;
                if packet[27] == 1 {
                    ensure!(!attempts.is_empty() && whois[i]);
                    ensure!(packet[28..33] == VERSION && packet[41..46] == client_id);
                    // A relay is not the controller's physical endpoint.
                    ensure!(packet[112] == 0);
                    let mut ack = vec![1];
                    ack.extend(&packet[..8]);
                    sock.send_to(&controller.packet(client_id, 3, &ack, &ctrl_key), from)
                        .await?;
                    introduced = true;
                    continue;
                }
                ensure!(packet[27] == 11 && &packet[28..] == b"network");
                ensure!(whois[i]);
                attempts.push(packet[..8].try_into()?);
                if matches!(reply, ConfigReply::NeedsHello) {
                    let mut data = vec![11];
                    data.extend(&packet[..8]);
                    data.extend(b"controller reply");
                    let mut response = controller.packet(client_id, 3, &data, &ctrl_key);
                    if attempts.len() == 1 {
                        response[19] ^= 1;
                        sock.send_to(&response, from).await?;
                        continue;
                    }
                    ensure!(introduced, "no controller HELLO before retry");
                    sock.send_to(&response, from).await?;
                    return Ok(());
                }
                if attempts.len() < 3 {
                    ensure!(i == 0);
                    continue;
                }
                ensure!(whois[1], "standby was never checked");
                let mismatch = matches!(reply, ConfigReply::MismatchedController);
                ensure!((i == 0) == mismatch, "wrong root after WHOIS");
                let (via, nonce) = match reply {
                    ConfigReply::Backup => (sock, attempts[2]),
                    _ => (&fast, attempts[0]),
                };
                let mut data = vec![11];
                data.extend(nonce);
                let verb = if matches!(reply, ConfigReply::LateRejection) {
                    data.push(7);
                    2
                } else {
                    data.extend(b"controller reply");
                    3
                };
                via.send_to(&controller.packet(client_id, verb, &data, &ctrl_key), from)
                    .await?;
                return Ok::<_, anyhow::Error>(());
            }
            decode(&mut packet, key)?;
            let mut data = vec![packet[27]];
            data.extend(&packet[..8]);
            match packet[27] {
                3 if i == 1 => {
                    ensure!(packet[28] == 8 && packet[29..37] == challenge[..8]);
                    answered = true;
                    continue;
                }
                1 if i == 1 && !whois[0] => {
                    slow_hello = Some(root.packet(client_id, 3, &data, key));
                    continue;
                }
                1 => {}
                4 => {
                    ensure!(packet[28..] == controller.id);
                    if i == 1 {
                        ensure!(answered && !attempts.is_empty());
                    } else {
                        slow.send_to(&challenge, from).await?;
                    }
                    whois[i] = true;
                    if let Some(reply) = slow_hello.take() {
                        slow.send_to(&reply, from).await?;
                    }
                    data.extend(controller.id);
                    data.push(0);
                    data.extend(controller.public);
                    if i == 1 && matches!(reply, ConfigReply::MismatchedController) {
                        *data.last_mut().unwrap() ^= 1;
                    }
                    data.push(0);
                }
                _ => anyhow::bail!("unexpected bootstrap request"),
            }
            sock.send_to(&root.packet(client_id, 3, &data, key), from)
                .await?;
        }
    };
    timeout(Duration::from_secs(12), async {
        tokio::try_join!(run, serve)
    })
    .await
    .context("controller reply was never requested via the working root")??;
    Ok(())
}
