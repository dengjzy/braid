//! Signed release discovery. A feed can point only at a sibling content-addressed
//! artifact. Trust, channel selection and the decision to install stay local.
use super::store::{open_no_follow, read_json, write_json};
use super::{parse_semver, ComponentKind, ReleaseStore, SignedReleaseManifest};
use crate::config::DriverKind;
use crate::crypto::unix_time_ms;
use crate::identity::{parse_public_key, Identity};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use reqwest::{header, Client, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::NamedTempFile;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::{Host, Url};

const MAX_INDEX: usize = 32 * 1024;
const DAY: u64 = 86_400_000;
const CLOCK_SKEW: u64 = 5 * 60_000;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseChannel {
    #[default]
    Stable,
    Beta,
    Preview,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ReleasePolicy {
    pub channel: ReleaseChannel,
    pub drivers: Vec<DriverKind>,
    pub minimum_version: String,
    pub expires_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

impl ReleasePolicy {
    pub(super) fn validate(&self, m: &SignedReleaseManifest) -> Result<()> {
        ensure!(
            m.component == ComponentKind::Core && m.rank > 0,
            "expected ranked core release"
        );
        ensure!(
            self.drivers.contains(&DriverKind::Direct)
                && self.drivers.iter().collect::<BTreeSet<_>>().len() == self.drivers.len(),
            "release must include direct and must not repeat drivers"
        );
        ensure!(
            parse_semver(&self.minimum_version)? <= parse_semver(&m.semver)?,
            "invalid minimum version"
        );
        ensure!(
            self.expires_ms > m.created_ms && self.expires_ms - m.created_ms <= 366 * DAY,
            "invalid release lifetime"
        );
        if let Some(commit) = &self.commit {
            ensure!(
                (7..=64).contains(&commit.len()) && commit.bytes().all(|c| c.is_ascii_hexdigit()),
                "invalid commit ID"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SignedIndex {
    pub schema: u8,
    pub sequence: u64,
    pub created_ms: u64,
    pub expires_ms: u64,
    pub signer_pubkey: String,
    pub releases: Vec<SignedReleaseManifest>,
    pub signature: String,
}

impl SignedIndex {
    /// Sign exactly the typed fields, in declaration order, with an empty signature field.
    fn transcript(&self) -> Result<Vec<u8>> {
        let mut copy = self.clone();
        copy.signature.clear();
        let mut bytes = b"braid-index-v1\0".to_vec();
        serde_json::to_writer(&mut bytes, &copy)?;
        Ok(bytes)
    }

    pub fn sign(
        identity: &Identity,
        sequence: u64,
        expires_ms: u64,
        releases: Vec<SignedReleaseManifest>,
    ) -> Result<Self> {
        let now = unix_time_ms();
        let mut index = Self {
            schema: 1,
            sequence,
            created_ms: now,
            expires_ms,
            signer_pubkey: identity.public_key_string(),
            releases,
            signature: String::new(),
        };
        index.signature = STANDARD.encode(identity.sign(&index.transcript()?).to_bytes());
        index.verify(&[identity.public_key()], now)?;
        Ok(index)
    }

    pub fn verify(&self, trusted: &[VerifyingKey], now: u64) -> Result<()> {
        ensure!(
            self.schema == 1 && self.sequence > 0,
            "unsupported index schema or sequence"
        );
        ensure!(
            self.created_ms <= now.saturating_add(CLOCK_SKEW)
                && self.expires_ms > now
                && self.expires_ms > self.created_ms
                && self.expires_ms - self.created_ms <= 90 * DAY,
            "index expired or outside its validity window"
        );
        ensure!(
            self.releases.len() <= 24 && serde_json::to_vec_pretty(self)?.len() <= MAX_INDEX,
            "release index too large"
        );
        let key = parse_public_key(&self.signer_pubkey)?;
        ensure!(trusted.contains(&key), "untrusted index signer");
        let sig = Signature::from_slice(&STANDARD.decode(&self.signature)?)?;
        key.verify_strict(&self.transcript()?, &sig)
            .context("invalid release index signature")?;
        let mut digests = BTreeSet::new();
        for m in &self.releases {
            m.verify(trusted)?;
            let policy = m
                .policy
                .as_ref()
                .context("indexed releases require signed compatibility metadata")?;
            ensure!(
                m.created_ms <= self.created_ms.saturating_add(CLOCK_SKEW)
                    && policy.expires_ms >= self.expires_ms,
                "release lifetime does not cover the index"
            );
            ensure!(digests.insert(&m.sha256), "duplicate artifact in index");
        }
        Ok(())
    }

    pub fn publish(&self, store: &ReleaseStore) -> Result<()> {
        let path = store.dir().join("index.json");
        if path.try_exists()? {
            let previous: SignedIndex = read_json(&path)?;
            self.check_sequence(&previous)?;
        }
        write_json(&path, self)
    }

    fn check_sequence(&self, old: &Self) -> Result<()> {
        ensure!(
            self.sequence > old.sequence || self == old,
            "index sequence regressed or was reused"
        );
        Ok(())
    }

    pub(crate) fn allows(&self, manifest: &SignedReleaseManifest, now: u64) -> bool {
        self.expires_ms > now
            && self.created_ms <= now.saturating_add(CLOCK_SKEW)
            && self.releases.iter().any(|m| m == manifest)
    }
}

pub(crate) fn feed_url(value: &str) -> Result<Url> {
    ensure!(
        value.len() <= 2048 && !value.chars().any(char::is_whitespace),
        "invalid update feed URL"
    );
    let url = Url::parse(value).map_err(|_| anyhow::anyhow!("invalid update feed URL"))?;
    let local = match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    ensure!(url.has_host() && (url.scheme() == "https" || (url.scheme() == "http" && local))
        && url.username().is_empty() && url.password().is_none()
        && url.query().is_none() && url.fragment().is_none() && !url.path().ends_with('/'),
        "use an HTTPS index URL without credentials, query or fragment (HTTP only on numeric loopback)");
    Ok(url)
}

fn cache_path(state: &Path, url: &Url) -> PathBuf {
    state.join(format!(
        "index-{}.json",
        hex::encode(Sha256::digest(url.as_str().as_bytes()))
    ))
}

pub(crate) fn index_cache(
    state: &Path,
    url: &Url,
    trusted: &[VerifyingKey],
) -> Result<Option<SignedIndex>> {
    let path = cache_path(state, url);
    if !path.try_exists()? {
        return Ok(None);
    }
    let saved: SignedIndex = read_json(&path)?;
    saved.verify(trusted, unix_time_ms())?;
    Ok(Some(saved))
}

/// The verified index itself is the durable sequence watermark. An expired file
/// still protects against replay. Never replace it with an older or different tie.
pub(crate) fn save_index(
    state: &Path,
    url: &Url,
    index: &SignedIndex,
    trusted: &[VerifyingKey],
) -> Result<()> {
    index.verify(trusted, unix_time_ms())?;
    fs::create_dir_all(state)?;
    let path = cache_path(state, url);
    let lock = open_no_follow(
        &state.join(".index.lock"),
        fs::OpenOptions::new().create(true).append(true),
    )?;
    lock.try_lock()
        .context("another index check is in progress")?;
    if path.try_exists()? {
        let previous: SignedIndex = read_json(&path)?;
        index.check_sequence(&previous)?;
        if *index == previous {
            return Ok(());
        }
    }
    write_json(&path, index)
}

fn client() -> Result<Client> {
    // Use the same provider as the embedded transports, also for minimal builds.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    Ok(Client::builder()
        .use_rustls_tls()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .no_gzip()
        .no_deflate()
        .no_brotli()
        .no_zstd()
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(Duration::from_secs(12))
        .build()?)
}

pub(crate) async fn fetch_index(url: &Url) -> Result<SignedIndex> {
    let mut response = client()?
        .get(url.clone())
        .header(header::ACCEPT_ENCODING, "identity")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .context("index request failed")?;
    ensure!(
        response.status() == StatusCode::OK,
        "index server returned HTTP {}",
        response.status().as_u16()
    );
    ensure!(
        response
            .content_length()
            .is_none_or(|n| n <= MAX_INDEX as u64),
        "release index too large"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .context("index transfer interrupted")?
    {
        ensure!(
            bytes.len().saturating_add(chunk.len()) <= MAX_INDEX,
            "release index too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid index document"))
}

/// A partial download is untrusted. Copy and hash it into a new private file,
/// accept only the exact requested range, and verify all bytes before publishing.
pub(crate) async fn fetch_indexed_artifact(
    store: &ReleaseStore,
    url: &Url,
    index: &SignedIndex,
    m: &SignedReleaseManifest,
    trusted: &[VerifyingKey],
    kib_per_sec: u32,
) -> Result<()> {
    index.verify(trusted, unix_time_ms())?;
    ensure!(
        index.allows(m, unix_time_ms()),
        "release missing from current index"
    );
    m.check_installable(trusted)?;
    fs::create_dir_all(store.dir())?;
    let endpoint = url.join(&format!("{}.bin", m.sha256))?;
    let partial = store.dir().join(format!(".{}.part", m.sha256));
    let mut temp = NamedTempFile::new_in(store.dir())?;
    let mut hash = Sha256::new();
    let mut offset = 0;
    if let Ok(meta) = partial.symlink_metadata() {
        ensure!(meta.is_file(), "invalid partial download");
        if meta.len() < m.size {
            let mut previous = tokio::fs::File::from_std(open_no_follow(
                &partial,
                fs::OpenOptions::new().read(true),
            )?);
            let mut dest = tokio::fs::File::from_std(temp.reopen()?);
            let mut buf = vec![0; 64 * 1024];
            loop {
                let n = previous.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                offset += n as u64;
                ensure!(offset < m.size, "partial download changed");
                hash.update(&buf[..n]);
                dest.write_all(&buf[..n]).await?;
            }
            dest.flush().await?;
        }
    }
    let mut request = client()?
        .get(endpoint)
        .header(header::ACCEPT_ENCODING, "identity");
    if offset != 0 {
        request = request.header(header::RANGE, format!("bytes={offset}-"));
    }
    let mut response = request
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("artifact request failed"))?;
    match response.status() {
        StatusCode::OK if offset > 0 => {
            temp = NamedTempFile::new_in(store.dir())?;
            offset = 0;
            hash = Sha256::new();
        }
        StatusCode::OK => {}
        StatusCode::PARTIAL_CONTENT if offset > 0 => {
            let range = format!("bytes {offset}-{}/{}", m.size - 1, m.size);
            ensure!(
                response
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .is_some_and(|h| h == range.as_str()),
                "unexpected artifact range"
            );
        }
        status => anyhow::bail!("artifact server returned HTTP {}", status.as_u16()),
    }
    ensure!(
        response
            .content_length()
            .is_none_or(|n| n == m.size - offset),
        "unexpected artifact size"
    );
    let mut output = tokio::fs::File::from_std(temp.reopen()?);
    tokio::io::AsyncSeekExt::seek(&mut output, std::io::SeekFrom::Start(offset)).await?;
    let mut size = offset;
    let started = tokio::time::Instant::now();
    let transfer = async {
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow::anyhow!("artifact transfer interrupted"))?
        {
            ensure!(
                chunk.len() as u64 <= m.size - size,
                "artifact exceeds signed length"
            );
            size += chunk.len() as u64;
            hash.update(&chunk);
            output.write_all(&chunk).await?;
            if kib_per_sec > 0 {
                let elapsed =
                    Duration::from_secs_f64((size - offset) as f64 / (kib_per_sec as f64 * 1024.0));
                tokio::time::sleep_until(started + elapsed).await;
            }
        }
        ensure!(size == m.size, "artifact transfer incomplete");
        Ok::<_, anyhow::Error>(())
    };
    let allowance = if kib_per_sec == 0 {
        0
    } else {
        (m.size - offset) / (kib_per_sec as u64 * 1024)
    };
    let result = tokio::time::timeout(Duration::from_secs(300 + allowance), transfer)
        .await
        .context("artifact transfer timed out")
        .and_then(|r| r);
    output.flush().await?;
    drop(output);
    if let Err(error) = result {
        if size > offset && size < m.size {
            temp.persist(&partial)?;
        }
        return Err(error);
    }
    let _ = fs::remove_file(&partial);
    ensure!(
        hex::encode(hash.finalize()) == m.sha256,
        "artifact SHA-256 mismatch"
    );
    index.verify(trusted, unix_time_ms())?;
    store.commit_verified(temp, m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::{current_target, ReleaseSpec};
    use tokio::net::TcpListener;

    fn package(key: &Identity, bytes: &[u8]) -> SignedReleaseManifest {
        let spec = ReleaseSpec {
            component: ComponentKind::Core,
            target: current_target().into(),
            semver: "1.0.0".into(),
            rank: 8,
            proto_abi: 1,
            notes: Some("release notes".into()),
        };
        let policy = ReleasePolicy {
            channel: ReleaseChannel::Stable,
            drivers: vec![DriverKind::Direct],
            minimum_version: "0.1.0".into(),
            expires_ms: unix_time_ms() + 10 * DAY,
            commit: Some("123abcd".into()),
        };
        SignedReleaseManifest::sign_with_policy(
            key,
            &spec,
            hex::encode(Sha256::digest(bytes)),
            bytes.len() as u64,
            unix_time_ms(),
            Some(policy),
        )
        .unwrap()
    }

    #[test]
    fn rejects_unsafe_feed_sources() {
        for url in [
            "file:///home/index.json",
            "http://example.org/i",
            "http://localhost/i",
            "https://user:secret@example.org/i",
            "https://example.org/i?key=secret",
            "https://example.org/i#x",
            "https://example.org/",
        ] {
            assert!(feed_url(url).is_err(), "{url}");
        }
        for url in [
            "https://example.org/index.json",
            "http://127.0.0.1:6553/index.json",
            "http://[::1]/index.json",
        ] {
            assert!(feed_url(url).is_ok());
        }
    }

    #[test]
    fn signatures_expiry_and_sequence_survive_restart_and_revoke() {
        let dir = tempfile::tempdir().unwrap();
        let url = feed_url("https://example.org/index.json").unwrap();
        let key = Identity::generate();
        let keys = [key.public_key()];
        let now = unix_time_ms();
        let m = package(&key, b"binary");
        let signed =
            |sequence| SignedIndex::sign(&key, sequence, now + DAY, vec![m.clone()]).unwrap();
        let mut index = signed(9);
        assert!(index.verify(&keys, now + DAY).is_err());
        assert!(index.verify(&[], now).is_err());
        save_index(dir.path(), &url, &index, &keys).unwrap();
        assert_eq!(
            index_cache(dir.path(), &url, &keys).unwrap(),
            Some(index.clone())
        );
        assert!(index_cache(dir.path(), &url, &[]).is_err());
        save_index(dir.path(), &url, &index, &keys).unwrap();
        assert!(save_index(dir.path(), &url, &signed(8), &keys).is_err());
        let reused = SignedIndex::sign(&key, 9, now + DAY, vec![]).unwrap();
        assert!(save_index(dir.path(), &url, &reused, &keys).is_err());
        index.sequence += 1;
        assert!(save_index(dir.path(), &url, &index, &keys).is_err());
        let mut changed = m.clone();
        changed.policy.as_mut().unwrap().channel = ReleaseChannel::Preview;
        assert!(changed.verify(&keys).is_err());
        assert!(SignedIndex::sign(&key, 11, now + DAY, vec![changed]).is_err());
        assert!(SignedIndex::sign(&key, 11, now + 20 * DAY, vec![m.clone()]).is_err());
        save_index(dir.path(), &url, &signed(10), &keys).unwrap();
    }

    async fn serve_once(
        code: &str,
        headers: &str,
        body: &[u8],
    ) -> (Url, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = feed_url(&format!(
            "http://{}/dist/index.json",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let mut response =
            format!("HTTP/1.1 {code}\r\nConnection: close\r\n{headers}\r\n").into_bytes();
        response.extend_from_slice(body);
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") && request.len() < 4096 {
                request.push(socket.read_u8().await.unwrap());
            }
            socket.write_all(&response).await.unwrap();
            String::from_utf8(request).unwrap()
        });
        (url, task)
    }

    #[tokio::test]
    async fn fetch_rejects_redirect_oversize_bad_range_and_corrupt_body_and_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ReleaseStore::new(dir.path());
        let key = Identity::generate();
        let keys = [key.public_key()];
        let m = package(&key, b"0123456789");
        let index = SignedIndex::sign(&key, 1, unix_time_ms() + DAY, vec![m.clone()]).unwrap();
        for (status, headers) in [
            ("301 Moved", "Location: /other\r\n"),
            ("200 OK", "Content-Length: 1000000\r\n"),
        ] {
            let (url, task) = serve_once(status, headers, b"").await;
            assert!(fetch_index(&url).await.is_err());
            task.await.unwrap();
        }
        let (url, task) = serve_once("200 OK", "", &serde_json::to_vec(&index).unwrap()).await;
        assert_eq!(fetch_index(&url).await.unwrap(), index);
        assert!(task.await.unwrap().starts_with("GET /dist/index.json "));
        for (code, headers, body) in [
            ("200 OK", "", "corruption"),
            ("200 OK", "Content-Length: 10\r\n", "0123"),
            ("206 Partial", "Content-Range: bytes 2-9/10\r\n", "456789"),
        ] {
            let (url, task) = serve_once(code, headers, body.as_bytes()).await;
            assert!(fetch_indexed_artifact(&store, &url, &index, &m, &keys, 0)
                .await
                .is_err());
            assert!(task
                .await
                .unwrap()
                .starts_with(&format!("GET /dist/{}.bin ", m.sha256)));
            assert!(store.scan(&keys).unwrap().is_empty());
        }
        let (url, task) =
            serve_once("206 Partial", "Content-Range: bytes 4-9/10\r\n", b"456789").await;
        fetch_indexed_artifact(&store, &url, &index, &m, &keys, 0)
            .await
            .unwrap();
        assert!(task
            .await
            .unwrap()
            .to_lowercase()
            .contains("range: bytes=4-"));
        assert_eq!(store.scan(&keys).unwrap()[0].manifest, m);
    }
}
