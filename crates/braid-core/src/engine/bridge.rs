use super::*;
use crate::relay::Route;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;
// An internal-only sentinel. Never advertise it in membership records.
pub(super) const ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
pub(super) struct Bridge {
    pub tx: mpsc::Sender<Vec<u8>>,
    task: JoinHandle<()>,
    refresh: Option<tokio::sync::watch::Sender<()>>,
}
impl Bridge {
    pub(super) fn refresh(&self) {
        if let Some(tx) = &self.refresh {
            tx.send_replace(());
        }
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.task.abort()
    }
}
impl EngineActor {
    pub(super) fn start_bridge(&mut self, route: Route) -> Result<()> {
        ensure!(
            route.side <= 1 && route.grant.until == 0,
            "invalid data grant"
        );
        ensure!(
            self.attach_peer_endpoint(&route.peer, DriverKind::Direct, ADDR, Instant::now()),
            "cannot attach relay path"
        );
        self.router.set_link_path(
            &route.peer,
            &Path::new(DriverKind::Direct, ADDR).id(),
            true,
            true,
            Instant::now(),
        );
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(128);
        let input = self.input_tx.clone();
        let task = tokio::spawn(async move {
            loop {
                if let Ok(Ok(mut s)) =
                    timeout(Duration::from_secs(39), route.grant.connect(route.side)).await
                {
                    while rx.try_recv().is_ok() {}
                    let (mut r, mut w) = s.split();
                    let read = async {
                        loop {
                            let n = timeout(Duration::from_secs(90), r.read_u16()).await??;
                            ensure!(n > 0 && n <= 8192, "relay frame length");
                            let mut b = vec![0; n as usize];
                            r.read_exact(&mut b).await?;
                            input
                                .send(Input::Relay(b))
                                .await
                                .map_err(|_| anyhow::anyhow!("closed"))?;
                        }
                        #[allow(unreachable_code)]
                        Ok::<(), anyhow::Error>(())
                    };
                    let write = async {
                        while let Some(b) = rx.recv().await {
                            if b.len() > 8192 {
                                continue;
                            }
                            w.write_u16(b.len() as u16).await?;
                            w.write_all(&b).await?;
                        }
                        Ok::<(), std::io::Error>(())
                    };
                    tokio::select! {_=read=>{},_=write=>{}}
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        self.bridge = Some(Bridge {
            tx,
            task,
            refresh: None,
        });
        Ok(())
    }
}

impl EngineActor {
    pub(super) fn start_derp(&mut self, route: crate::derp::Route) -> Result<()> {
        ensure!(
            self.mailboxes.len() < 128 && !self.mailboxes.contains_key(&route.peer),
            "invalid or duplicate relay peer"
        );
        let origins = crate::derp::origins(&route.server, &route.backups)?;
        let peer = self.peers.get(&route.peer).context("missing relay peer")?;
        ensure!(
            self.channels.contains_key(&DriverKind::Direct)
                && peer.paths.len() + origins.len() <= MAX_PATHS_PER_PEER,
            "no slots for DERP"
        );
        let mut addresses = Vec::new();
        for origin in origins {
            let mut target = route.clone();
            target.server = origin.clone();
            let link = crate::derp::Link::new(&target, &self.identity)?;
            let addr = SocketAddr::from((
                Ipv4Addr::from(0x7f010001u32 + self.destinations.len() as u32),
                0,
            ));
            let id = format!("direct/derp@{}", origin.trim_start_matches("https://"));
            let remote = link.remote.clone();
            let input = self.input_tx.clone();
            let pool = self
                .pools
                .entry(origin)
                .or_insert_with(|| Pool::open(link, input));
            pool.members.send_modify(|v| v.push((remote.clone(), addr)));
            self.destinations
                .insert(addr, (pool.tx.clone(), remote, id.clone()));
            let now = Instant::now();
            ensure!(
                self.attach_peer_endpoint(&route.peer, DriverKind::Direct, addr, now),
                "cannot attach DERP"
            );
            self.router.set_link_path(&route.peer, &id, true, true, now);
            addresses.push(addr);
        }
        self.mailboxes.insert(route.peer, addresses);
        Ok(())
    }
}
type Key = ts_keys::NodePublicKey;
pub(super) type Destination = (mpsc::Sender<(Key, Vec<u8>)>, Key, String);
pub(super) struct Pool {
    tx: mpsc::Sender<(Key, Vec<u8>)>,
    members: tokio::sync::watch::Sender<Vec<(Key, SocketAddr)>>,
    pub(super) refresh: tokio::sync::watch::Sender<()>,
    task: JoinHandle<()>,
}
impl Drop for Pool {
    fn drop(&mut self) {
        self.task.abort()
    }
}
impl Pool {
    fn open(link: crate::derp::Link, input: mpsc::Sender<Input>) -> Self {
        let (tx, mut rx) = mpsc::channel(256);
        let (members, table) = tokio::sync::watch::channel(Vec::new());
        let (refresh, mut signal) = tokio::sync::watch::channel(());
        let task = tokio::spawn(async move {
            let dial = || tokio::time::timeout(Duration::from_secs(15), link.connect());
            let mut ready = None;
            loop {
                let client = match ready.take() {
                    Some(c) => c,
                    None => match dial().await {
                        Ok(Ok(c)) => c,
                        _ => {
                            tokio::select! {_=signal.changed()=>{},_=tokio::time::sleep(Duration::from_secs(3))=>{}}
                            continue;
                        }
                    },
                };
                // Frames queued during an outage belong to expired probes or old routes.
                while rx.try_recv().is_ok() {}
                let session = link.session(client, &mut rx, &table, &input);
                tokio::pin!(session);
                loop {
                    tokio::select! {
                        result=&mut session=>{
                            if let Err(error)=result{tracing::warn!(%error,"DERP session ended");}
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            break;
                        }
                        _=signal.changed()=>{
                            // Keep forwarding while the replacement handshake is in flight.
                            tokio::select!{
                                _=&mut session=>break,
                                result=dial()=>if let Ok(Ok(next))=result{ready=Some(next);break}
                            }
                        }
                    }
                }
            }
        });
        Self {
            tx,
            members,
            refresh,
            task,
        }
    }
}
