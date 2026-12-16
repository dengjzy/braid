//! A DERP mailbox for Braid's already encrypted peer frames.
use crate::identity::Identity;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use ts_derp::{DefaultClient, ServerConnInfo};
use ts_http_util::Client as _;
use ts_keys::{Export, NodeKeyPair, NodePrivateKey, NodePublicKey};
use url::Url;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub server: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backups: Vec<String>,
    pub peer: String,
    pub key: String,
}
pub(crate) fn origins(server: &str, backups: &[String]) -> Result<Vec<String>> {
    ensure!(backups.len() <= 2, "最多两个备用 DERP 节点");
    let mut result = Vec::new();
    for value in std::iter::once(server).chain(backups.iter().map(String::as_str)) {
        let url = validate_origin(value)?.0;
        let canonical = url.origin().ascii_serialization();
        ensure!(!result.contains(&canonical), "DERP 节点不能重复");
        result.push(canonical);
    }
    Ok(result)
}

fn mailbox(id: &Identity) -> NodeKeyPair {
    let secret = Sha256::digest(id.sign(b"braid-derp-mailbox-v1\0").to_bytes());
    Export::<NodePrivateKey>::from_bytes(secret.into())
        .import()
        .into()
}
pub fn public(id: &Identity) -> String {
    mailbox(id).public.to_string()
}
pub struct Link {
    local: NodeKeyPair,
    pub(crate) remote: NodePublicKey,
    server: ServerConnInfo,
    url: Url,
}
pub(crate) fn validate_origin(origin: &str) -> Result<(Url, ServerConnInfo)> {
    let url = Url::parse(origin)?;
    ensure!(
        url.scheme() == "https"
            && url.path() == "/"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "expected HTTPS relay origin"
    );
    let server = ServerConnInfo::default_from_url(&url).context("invalid relay")?;
    Ok((url, server))
}
impl Link {
    pub fn new(route: &Route, id: &Identity) -> Result<Self> {
        let (url, server) = validate_origin(&route.server)?;
        let local = mailbox(id);
        let remote = route
            .key
            .parse::<NodePublicKey>()
            .map_err(|_| anyhow::anyhow!("invalid mailbox key"))?;
        ensure!(local.public != remote, "cannot relay to self");
        Ok(Self {
            local,
            remote,
            server,
            url,
        })
    }
    pub(crate) async fn connect(&self) -> Result<DefaultClient> {
        let (tls, _, _) = ts_derp::dial::dial_region_tls([&self.server])
            .await?
            .context("DERP unreachable")?;
        let client = ts_http_util::http1::connect(tls).await?;
        let resp = client
            .send(ts_http_util::make_upgrade_req(
                &self.url.join("derp")?,
                "DERP",
                None,
            )?)
            .await?;
        let stream = ts_http_util::do_upgrade(resp)
            .await
            .map_err(std::io::Error::other)?;
        Ok(DefaultClient::handshake(stream, &self.local).await?)
    }
    pub(crate) async fn session(
        &self,
        client: DefaultClient,
        out: &mut mpsc::Receiver<(NodePublicKey, Vec<u8>)>,
        members: &tokio::sync::watch::Receiver<Vec<(NodePublicKey, std::net::SocketAddr)>>,
        incoming: &mpsc::Sender<crate::engine::Input>,
    ) -> Result<()> {
        use tokio::time::{timeout, Duration};

        tracing::info!("Rust DERP handshake completed");
        let read = async {
            while !incoming.is_closed() {
                let (from, b) = timeout(Duration::from_secs(90), client.recv_one()).await??;
                let source = members
                    .borrow()
                    .iter()
                    .find(|(key, _)| key == &from)
                    .map(|(_, addr)| *addr);
                let Some(source) = source else { continue };
                if !b.is_empty() && b.len() <= 8192 {
                    incoming
                        .send(crate::engine::Input::Derp(source, b.as_ref().to_vec()))
                        .await
                        .context("engine stopped")?;
                }
            }
            Ok::<(), anyhow::Error>(())
        };
        let write = async {
            while let Some((target, b)) = out.recv().await {
                timeout(Duration::from_secs(10), client.send_one(target, &b)).await??;
            }
            Ok::<(), anyhow::Error>(())
        };
        tokio::select! {r=read=>r,r=write=>r}
    }
}
