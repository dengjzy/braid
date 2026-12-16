//! Exchange ICE credentials and candidates inside authenticated NetBird signals.
use crate::{
    management::{decode_key, Identity},
    wire::{Host, Offer, Signal},
};
use anyhow::{ensure, Context, Result};
use braid_identity::netbird::{open, seal};
use ed25519_dalek::Signer;
use prost::Message;
use std::{
    collections::HashSet,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;
use tonic::{
    client::Grpc,
    codec::ProstCodec,
    transport::{Channel, ClientTlsConfig, Endpoint},
    Request,
};

#[derive(Clone)]
struct Client {
    rpc: Grpc<Channel>,
    id: Identity,
    host: String,
    token: Vec<u8>,
    relay: String,
}
impl Client {
    fn authorize<T>(&self, request: &mut Request<T>) -> Result<()> {
        if self.token.is_empty() {
            return Ok(());
        }
        let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let mut proof = b"netbird-peer-auth-proof-v1".to_vec();
        proof.push(2);
        proof.extend(u16::try_from(self.token.len())?.to_be_bytes());
        proof.extend(&self.token);
        proof.extend(ts.to_be_bytes());
        proof.push(u8::try_from(self.host.len())?);
        proof.extend(self.host.as_bytes());
        let md = request.metadata_mut();
        md.insert_bin(
            "x-netbird-auth-token-bin",
            tonic::metadata::MetadataValue::from_bytes(&self.token),
        );
        md.insert_bin(
            "x-netbird-auth-sig-bin",
            tonic::metadata::MetadataValue::from_bytes(&self.id.auth.sign(&proof).to_bytes()),
        );
        md.insert("x-netbird-auth-ts", ts.to_string().parse()?);
        md.insert("x-netbird-auth-host", self.host.parse()?);
        Ok(())
    }
    async fn send(&mut self, peer: &str, kind: i32, credentials: String) -> Result<()> {
        let offer = Offer {
            kind,
            credentials,
            version: env!("CARGO_PKG_VERSION").into(),
            sender: decode_key(&self.id.public)?.to_vec(),
            relay: self.relay.clone(),
        };
        let body = seal(&offer.encode_to_vec(), decode_key(peer)?, *self.id.private)?;
        let mut request = Request::new(Signal {
            key: self.id.public.clone(),
            remote: peer.to_owned(),
            body,
        });
        self.authorize(&mut request)?;
        self.rpc.ready().await?;
        let _: tonic::Response<Signal> = self
            .rpc
            .unary(
                request,
                "/signalexchange.SignalExchange/Send".parse()?,
                ProstCodec::default(),
            )
            .await?;
        Ok(())
    }
    fn decode(&self, s: &Signal) -> Result<Offer> {
        let peer = decode_key(&s.key)?;
        let decoded = open(&s.body, peer, *self.id.private)?;
        let offer = Offer::decode(&decoded[..])?;
        ensure!(
            offer.kind <= 2
                && offer.kind >= 0
                && offer.sender == peer
                && s.remote == self.id.public
                && offer.credentials.len() < 1024,
            "bad signal"
        );
        Ok(offer)
    }
}
pub async fn run(
    id: Identity,
    server: Host,
    token: Vec<u8>,
    relay: String,
    candidates: Vec<is::Candidate>,
    updates: tokio::sync::mpsc::Sender<crate::ice::Update>,
    mut keys: watch::Receiver<HashSet<String>>,
) -> Result<()> {
    let uri = if server.uri.contains("://") {
        server.uri
    } else {
        format!(
            "{}://{}",
            if server.protocol == 3 {
                "https"
            } else {
                "http"
            },
            server.uri
        )
    };
    let mut endpoint = Endpoint::from_shared(uri)?
        .connect_timeout(Duration::from_secs(8))
        .http2_keep_alive_interval(Duration::from_secs(30));
    let host = endpoint
        .uri()
        .host()
        .context("signal host")?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if endpoint.uri().scheme_str() == Some("https") {
        endpoint = endpoint.tls_config(ClientTlsConfig::new().with_webpki_roots())?
    } else {
        ensure!(
            host == "127.0.0.1" && endpoint.uri().scheme_str() == Some("http"),
            "signal requires HTTPS"
        )
    }
    let mut client = Client {
        rpc: Grpc::new(endpoint.connect().await?),
        host,
        id,
        token,
        relay,
    };
    let mut request = Request::new(futures_util::stream::pending::<Signal>());
    request
        .metadata_mut()
        .insert("x-wiretrustee-peer-id", client.id.public.parse()?);
    client.authorize(&mut request)?;
    client.rpc.ready().await?;
    let mut stream: tonic::Streaming<Signal> = client
        .rpc
        .streaming(
            request,
            "/signalexchange.SignalExchange/ConnectStream".parse()?,
            ProstCodec::default(),
        )
        .await?
        .into_inner();

    let mut locals = std::collections::HashMap::<String, is::IceCreds>::new();
    let mut refresh = tokio::time::interval(Duration::from_secs(60));
    loop {
        let targets = tokio::select! {
          _=refresh.tick()=>keys.borrow().iter().cloned().map(|key|(key,0)).collect::<Vec<_>>(),
          changed=keys.changed()=>{changed?;locals.retain(|key,_|keys.borrow().contains(key));refresh.reset_immediately();continue},
          msg=stream.message()=>{
             let msg=msg?.context("signal closed")?;
             if !keys.borrow().contains(&msg.key){continue}
             let Ok(body)=client.decode(&msg) else{continue};
             let answer=body.kind==0;
             if !candidates.is_empty(){
              let local=locals.entry(msg.key.clone()).or_insert_with(is::IceCreds::new);
              updates.send((msg.key.clone(),local.clone(),body)).await?;
             }
             if !answer{continue}
             vec![(msg.key,1)]
          }
        };
        use futures_util::StreamExt;
        let offers = targets
            .into_iter()
            .map(|(peer, kind)| {
                let cred = locals.entry(peer.clone()).or_insert_with(is::IceCreds::new);
                let payload = if candidates.is_empty() {
                    ":".into()
                } else {
                    format!("{}:{}", cred.ufrag, cred.pass)
                };
                (peer, kind, payload)
            })
            .collect::<Vec<_>>();
        futures_util::stream::iter(offers)
            .for_each_concurrent(8, |(peer, kind, payload)| {
                let mut client = client.clone();
                let candidates = &candidates;
                async move {
                    let _ = tokio::time::timeout(Duration::from_secs(4), async {
                        client.send(&peer, kind, payload).await?;
                        for c in candidates {
                            client
                                .send(
                                    &peer,
                                    2,
                                    c.to_sdp_string().trim_start_matches("candidate:").into(),
                                )
                                .await?;
                        }
                        Ok::<_, anyhow::Error>(())
                    })
                    .await;
                }
            })
            .await;
    }
}
