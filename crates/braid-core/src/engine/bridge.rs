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
        let link = crate::derp::Link::new(&route, &self.identity)?;
        ensure!(
            self.attach_peer_endpoint(&route.peer, DriverKind::Direct, ADDR, Instant::now()),
            "invalid DERP peer or disabled Direct"
        );
        self.router.set_link_path(
            &route.peer,
            &Path::new(DriverKind::Direct, ADDR).id(),
            true,
            true,
            Instant::now(),
        );
        let (tx, mut rx) = mpsc::channel(128);
        let incoming = self.input_tx.clone();
        let (refresh, mut signal) = tokio::sync::watch::channel(());
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _=signal.changed()=>{},
                    result=link.session(&mut rx,&incoming)=>{
                        if let Err(error)=result{tracing::warn!(%error,"DERP session ended");}
                        tokio::select!{_=signal.changed()=>{},_=tokio::time::sleep(Duration::from_secs(3))=>{}}
                    }
                }
                while rx.try_recv().is_ok() {}
            }
        });
        self.bridge = Some(Bridge {
            tx,
            task,
            refresh: Some(refresh),
        });
        Ok(())
    }
}
