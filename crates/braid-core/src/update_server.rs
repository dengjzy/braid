//! Serve locally verified artifacts to overlay peers, and fetch from announced seeds.

use crate::update::{valid_sha256, ReleaseStore, SignedReleaseManifest};
use anyhow::{anyhow, bail, ensure, Context, Result};
use ed25519_dalek::VerifyingKey;
use ipnet::Ipv4Net;
use sha2::{Digest, Sha256};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{sleep, timeout};

const MAX_HTTP_HEAD: usize = 8192;
const MAX_CONNECTIONS: usize = 32;
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(600);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

pub struct UpdateArtifactServer {
    addr: SocketAddr,
    manifests: watch::Sender<Arc<Vec<SignedReleaseManifest>>>,
    task: JoinHandle<()>,
}

impl UpdateArtifactServer {
    pub async fn bind(
        addr: SocketAddr,
        overlay: Ipv4Net,
        allow_loopback_peers: bool,
        store_dir: PathBuf,
    ) -> Result<Self> {
        ensure!(
            !addr.ip().is_unspecified() && allowed(addr.ip(), overlay, true),
            "artifact server must bind an overlay address"
        );
        let listener = TcpListener::bind(addr).await?;
        let addr = listener.local_addr()?;
        let (manifests, catalog) = watch::channel(Arc::new(Vec::new()));
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            let store_dir = Arc::new(store_dir);
            loop {
                tokio::select! {
                    result = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                        match result {
                            Ok((client, peer)) if allowed(peer.ip(), overlay, allow_loopback_peers) => {
                                let catalog = catalog.clone();
                                let dir = store_dir.clone();
                                connections.spawn(async move {
                                    let _ = timeout(TRANSFER_TIMEOUT, serve(client, &dir, catalog)).await;
                                });
                            }
                            Ok(_) => {}
                            Err(error) => {
                                tracing::warn!(%error, "artifact listener accept failed");
                                sleep(Duration::from_millis(100)).await;
                            }
                        }
                    }
                    _ = connections.join_next(), if !connections.is_empty() => {}
                }
            }
        });
        Ok(Self {
            addr,
            manifests,
            task,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Replace the catalog with trusted, locally verified entries from ReleaseStore::scan.
    pub(crate) fn set_manifests(&self, manifests: Vec<SignedReleaseManifest>) {
        self.manifests.send_replace(Arc::new(manifests));
    }

    pub async fn shutdown(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Drop for UpdateArtifactServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn allowed(ip: IpAddr, overlay: Ipv4Net, allow_loopback: bool) -> bool {
    let ip = ip.to_canonical();
    (ip.is_loopback() && allow_loopback) || matches!(ip, IpAddr::V4(ip) if overlay.contains(&ip))
}

// Keep the reader around after parsing headers, because the first body bytes may already
// be buffered. The take limit bounds memory even for a single unterminated header line.
async fn read_head(reader: &mut BufReader<TcpStream>) -> Result<String> {
    timeout(HEADER_TIMEOUT, async {
        let mut head = Vec::new();
        let mut bounded = reader.take(MAX_HTTP_HEAD as u64);
        while head.len() < MAX_HTTP_HEAD {
            let n = bounded.read_until(b'\n', &mut head).await?;
            ensure!(n >= 2 && head.ends_with(b"\r\n"), "invalid HTTP header");
            if n == 2 {
                return String::from_utf8(head).context("invalid HTTP header encoding");
            }
        }
        bail!("HTTP headers too large")
    })
    .await
    .context("HTTP header timed out")?
}

async fn send_head(stream: &mut TcpStream, status: &str, mime: &str, len: u64) -> Result<()> {
    stream.write_all(format!(
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
    ).as_bytes()).await?;
    Ok(())
}

async fn serve(
    stream: TcpStream,
    dir: &Path,
    catalog: watch::Receiver<Arc<Vec<SignedReleaseManifest>>>,
) -> Result<()> {
    let mut reader = BufReader::new(stream);
    let head = read_head(&mut reader).await?;
    let mut stream = reader.into_inner();
    let mut fields = head.lines().next().unwrap_or_default().split(' ');
    let (Some("GET"), Some(path), Some("HTTP/1.1"), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return send_head(&mut stream, "400 Bad Request", "text/plain", 0).await;
    };
    let manifests = catalog.borrow().clone();
    if path == "/v1/manifests" {
        let json = serde_json::to_vec(manifests.as_ref())?;
        send_head(&mut stream, "200 OK", "application/json", json.len() as u64).await?;
        stream.write_all(&json).await?;
        return Ok(());
    }
    let Some(manifest) = path
        .strip_prefix("/v1/artifacts/")
        .filter(|digest| valid_sha256(digest))
        .and_then(|digest| manifests.iter().find(|m| m.sha256 == digest))
    else {
        return send_head(&mut stream, "404 Not Found", "text/plain", 0).await;
    };
    let path = dir.join(format!("{}.bin", manifest.sha256));
    let Ok(file) = open_artifact(&path, manifest.size).await else {
        return send_head(&mut stream, "404 Not Found", "text/plain", 0).await;
    };
    send_head(
        &mut stream,
        "200 OK",
        "application/octet-stream",
        manifest.size,
    )
    .await?;
    tokio::io::copy(&mut file.take(manifest.size), &mut stream).await?;
    Ok(())
}

async fn open_artifact(path: &Path, expected_size: u64) -> Result<File> {
    let metadata = tokio::fs::symlink_metadata(path).await?;
    ensure!(
        metadata.is_file() && metadata.len() == expected_size,
        "invalid artifact file"
    );
    let file = File::open(path).await?;
    let opened = file.metadata().await?;
    ensure!(
        opened.is_file() && opened.len() == expected_size,
        "artifact file changed"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            metadata.dev() == opened.dev() && metadata.ino() == opened.ino(),
            "artifact replaced"
        );
    }
    Ok(file)
}

/// Try the seed addresses in the caller's preferred order. Only a complete, authenticated
/// artifact is published. Each failed or cancelled transfer drops its private temporary file.
pub async fn fetch_artifact(
    store: &ReleaseStore,
    manifest: &SignedReleaseManifest,
    trusted_signers: &[VerifyingKey],
    seeds: &[SocketAddr],
) -> Result<()> {
    manifest.verify(trusted_signers)?;
    tokio::fs::create_dir_all(store.dir()).await?;
    let mut failure = anyhow!("no online seed for release {}", manifest.sha256);
    for seed in seeds {
        match timeout(TRANSFER_TIMEOUT, fetch_one(store.dir(), manifest, *seed)).await {
            Ok(Ok(file)) => {
                let publisher = ReleaseStore::new(store.dir());
                let signed = manifest.clone();
                return tokio::task::spawn_blocking(move || {
                    publisher.commit_verified(file, &signed)
                })
                .await
                .context("publishing fetched artifact")?;
            }
            Ok(Err(err)) => failure = err.context(format!("fetch from {seed}")),
            Err(_) => failure = anyhow!("artifact transfer from {seed} timed out"),
        }
    }
    Err(failure)
}

async fn fetch_one(
    dir: &Path,
    manifest: &SignedReleaseManifest,
    seed: SocketAddr,
) -> Result<NamedTempFile> {
    let mut stream = timeout(HEADER_TIMEOUT, TcpStream::connect(seed)).await??;
    let request = format!(
        "GET /v1/artifacts/{} HTTP/1.1\r\nHost: {seed}\r\nConnection: close\r\n\r\n",
        manifest.sha256
    );
    stream.write_all(request.as_bytes()).await?;
    let mut reader = BufReader::new(stream);
    let head = read_head(&mut reader).await?;
    let mut lines = head.lines();
    let mut status = lines.next().unwrap_or_default().split(' ');
    ensure!(
        status.next() == Some("HTTP/1.1") && status.next() == Some("200"),
        "seed rejected artifact request"
    );
    let mut length = None;
    for line in lines.take_while(|line| !line.is_empty()) {
        let (name, value) = line
            .split_once(':')
            .context("invalid HTTP response header")?;
        ensure!(
            !name.eq_ignore_ascii_case("Transfer-Encoding"),
            "unsupported artifact transfer encoding"
        );
        if name.eq_ignore_ascii_case("Content-Length") {
            ensure!(length.is_none(), "duplicate Content-Length");
            let value = value.trim();
            ensure!(
                value.bytes().all(|b| b.is_ascii_digit()),
                "invalid Content-Length"
            );
            length = Some(value.parse::<u64>()?);
        }
    }
    ensure!(
        length == Some(manifest.size),
        "artifact Content-Length differs from manifest"
    );
    let dir = dir.to_owned();
    let (file, mut writer) = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
        let file = NamedTempFile::new_in(dir)?;
        let writer = File::from_std(file.reopen()?);
        Ok((file, writer))
    })
    .await??;
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut chunk = vec![0; 64 * 1024];
    while size < manifest.size {
        let n = timeout(IDLE_TIMEOUT, reader.read(&mut chunk)).await??;
        if n == 0 {
            break;
        }
        size += n as u64;
        ensure!(size <= manifest.size, "artifact larger than signed size");
        hash.update(&chunk[..n]);
        writer.write_all(&chunk[..n]).await?;
    }
    // Content-Length frames the response. Reject extra bytes read with this body,
    // and allow a seed to keep a correctly framed HTTP/1.1 connection open.
    ensure!(size == manifest.size, "incomplete artifact");
    ensure!(
        reader.buffer().is_empty(),
        "artifact larger than signed size"
    );
    ensure!(
        hex::encode(hash.finalize()) == manifest.sha256,
        "artifact SHA-256 mismatch"
    );
    writer.flush().await?;
    drop(writer);
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;
    use crate::update::{ComponentKind, ReleaseSpec};

    fn fixture(data: &[u8]) -> (Identity, SignedReleaseManifest) {
        let signer = Identity::from_seed([13; 32]);
        let manifest = SignedReleaseManifest::sign(
            &signer,
            &ReleaseSpec {
                component: ComponentKind::Tailscale,
                target: "darwin-arm64".into(),
                semver: "1.0.0".into(),
                rank: 1,
                proto_abi: 1,
                notes: None,
            },
            hex::encode(Sha256::digest(data)),
            data.len() as u64,
            1,
        )
        .unwrap();
        (signer, manifest)
    }

    async fn response_from(addr: SocketAddr, path: &str) -> String {
        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(format!("GET {path} HTTP/1.1\r\nHost: test\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        response
    }

    #[tokio::test]
    async fn artifact_routes_only_expose_the_trusted_catalog() {
        let overlay = "10.173.0.0/16".parse().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let addr = "127.0.0.1:0".parse().unwrap();
        assert!(!allowed("192.0.2.5".parse().unwrap(), overlay, true));
        assert!(allowed("10.173.0.4".parse().unwrap(), overlay, false));
        // A loopback-only listener with the production source policy rejects localhost.
        let guarded = UpdateArtifactServer::bind(addr, overlay, false, temp.path().into())
            .await
            .unwrap();
        let mut denied = TcpStream::connect(guarded.local_addr()).await.unwrap();
        let _ = denied
            .write_all(b"GET /v1/manifests HTTP/1.1\r\n\r\n")
            .await;
        let mut first_byte = [0];
        assert!(matches!(
            timeout(Duration::from_secs(2), denied.read(&mut first_byte))
                .await
                .unwrap(),
            Ok(0) | Err(_)
        ));
        guarded.shutdown().await;
        assert!(UpdateArtifactServer::bind(
            "0.0.0.0:0".parse().unwrap(),
            overlay,
            true,
            temp.path().into()
        )
        .await
        .is_err());
        let server = UpdateArtifactServer::bind(addr, overlay, true, temp.path().into())
            .await
            .unwrap();
        let (_, manifest) = fixture(b"signed executable");
        let file = temp.path().join(format!("{}.bin", manifest.sha256));
        std::fs::write(&file, b"signed executable").unwrap();
        let path = format!("/v1/artifacts/{}", manifest.sha256);
        let addr = server.local_addr();
        for invalid in [
            &path,
            "/v1/artifacts/../../identity.key",
            "/v1/artifacts/abc",
        ] {
            assert!(response_from(addr, invalid)
                .await
                .starts_with("HTTP/1.1 404"));
        }
        server.set_manifests(vec![manifest.clone()]);
        let listing = response_from(addr, "/v1/manifests").await;
        let manifests: Vec<SignedReleaseManifest> =
            serde_json::from_str(listing.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(manifests, [manifest]);
        assert!(response_from(addr, &path)
            .await
            .ends_with("\r\n\r\nsigned executable"));
        #[cfg(unix)]
        {
            std::fs::rename(&file, temp.path().join("private")).unwrap();
            std::os::unix::fs::symlink("private", &file).unwrap();
            assert!(response_from(addr, &path).await.starts_with("HTTP/1.1 404"));
        }
        let mut pending = TcpStream::connect(addr).await.unwrap();
        pending
            .write_all(b"GET /v1/manifests HTTP/1.1\r\n")
            .await
            .unwrap();
        server.shutdown().await;
        let replacement = UpdateArtifactServer::bind(addr, overlay, true, temp.path().into())
            .await
            .unwrap();
        assert!(response_from(addr, "/v1/manifests")
            .await
            .ends_with("\r\n\r\n[]"));
        let mut data = [0];
        let closed = timeout(Duration::from_secs(2), pending.read(&mut data))
            .await
            .unwrap();
        assert!(matches!(closed, Ok(0) | Err(_)));
        replacement.shutdown().await;
    }

    async fn seed(response: Vec<u8>) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut reader = BufReader::new(listener.accept().await.unwrap().0);
            read_head(&mut reader).await.unwrap();
            reader.into_inner().write_all(&response).await.unwrap();
        });
        addr
    }

    #[tokio::test]
    async fn fetch_completes_at_content_length_on_a_persistent_connection() {
        let root = tempfile::tempdir().unwrap();
        let store = ReleaseStore::new(root.path());
        let (signer, manifest) = fixture(b"braid");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let seed = listener.local_addr().unwrap();
        let (finish, done) = tokio::sync::oneshot::channel();
        let responder =
            tokio::spawn(async move {
                let mut client = BufReader::new(listener.accept().await.unwrap().0);
                read_head(&mut client).await.unwrap();
                client.get_mut().write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: keep-alive\r\n\r\nbraid"
            ).await.unwrap();
                done.await.unwrap();
            });
        timeout(
            Duration::from_secs(3),
            fetch_artifact(&store, &manifest, &[signer.public_key()], &[seed]),
        )
        .await
        .unwrap()
        .unwrap();
        finish.send(()).unwrap();
        responder.await.unwrap();
    }

    #[tokio::test]
    async fn fetch_rejects_forged_or_truncated_data_and_retries_the_next_seed() {
        let root = tempfile::tempdir().unwrap();
        let store = ReleaseStore::new(root.path().to_path_buf());
        let (signer, manifest) = fixture(b"braid");
        let trusted = [signer.public_key()];
        let prefix = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n";
        for response in [
            format!("{prefix}wrong"),
            format!("{prefix}bra"),
            format!("{prefix}braids"),
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nbr".into(),
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 3\r\n\r\nbraid".into(),
        ] {
            let bad = seed(response.into_bytes()).await;
            assert!(fetch_artifact(&store, &manifest, &trusted, &[bad])
                .await
                .is_err());
            assert_eq!(std::fs::read_dir(store.dir()).unwrap().count(), 0);
        }
        let bad = seed(format!("{prefix}wrong").into_bytes()).await;
        let good = seed(format!("{prefix}braid").into_bytes()).await;
        assert!(fetch_artifact(&store, &manifest, &[], &[good])
            .await
            .is_err());
        fetch_artifact(&store, &manifest, &trusted, &[bad, good])
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(store.dir().join(format!("{}.bin", manifest.sha256))).unwrap(),
            b"braid"
        );
        assert_eq!(std::fs::read_dir(store.dir()).unwrap().count(), 2);
    }
}
