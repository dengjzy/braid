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
#[derive(Clone)]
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
            && url.host_str().is_some_and(|host| !host.is_empty())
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
            loop {
                // `recv_one()` already consumes DERP control frames (KeepAlive, Ping, PeerGone)
                // in-band, so a quiet session with no peer data frames is healthy. Do not impose
                // an application-data read timeout here; rely on the server keepalive/transport
                // errors to detect a dead connection, while still stopping immediately when the
                // engine closes its input channel.
                let (from, b) = tokio::select! {
                    biased;
                    _ = incoming.closed() => return Ok(()),
                    result = client.recv_one() => result?,
                };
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
            #[allow(unreachable_code)]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_canonicalize_trailing_slashes_and_default_ports() {
        let expected = vec!["https://relay.example".to_owned()];
        assert_eq!(origins("https://relay.example", &[]).unwrap(), expected);
        assert_eq!(origins("https://relay.example/", &[]).unwrap(), expected);
        assert_eq!(origins("https://relay.example:443/", &[]).unwrap(), expected);
        assert_eq!(origins("https://RELAY.EXAMPLE/", &[]).unwrap(), expected);
    }

    #[test]
    fn origins_accept_up_to_three_distinct_origins_in_order() {
        let backups = vec![
            "https://backup1.example/".to_owned(),
            "https://backup2.example:8443".to_owned(),
        ];
        assert_eq!(
            origins("https://relay.example/", &backups).unwrap(),
            vec![
                "https://relay.example".to_owned(),
                "https://backup1.example".to_owned(),
                "https://backup2.example:8443".to_owned(),
            ]
        );
    }

    #[test]
    fn origins_reject_more_than_two_backups() {
        let backups = vec![
            "https://backup1.example".to_owned(),
            "https://backup2.example".to_owned(),
            "https://backup3.example".to_owned(),
        ];
        assert!(origins("https://relay.example", &backups).is_err());
    }

    #[test]
    fn origins_reject_duplicate_canonical_origins() {
        assert!(origins(
            "https://relay.example",
            &["https://relay.example/".to_owned()]
        )
        .is_err());
        assert!(origins(
            "https://relay.example/",
            &["https://relay.example:443".to_owned()]
        )
        .is_err());
        assert!(origins(
            "https://relay.example",
            &["https://RELAY.EXAMPLE/".to_owned()]
        )
        .is_err());
        assert!(origins(
            "https://relay.example",
            &[
                "https://backup.example".to_owned(),
                "https://backup.example/".to_owned(),
            ]
        )
        .is_err());
    }

    #[test]
    fn origins_reject_non_https_and_invalid_origins() {
        for invalid in [
            "",
            "relay.example",
            "http://relay.example",
            "ftp://relay.example",
            "https://relay.example/path",
            "https://relay.example//",
            "https://relay.example?query=1",
            "https://relay.example#fragment",
            "https://user:pass@relay.example",
            "https://",
        ] {
            assert!(
                origins(invalid, &[]).is_err(),
                "origin {invalid:?} should be rejected"
            );
            assert!(
                validate_origin(invalid).is_err(),
                "origin {invalid:?} should fail validation"
            );
        }
    }

    #[test]
    fn validate_origin_returns_normalized_url() {
        let (url, _) = validate_origin("https://RELAY.EXAMPLE:443/").unwrap();
        assert_eq!(url.as_str(), "https://relay.example/");
        assert_eq!(url.origin().ascii_serialization(), "https://relay.example");
    }
}
