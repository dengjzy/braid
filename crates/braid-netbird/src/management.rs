use crate::wire::*;
use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use braid_identity::netbird::{open, seal};
use ed25519_dalek::SigningKey;
use prost::Message;
use rand::{rngs::OsRng, RngCore};
use std::{io::Write, path::Path, time::Duration};
use tonic::{
    client::Grpc,
    codec::ProstCodec,
    transport::{ClientTlsConfig, Endpoint},
    Code, Request, Streaming,
};
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct Identity {
    pub private: Zeroizing<[u8; 32]>,
    pub public: String,
    pub auth: SigningKey,
}
impl Identity {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("rust-v1.key");
        let mut keys = Zeroizing::new([0u8; 64]);
        if path.try_exists()? {
            let saved = Zeroizing::new(std::fs::read(path)?);
            ensure!(saved.len() == 64, "invalid NetBird identity");
            keys.copy_from_slice(&saved);
        } else {
            OsRng.try_fill_bytes(keys.as_mut())?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            file.write_all(&keys[..])?;
            file.as_file().sync_all()?;
            file.persist_noclobber(path)?;
        }
        let private = Zeroizing::new(<[u8; 32]>::try_from(&keys[..32])?);
        let public = B64.encode(
            x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(*private)).as_bytes(),
        );
        let auth = SigningKey::from_bytes(keys[32..].try_into()?);
        Ok(Self {
            private,
            public,
            auth,
        })
    }
}
pub fn decode_key(s: &str) -> Result<[u8; 32]> {
    B64.decode(s)?
        .try_into()
        .map_err(|_| anyhow!("invalid NetBird key"))
}
pub struct Session {
    pub id: Identity,
    server: [u8; 32],
    stream: Streaming<Envelope>,
    pub login: Response,
}
fn unpack(e: Envelope, id: &Identity, server: [u8; 32]) -> Result<Response> {
    ensure!(
        e.key.is_empty() || decode_key(&e.key)? == server,
        "management server key changed"
    );
    Ok(Response::decode(&open(&e.body, server, *id.private)?[..])?)
}
impl Session {
    pub async fn start(id: Identity, host: &str, setup: &str, url: &str) -> Result<Self> {
        #[allow(deprecated)] // Match tonic’s TLS provider when both SDKs are linked.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut endpoint = Endpoint::from_shared(url.to_string())
            .context("bad management URL")?
            .connect_timeout(Duration::from_secs(10))
            .http2_keep_alive_interval(Duration::from_secs(30));
        let uri = endpoint.uri();
        ensure!(
            uri.path() == "/"
                && uri.query().is_none()
                && !uri
                    .authority()
                    .context("management host")?
                    .as_str()
                    .contains('@'),
            "invalid management URL"
        );
        if uri.scheme_str() == Some("https") {
            endpoint = endpoint.tls_config(ClientTlsConfig::new().with_webpki_roots())?
        } else {
            ensure!(
                uri.scheme_str() == Some("http") && uri.host() == Some("127.0.0.1"),
                "management requires HTTPS"
            )
        }
        let mut rpc = Grpc::new(endpoint.connect().await?);
        rpc.ready().await?;
        let key: Key = tokio::time::timeout(
            Duration::from_secs(8),
            rpc.unary(
                Request::new(Empty {}),
                "/management.ManagementService/GetServerKey".parse()?,
                ProstCodec::default(),
            ),
        )
        .await??
        .into_inner();
        let server = decode_key(&key.key)?;
        let pack = |bytes: Vec<u8>| -> Result<_> {
            Ok(Request::new(Envelope {
                key: id.public.clone(),
                body: seal(&bytes, server, *id.private)?,
            }))
        };
        let meta = Some(Meta {
            host: host.to_string(),
            os: std::env::consts::OS.into(),
            platform: std::env::consts::ARCH.into(),
            version: env!("CARGO_PKG_VERSION").into(),
        });
        let mut register = false;
        let login = loop {
            let login = Login {
                setup: if register {
                    setup.to_string()
                } else {
                    String::new()
                },
                meta: meta.clone(),
                keys: Some(Keys {
                    wg: id.public.as_bytes().to_vec(),
                    auth: id.auth.verifying_key().to_bytes().to_vec(),
                }),
            };
            rpc.ready().await?;
            match rpc
                .unary(
                    pack(login.encode_to_vec())?,
                    "/management.ManagementService/Login".parse()?,
                    ProstCodec::default(),
                )
                .await
            {
                Ok(resp) => break unpack(resp.into_inner(), &id, server)?,
                Err(s) if s.code() == Code::PermissionDenied && !register && !setup.is_empty() => {
                    register = true
                }
                Err(s) => anyhow::bail!("NetBird login failed ({:?})", s.code()),
            }
        };
        rpc.ready().await?;
        let stream = rpc
            .server_streaming(
                pack(SyncRequest { meta }.encode_to_vec())?,
                "/management.ManagementService/Sync".parse()?,
                ProstCodec::default(),
            )
            .await
            .map_err(|s| anyhow!("NetBird sync failed ({:?})", s.code()))?
            .into_inner();
        Ok(Self {
            id,
            server,
            stream,
            login,
        })
    }
    pub async fn next(&mut self) -> Result<Response> {
        let frame = self
            .stream
            .message()
            .await
            .map_err(|_| anyhow!("sync stopped"))?
            .context("NetBird sync closed")?;
        unpack(frame, &self.id, self.server)
    }
}

#[cfg(test)]
mod live {
    use super::*;
    #[tokio::test]
    #[ignore = "uses the public NetBird management service without registering"]
    async fn unregistered_identity() {
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load(dir.path()).unwrap();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            Session::start(
                id,
                "braid-unregistered-test",
                "",
                "https://api.netbird.io:443",
            ),
        )
        .await
        .unwrap();
        let err = result.err().expect("unexpected anonymous access");
        assert_eq!(err.to_string(), "NetBird login failed (PermissionDenied)");
    }
}
