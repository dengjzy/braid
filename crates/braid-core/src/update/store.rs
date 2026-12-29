use super::{
    core_build_version, current_target, parse_semver, valid_sha256, ComponentKind, ReleaseSpec,
    SignedReleaseManifest, MAX_RELEASE_BYTES, SIDECAR_PROTO_ABI,
};
use crate::{config::BraidConfig, crypto::unix_time_ms, identity::Identity};
use anyhow::{ensure, Context, Result};
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};
use tempfile::NamedTempFile;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalRelease {
    #[serde(flatten)]
    pub manifest: SignedReleaseManifest,
    pub trusted: bool,
}

pub struct ReleaseStore {
    dir: PathBuf,
    hashes: HashMap<PathBuf, FileHash>,
}

impl ReleaseStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            hashes: HashMap::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn artifact_path(&self, sha256: &str) -> Result<PathBuf> {
        ensure!(valid_sha256(sha256), "invalid artifact SHA-256");
        Ok(self.dir.join(format!("{sha256}.bin")))
    }

    pub fn pack(
        &self,
        identity: &Identity,
        spec: &ReleaseSpec,
        binary: &Path,
    ) -> Result<SignedReleaseManifest> {
        self.pack_with_policy(identity, spec, binary, None)
    }

    pub fn pack_with_policy(
        &self,
        identity: &Identity,
        spec: &ReleaseSpec,
        binary: &Path,
        policy: Option<super::ReleasePolicy>,
    ) -> Result<SignedReleaseManifest> {
        let input = File::open(binary)
            .with_context(|| format!("open release binary {}", binary.display()))?;
        let metadata = input.metadata()?;
        ensure!(
            metadata.is_file() && (1..=MAX_RELEASE_BYTES).contains(&metadata.len()),
            "invalid release binary"
        );
        fs::create_dir_all(&self.dir)?;
        let mut temp = NamedTempFile::new_in(&self.dir)?;
        let (sha256, size) = hash_and_copy(input.take(MAX_RELEASE_BYTES + 1), &mut temp)?;
        let manifest = SignedReleaseManifest::sign_with_policy(
            identity, spec, sha256, size, unix_time_ms(), policy,
        )?;
        self.commit_verified(temp, &manifest)?;
        Ok(manifest)
    }

    /// The caller has authenticated the manifest and hashed these exact bytes while writing.
    pub(crate) fn commit_verified(
        &self,
        file: NamedTempFile,
        manifest: &SignedReleaseManifest,
    ) -> Result<()> {
        ensure!(
            file.as_file().metadata()?.len() == manifest.size,
            "release length changed"
        );
        file.as_file().sync_all()?;
        let bin = self.artifact_path(&manifest.sha256)?;
        file.persist(bin)?;
        // Publishing metadata last makes a partial transfer invisible.
        write_json(&self.dir.join(manifest_filename(manifest)), manifest)
    }

    pub fn scan(&mut self, trusted_signers: &[VerifyingKey]) -> Result<Vec<LocalRelease>> {
        let mut releases = Vec::new();
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(releases),
            Err(err) => return Err(err.into()),
        };
        let mut live = HashSet::new();
        let mut signatures = HashSet::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if entry.file_name() == "index.json"
                || path.extension().is_none_or(|ext| ext != "json") || !entry.file_type()?.is_file() {
                continue;
            }
            match self.inspect(&path, trusted_signers) {
                Ok(release) => {
                    live.insert(self.artifact_path(&release.manifest.sha256)?);
                    if signatures.insert(release.manifest.signature.clone()) {
                        releases.push(release);
                    }
                }
                Err(err) => {
                    tracing::debug!(path = %path.display(), error = %err, "skipping invalid release")
                }
            }
        }
        self.hashes.retain(|path, _| live.contains(path));
        releases.sort_by(|a, b| {
            let key = |r: &LocalRelease| {
                (
                    r.manifest.component,
                    parse_semver(&r.manifest.semver).expect("verified semver"),
                    r.manifest.rank,
                )
            };
            key(a)
                .cmp(&key(b))
                .then_with(|| a.manifest.target.cmp(&b.manifest.target))
                .then_with(|| a.manifest.sha256.cmp(&b.manifest.sha256))
        });
        Ok(releases)
    }

    fn inspect(&mut self, path: &Path, trusted: &[VerifyingKey]) -> Result<LocalRelease> {
        let manifest: SignedReleaseManifest = read_json(path)?;
        let key = manifest.verify_signature_only()?;
        let bin = self.artifact_path(&manifest.sha256)?;
        let meta = fs::symlink_metadata(&bin)?;
        ensure!(
            meta.is_file() && meta.len() == manifest.size,
            "incorrect artifact file type or length"
        );
        let hash = cached_hash(&mut self.hashes, &bin, &meta)?;
        ensure!(hash == manifest.sha256, "artifact SHA-256 mismatch");
        Ok(LocalRelease {
            manifest,
            trusted: trusted.contains(&key),
        })
    }
}

fn manifest_filename(manifest: &SignedReleaseManifest) -> String {
    format!(
        "{}-{}-{}.json",
        manifest.component,
        manifest.target,
        &manifest.sha256[..12]
    )
}

pub(super) fn write_json(path: &Path, data: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("missing parent directory")?;
    fs::create_dir_all(parent)?;
    let mut file = NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, data)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    sync_dir(parent)
}

/// Persist the directory entry as well as the file contents at transaction boundaries.
pub(super) fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[cfg(unix)]
fn o_nofollow() -> std::os::raw::c_int {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        0o400000
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    {
        0x0100
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    )))]
    {
        0
    }
}

/// Open a path without following a symlink in the final component on Unix.
pub(crate) fn open_no_follow(path: &Path, options: &mut fs::OpenOptions) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(o_nofollow());
    }
    options.open(path)
}

pub(super) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    const MAX_METADATA_BYTES: u64 = 32 * 1024;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    let file = open_no_follow(path, &mut options)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_METADATA_BYTES,
        "invalid update metadata file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_METADATA_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_METADATA_BYTES,
        "update metadata exceeds limit"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

pub(super) fn hash_and_copy(mut input: impl Read, mut output: impl Write) -> Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    let mut size = 0;
    loop {
        let count = input.read(&mut buf)?;
        if count == 0 {
            return Ok((hex::encode(hasher.finalize()), size));
        }
        let bytes = &buf[..count];
        output.write_all(bytes)?;
        hasher.update(bytes);
        size += count as u64;
    }
}

pub(super) fn file_sha256(path: &Path) -> Result<String> {
    Ok(hash_and_copy(File::open(path)?, io::sink())?.0)
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    size: u64,
    modified: SystemTime,
    // Also distinguish replacements and permission-preserving rewrites on Unix.
    #[cfg(unix)]
    inode: (u64, u64, i64, i64),
}

impl FileStamp {
    fn from(meta: &Metadata) -> Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            size: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            inode: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}

struct FileHash {
    stamp: FileStamp,
    digest: String,
}

impl FileHash {
    fn read(path: &Path, stamp: FileStamp) -> Result<Self> {
        let digest = file_sha256(path)?;
        ensure!(
            FileStamp::from(&fs::metadata(path)?)? == stamp,
            "file changed during hashing"
        );
        Ok(Self { stamp, digest })
    }
}

fn cached_hash(
    cache: &mut HashMap<PathBuf, FileHash>,
    path: &Path,
    meta: &Metadata,
) -> Result<String> {
    let stamp = FileStamp::from(meta)?;
    if let Some(hash) = cache.get(path).filter(|hash| hash.stamp == stamp) {
        return Ok(hash.digest.clone());
    }
    let hash = FileHash::read(path, stamp)?;
    let digest = hash.digest.clone();
    cache.insert(path.to_owned(), hash);
    Ok(digest)
}

fn core_hash(path: &Path, meta: &Metadata) -> Result<String> {
    // Multiple engine instances in one process share the same executable.
    static LAST: Mutex<Option<(PathBuf, FileHash)>> = Mutex::new(None);
    let mut cache = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let stamp = FileStamp::from(meta)?;
    if let Some((_, hash)) = cache
        .as_ref()
        .filter(|(p, hash)| p == path && hash.stamp == stamp)
    {
        return Ok(hash.digest.clone());
    }
    let hash = FileHash::read(path, stamp)?;
    let digest = hash.digest.clone();
    *cache = Some((path.to_owned(), hash));
    Ok(digest)
}

pub fn component_binary(config: &BraidConfig, base: &Path, kind: ComponentKind) -> Result<PathBuf> {
    kind.require_independent_update()?;
    let Some(driver) = kind.driver() else {
        return Ok(std::env::current_exe()?);
    };
    let configured = config
        .drivers
        .all_library_channels()
        .find(|(d, _)| *d == driver)
        .and_then(|(_, o)| o.binary.as_ref());
    Ok(configured.map_or_else(
        || base.join("bin").join(kind.binary_name()),
        |path| base.join(path),
    ))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledRecord {
    pub target: String,
    pub semver: String,
    pub rank: u64,
    pub proto_abi: u16,
    pub sha256: String,
    pub updated_ms: u64,
}

impl InstalledRecord {
    pub fn from_manifest(manifest: &SignedReleaseManifest) -> Self {
        Self {
            target: manifest.target.clone(),
            semver: manifest.semver.clone(),
            rank: manifest.rank,
            proto_abi: manifest.proto_abi,
            sha256: manifest.sha256.clone(),
            updated_ms: unix_time_ms(),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct InstalledLedger {
    pub components: BTreeMap<ComponentKind, InstalledRecord>,
    #[serde(skip)]
    hashes: HashMap<PathBuf, FileHash>,
}

impl InstalledLedger {
    pub fn load(state_dir: &Path) -> Result<Self> {
        let path = state_dir.join("components.json");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        read_json(&path).with_context(|| format!("read installed ledger {}", path.display()))
    }

    pub fn save(&self, state_dir: &Path) -> Result<()> {
        write_json(&state_dir.join("components.json"), self)
    }

    pub fn reconcile(
        &mut self,
        kind: ComponentKind,
        binary: &Path,
        reported_version: Option<&str>,
        releases: &[LocalRelease],
    ) -> Result<()> {
        let meta = match fs::metadata(binary) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                self.components.remove(&kind);
                self.hashes.remove(binary);
                return Ok(());
            }
            Err(err) => return Err(err.into()),
        };
        ensure!(
            meta.is_file(),
            "component path {} is not a file",
            binary.display()
        );
        let sha256 = if kind == ComponentKind::Core {
            core_hash(binary, &meta)?
        } else {
            cached_hash(&mut self.hashes, binary, &meta)?
        };
        let existing = self
            .components
            .get(&kind)
            .filter(|r| r.sha256 == sha256 && r.target == current_target());
        let matched = releases
            .iter()
            .filter(|r| {
                r.trusted
                    && r.manifest.component == kind
                    && r.manifest.target == current_target()
                    && r.manifest.sha256 == sha256
            })
            .map(|r| &r.manifest)
            .max_by_key(|m| {
                (
                    parse_semver(&m.semver).ok(),
                    m.rank,
                    m.created_ms,
                    &m.signature,
                )
            });
        if let Some(manifest) = matched {
            if existing.is_none_or(|r| {
                (parse_semver(&manifest.semver).ok(), manifest.rank)
                    > (parse_semver(&r.semver).ok(), r.rank)
            }) {
                self.components
                    .insert(kind, InstalledRecord::from_manifest(manifest));
            }
        } else if existing.is_none() {
            let (semver, rank, proto_abi) = if kind == ComponentKind::Core {
                core_build_version()
            } else {
                (
                    reported_version
                        .filter(|v| parse_semver(v).is_ok())
                        .unwrap_or("0.1.0")
                        .to_owned(),
                    0,
                    SIDECAR_PROTO_ABI,
                )
            };
            self.components.insert(
                kind,
                InstalledRecord {
                    target: current_target().into(),
                    semver,
                    rank,
                    proto_abi,
                    sha256,
                    updated_ms: unix_time_ms(),
                },
            );
        } else if kind != ComponentKind::Core && existing.is_some_and(|record| record.rank == 0) {
            // The channel may have reported StartResult after the initial inventory.
            if let Some(version) = reported_version.filter(|v| parse_semver(v).is_ok()) {
                let record = self.components.get_mut(&kind).expect("matched record");
                if record.semver != version {
                    record.semver = version.into();
                    record.updated_ms = unix_time_ms();
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn scan_authenticates_content_and_ledger_reconciles_replaced_and_missing_files() {
        let home = tempdir().unwrap();
        let store_dir = home.path().join("releases");
        let mut store = ReleaseStore::new(&store_dir);
        assert!(store.scan(&[]).unwrap().is_empty());
        assert!(!store_dir.exists());
        let binary = home.path().join("vnt");
        let state = home.path().join("state");
        fs::write(&binary, b"first").unwrap();
        let signer = Identity::generate();
        let spec = ReleaseSpec {
            component: ComponentKind::Vnt,
            target: current_target().into(),
            semver: "1.0.0".into(),
            rank: 7,
            proto_abi: 1,
            notes: None,
        };
        let manifest = store.pack(&signer, &spec, &binary).unwrap();
        let untrusted = store.scan(&[]).unwrap();
        assert_eq!(untrusted.len(), 1);
        assert!(!untrusted[0].trusted);
        let mut ledger = InstalledLedger::load(&state).unwrap();
        ledger
            .reconcile(spec.component, &binary, Some("0.2.5"), &untrusted)
            .unwrap();
        assert_eq!(ledger.components[&spec.component].rank, 0);
        assert_eq!(ledger.components[&spec.component].semver, "0.2.5");

        let releases = store.scan(&[signer.public_key()]).unwrap();
        ledger
            .reconcile(spec.component, &binary, None, &releases)
            .unwrap();
        assert_eq!(ledger.components[&spec.component].rank, 7);
        ledger.save(&state).unwrap();
        assert_eq!(
            InstalledLedger::load(&state).unwrap().components,
            ledger.components
        );

        let artifact = store.artifact_path(&manifest.sha256).unwrap();
        let mtime = fs::metadata(&artifact).unwrap().modified().unwrap();
        fs::write(&artifact, b"wrong").unwrap();
        // The Unix cache identity also notices a same-size, mtime-preserving edit.
        #[cfg(unix)]
        File::open(&artifact).unwrap().set_modified(mtime).unwrap();
        #[cfg(not(unix))]
        File::open(&artifact)
            .unwrap()
            .set_modified(mtime + std::time::Duration::from_secs(3))
            .unwrap();
        assert!(store.scan(&[signer.public_key()]).unwrap().is_empty());
        assert!(store.hashes.is_empty());

        fs::write(&binary, b"replaced").unwrap();
        ledger
            .reconcile(spec.component, &binary, Some("0.3.0"), &releases)
            .unwrap();
        let record = &ledger.components[&spec.component];
        assert_eq!((&*record.semver, record.rank), ("0.3.0", 0));
        fs::remove_file(&binary).unwrap();
        ledger
            .reconcile(spec.component, &binary, None, &releases)
            .unwrap();
        assert!(!ledger.components.contains_key(&spec.component));
    }
}
