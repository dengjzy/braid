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
    drop(next);
    ensure!(hint.bind([1; 5]).await?.local_addr()? == new_addr);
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
        let node = Node::connect_via(me, vec![upstream]).await?;
        node.lookup(controller.id).await?;
        let config = node.request(controller.id, &ctrl_key, 11, b"test").await?;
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
                root.hello(id, &root_key, from)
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
