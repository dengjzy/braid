//! Update I/O runs independently of the packet actor. In particular, fetching from
//! an overlay seed needs the actor to keep forwarding both halves of its TCP stream.
mod feed;
use super::{Command, EngineHandle, EngineOptions};
use feed::{Feed, FeedStatus};

use crate::config::{BraidConfig, DriverKind, UpdateConfig};
use crate::diagnostics::Event;
use crate::sync::ReleaseOffer;
use crate::update::{
    component_binary, current_target, is_higher_version, parse_semver, stage_and_swap_core,
    ComponentKind, InstalledLedger, InstalledRecord, LocalRelease, ReleaseStore,
    SignedReleaseManifest,
};
use crate::update::{
    fetch_indexed_artifact, last_upgrade, stage_profile_upgrade, ReleaseChannel, UpgradeResult,
    UpgradeSummary,
};
use crate::update_server::{fetch_artifact, UpdateArtifactServer};

use anyhow::{bail, ensure, Context, Result};
use ed25519_dalek::VerifyingKey;
use serde::Serialize;
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

#[derive(Debug, Serialize)]
pub struct UpdatesStatus {
    pub feed: FeedStatus,
    pub feed_url: String,
    pub channel: ReleaseChannel,
    pub check_interval_hours: u16,
    pub download_kib_per_sec: u32,
    pub embedded: bool,
    pub enabled: bool,
    pub target: String,
    pub serve_port: u16,
    pub store_dir: PathBuf,
    pub trusted_signers: Vec<String>,
    pub managed: bool,
    pub pending_core_upgrade: bool,
    pub last_upgrade: Option<UpgradeSummary>,
    pub recovery_launcher: bool,
    pub serve_active: bool,
    pub serve_error: Option<String>,
    pub components: Vec<ComponentUpdateStatus>,
    pub staged_releases: Vec<AvailableRelease>,
}

#[derive(Debug, Serialize)]
pub struct ComponentUpdateStatus {
    pub component: ComponentKind,
    pub binary: PathBuf,
    pub installed: Option<InstalledRecord>,
    pub available: Option<AvailableRelease>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AvailableRelease {
    #[serde(flatten)]
    pub manifest: SignedReleaseManifest,
    pub sources: Vec<String>,
    pub local_cached: bool,
    pub indexed: bool,
    pub compatible: bool,
    pub incompatible_reason: Option<String>,
    pub is_upgrade: bool,
}

#[derive(Debug, Serialize)]
pub struct ApplyUpdateResult {
    pub ok: bool,
    pub component: ComponentKind,
    pub semver: String,
    pub rank: u64,
    pub hot_reloaded: bool,
    pub restart_triggered: bool,
    pub restart_required: bool,
}

pub(super) enum UpdateRequest {
    Status(oneshot::Sender<Result<UpdatesStatus>>),
    Scan(oneshot::Sender<Result<UpdatesStatus>>),
    Configure(UpdateConfig, oneshot::Sender<Result<UpdatesStatus>>),
    Apply {
        component: ComponentKind,
        sha256: Option<String>,
        config_path: Option<PathBuf>,
        core_exe_override: Option<PathBuf>,
        reply: oneshot::Sender<Result<ApplyUpdateResult>>,
    },
}

struct RemoteRelease {
    manifest: SignedReleaseManifest,
    seeds: BTreeMap<String, SocketAddr>,
}

/// Socket addresses come from authenticated peers. Updating this index does not
/// wait for a download, binary preflight, or disk scan on the update worker.
#[derive(Default)]
pub(super) struct ReleaseDiscovery {
    trusted: Vec<VerifyingKey>,
    remote: BTreeMap<String, RemoteRelease>,
}

impl ReleaseDiscovery {
    pub(super) fn record(&mut self, peer: &str, ip: Ipv4Addr, offer: ReleaseOffer) {
        if !offer.manifest.component.independently_updatable()
            || self.trusted.is_empty()
            || offer.serve_port == 0
            || offer.manifest.verify(&self.trusted).is_err()
        {
            return;
        }
        self.remote
            .entry(offer.manifest.signature.clone())
            .or_insert_with(|| RemoteRelease {
                manifest: offer.manifest,
                seeds: BTreeMap::new(),
            })
            .seeds
            .insert(peer.to_owned(), (ip, offer.serve_port).into());
    }

    fn remove_revoked(&mut self) {
        self.remote
            .retain(|_, r| r.manifest.verify(&self.trusted).is_ok());
    }
}

struct Inventory {
    store: ReleaseStore,
    releases: Vec<LocalRelease>,
    ledger: Option<InstalledLedger>,
}

pub(super) struct UpdateManager {
    engine: EngineHandle,
    config: UpdateConfig,
    feed: Feed,
    enabled_drivers: Vec<DriverKind>,
    config_path: Option<PathBuf>,
    trusted: Vec<VerifyingKey>,
    node: String,
    overlay_ip: Ipv4Addr,
    overlay_cidr: ipnet::Ipv4Net,
    bind_override: Option<SocketAddr>,
    has_tun: bool,
    base: Option<PathBuf>,

    store_dir: PathBuf,
    state_dir: PathBuf,
    binaries: BTreeMap<ComponentKind, PathBuf>,
    disk: Arc<Mutex<Inventory>>,
    local: Vec<SignedReleaseManifest>,
    installed: BTreeMap<ComponentKind, InstalledRecord>,
    pub(super) discovery: Arc<Mutex<ReleaseDiscovery>>,
    server: Option<UpdateArtifactServer>,
    serve_error: Option<String>,
}

impl UpdateManager {
    pub fn new(
        config: &BraidConfig,
        options: &EngineOptions,
        engine: EngineHandle,
    ) -> Result<Self> {
        if let Some(bind) = options.update_bind_addr {
            ensure!(
                bind.ip().is_loopback(),
                "test artifact listener must bind to loopback"
            );
        }
        let base = options
            .base_dir
            .clone()
            .or_else(|| options.config_path.as_ref()?.parent().map(Path::to_owned));
        let root = base.as_deref().unwrap_or(Path::new("."));
        let store_dir = config.update_store_dir(root);
        let state_dir = root.join("state");
        let mut binaries = BTreeMap::new();
        for kind in ComponentKind::installable() {
            let path = component_binary(config, root, kind)?;
            binaries.insert(kind, path);
        }
        let trusted = config.update.trusted_keys()?;
        let mut discovery = ReleaseDiscovery::default();
        if config.update.enabled && base.is_some() {
            discovery.trusted.clone_from(&trusted);
        }
        Ok(Self {
            engine,
            config: config.update.clone(),
            feed: Feed::new(&config.update)?,
            config_path: options.config_path.clone(),
            enabled_drivers: config
                .drivers
                .enabled_libraries()
                .map(|(kind, _)| kind)
                .collect(),
            trusted,
            node: config.node.clone(),
            overlay_ip: config.overlay.ip,
            overlay_cidr: config.overlay.cidr,
            bind_override: options.update_bind_addr,
            has_tun: options.tun_name.is_some(),
            base,

            state_dir,
            binaries,
            disk: Arc::new(Mutex::new(Inventory {
                store: ReleaseStore::new(store_dir.clone()),
                ledger: None,
                releases: Vec::new(),
            })),
            store_dir,
            local: Vec::new(),
            installed: BTreeMap::new(),
            discovery: Arc::new(Mutex::new(discovery)),
            server: None,
            serve_error: None,
        })
    }

    pub async fn run(
        mut self,
        mut requests: mpsc::Receiver<UpdateRequest>,
        mut stop: watch::Receiver<bool>,
    ) {
        self.load_feed();
        if let Err(error) = self.scan(false, false).await {
            tracing::warn!(%error, "initial release scan failed");
        }
        if let Err(error) = self.reconcile().await {
            tracing::warn!(%error, "initial component ledger reconciliation failed");
        }
        let period = Duration::from_secs(5);
        let mut timer = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while !*stop.borrow() {
            tokio::select! {
                _ = stop.changed() => break,
                _ = timer.tick() => {
                    self.check_feed(false).await;
                    if let Err(error) = self.scan(false, false).await {
                        tracing::warn!(%error, "periodic release scan failed");
                    }
                }
                msg = requests.recv() => match msg {
                    Some(UpdateRequest::Status(reply)) => { let _ = reply.send(self.status().await); }
                    Some(UpdateRequest::Scan(reply)) => {
                        let _ = reply.send(self.manual_check().await);
                    }
                    Some(UpdateRequest::Configure(cfg, reply)) => {
                        let _ = reply.send(self.configure(cfg).await);
                    }
                    Some(UpdateRequest::Apply {component, sha256, config_path, core_exe_override, reply}) => {
                        let result = self.apply(component, sha256, config_path, core_exe_override).await;
                        self.engine.log_event(if result.is_ok() { Event::UpdateStaged } else { Event::UpdateFailed });
                        let _ = reply.send(result);
                    }
                    None => break,
                }
            }
        }
        if let Some(server) = self.server.take() {
            server.shutdown().await;
        }
    }

    async fn on_disk<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Inventory) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let disk = self.disk.clone();
        tokio::task::spawn_blocking(move || {
            let mut inventory = disk
                .lock()
                .map_err(|_| anyhow::anyhow!("component inventory lock poisoned"))?;
            f(&mut inventory)
        })
        .await
        .context("component inventory task failed")?
    }

    async fn configure(&mut self, cfg: UpdateConfig) -> Result<UpdatesStatus> {
        let keys = cfg.trusted_keys()?;
        let previous = self.config.clone();
        let previous_keys = self.trusted.clone();
        // Keep the seed catalog until the new configuration and ledger both succeed.
        match self.replace_config(cfg, keys).await {
            Ok(()) => {
                self.discovery
                    .lock()
                    .expect("release discovery")
                    .remove_revoked();
                Ok(self.snapshot())
            }
            Err(error) => {
                let restored = self.replace_config(previous, previous_keys).await;
                self.discovery
                    .lock()
                    .expect("release discovery")
                    .remove_revoked();
                restored.with_context(|| {
                    format!("configuration failed ({error:#}), restoring previous configuration")
                })?;
                Err(error)
            }
        }
    }

    async fn replace_config(&mut self, cfg: UpdateConfig, keys: Vec<VerifyingKey>) -> Result<()> {
        let base = self.base.as_deref().unwrap_or(Path::new("."));
        let store_dir = base.join(cfg.store_dir.as_deref().unwrap_or(Path::new("releases")));
        let rebind =
            self.config.serve_port != cfg.serve_port || store_dir != self.store_dir || !cfg.enabled;
        if rebind {
            if let Some(server) = self.server.take() {
                server.shutdown().await;
            }
        } else if let Some(server) = &self.server {
            server.set_manifests(Vec::new());
        }
        self.feed = Feed::new(&cfg)?;
        self.config = cfg;
        self.trusted = keys;
        self.load_feed();
        self.discovery.lock().expect("release discovery").trusted =
            if self.config.enabled && self.base.is_some() {
                self.trusted.clone()
            } else {
                Vec::new()
            };
        self.local.clear();
        if store_dir != self.store_dir {
            self.store_dir.clone_from(&store_dir);
            self.on_disk(move |disk| {
                disk.store = ReleaseStore::new(store_dir);
                disk.releases.clear();
                Ok(())
            })
            .await?;
        }
        self.scan(true, self.config.enabled).await?;
        self.reconcile().await
    }

    async fn bind(&mut self) {
        if self.server.is_some() || !self.config.enabled {
            return;
        }
        if self.base.is_none() {
            self.serve_error = Some("no update base directory configured".into());
            return;
        }
        let addr = self
            .bind_override
            .unwrap_or_else(|| (self.overlay_ip, self.config.serve_port).into());
        if !self.has_tun && !addr.ip().is_loopback() {
            self.serve_error = Some("overlay TUN is inactive".into());
            return;
        }
        match UpdateArtifactServer::bind(
            addr,
            self.overlay_cidr,
            self.bind_override.is_some(),
            self.store_dir.clone(),
        )
        .await
        {
            Ok(server) => {
                self.server = Some(server);
                self.serve_error = None;
            }
            Err(error) => {
                self.serve_error = Some(format!("bind artifact server at {addr}: {error:#}"))
            }
        }
    }

    async fn scan(&mut self, force: bool, request_sync: bool) -> Result<()> {
        self.serve_error = None;
        self.bind().await;
        let keys = self.trusted.clone();
        let scan = self.config.enabled && self.base.is_some();
        let result = self
            .on_disk(move |disk| {
                disk.releases.clear();
                if scan {
                    disk.releases = disk.store.scan(&keys)?;
                }
                Ok(disk
                    .releases
                    .iter()
                    .filter(|r| r.trusted && r.manifest.component.independently_updatable())
                    .map(|r| r.manifest.clone())
                    .collect())
            })
            .await;
        self.local = result.as_ref().cloned().unwrap_or_default();
        let offers = if let Some(server) = &self.server {
            server.set_manifests(self.local.clone());
            let serve_port = server.local_addr().port();
            self.local
                .iter()
                .cloned()
                .map(|manifest| ReleaseOffer {
                    manifest,
                    serve_port,
                })
                .collect()
        } else {
            Vec::new()
        };
        self.engine
            .request(|reply| Command::PublishReleases {
                offers,
                force,
                request_sync,
                reply,
            })
            .await?;
        result.map(|_| ())
    }

    async fn reconcile(&mut self) -> Result<()> {
        if self.base.is_none() {
            return Ok(());
        }

        let state = self.state_dir.clone();
        let paths = self.binaries.clone();
        self.installed = self
            .on_disk(move |disk| {
                // On a failed reconciliation the next attempt starts from the last
                // durable record, including when a write failed after hashing.
                let mut ledger = match disk.ledger.take() {
                    Some(ledger) => ledger,
                    None => InstalledLedger::load(&state)?,
                };
                let previous = ledger.components.clone();
                for (kind, path) in paths {
                    ledger.reconcile(kind, &path, None, &disk.releases)?;
                }
                if previous != ledger.components || !state.join("components.json").is_file() {
                    ledger.save(&state)?;
                }
                let components = ledger.components.clone();
                disk.ledger = Some(ledger);
                Ok(components)
            })
            .await?;
        Ok(())
    }

    fn catalog(&self) -> Vec<AvailableRelease> {
        let last = self.last_upgrade();
        // A signature identifies one complete manifest, including platform and version.
        let mut rows = BTreeMap::new();
        let discovery = self.discovery.lock().expect("release discovery");
        if let Some(index) = &self.feed.index {
            for m in &index.releases {
                rows.insert(&m.signature, (m, false, Vec::new()));
            }
        }
        for r in discovery.remote.values() {
            rows.insert(
                &r.manifest.signature,
                (
                    &r.manifest,
                    false,
                    r.seeds.keys().cloned().collect::<Vec<_>>(),
                ),
            );
        }
        for m in &self.local {
            let row = rows
                .entry(&m.signature)
                .or_insert_with(|| (m, false, Vec::new()));
            row.1 = true;
            row.2.push(self.node.clone());
            row.2.sort();
        }
        let mut rows: Vec<_> = rows
            .into_values()
            .map(|(manifest, local_cached, sources)| {
                let incompatible_reason = if cfg!(windows) {
                    Some("stop Braid and replace the Windows executable manually".to_owned())
                } else if last.as_ref().is_some_and(|last| {
                    last.result != UpgradeResult::Confirmed && last.sha256 == manifest.sha256
                }) {
                    Some("release rolled back, waiting for a corrected build".to_owned())
                } else if manifest.policy.is_some()
                    && (last
                        .as_ref()
                        .is_some_and(|last| last.highest_rank >= manifest.rank)
                        || self
                            .installed
                            .get(&manifest.component)
                            .is_some_and(|record| record.rank >= manifest.rank))
                {
                    Some("release rank already applied".to_owned())
                } else if manifest.target != current_target() {
                    Some(format!("requires target {}", manifest.target))
                } else if manifest.proto_abi > manifest.component.supported_proto_abi() {
                    Some(format!("unsupported protocol ABI {}", manifest.proto_abi))
                } else {
                    self.feed.incompatible(
                        &self.config,
                        &self.enabled_drivers,
                        self.installed
                            .get(&manifest.component)
                            .map(|r| r.semver.as_str()),
                        manifest,
                    )
                };
                let is_upgrade = manifest.target == current_target()
                    && self
                        .installed
                        .get(&manifest.component)
                        .is_none_or(|installed| {
                            is_higher_version(
                                &manifest.semver,
                                manifest.rank,
                                &installed.semver,
                                installed.rank,
                            )
                            .unwrap_or(false)
                        });
                AvailableRelease {
                    manifest: manifest.clone(),
                    local_cached,
                    indexed: self.feed.allows(manifest),
                    sources,
                    compatible: incompatible_reason.is_none(),
                    incompatible_reason,
                    is_upgrade,
                }
            })
            .collect();
        drop(discovery);
        rows.sort_by_cached_key(|r| {
            let m = &r.manifest;
            (
                m.component,
                m.target.clone(),
                parse_semver(&m.semver).expect("verified version"),
                m.rank,
                m.sha256.clone(),
                m.signature.clone(),
            )
        });
        rows
    }

    async fn status(&mut self) -> Result<UpdatesStatus> {
        self.reconcile().await?;
        Ok(self.snapshot())
    }

    fn last_upgrade(&self) -> Option<UpgradeSummary> {
        self.base.as_ref()?;
        last_upgrade(&self.state_dir).ok().flatten()
    }

    fn snapshot(&self) -> UpdatesStatus {
        let staged_releases = self.catalog();
        let components = ComponentKind::installable()
            .map(|component| ComponentUpdateStatus {
                component,
                binary: self.binaries[&component].clone(),
                installed: self.installed.get(&component).cloned(),
                available: staged_releases
                    .iter()
                    .filter(|r| {
                        r.manifest.component == component && r.manifest.target == current_target()
                    })
                    .filter(|r| {
                        r.manifest
                            .policy
                            .as_ref()
                            .map(|p| p.channel)
                            .unwrap_or_default()
                            == self.config.channel
                    })
                    .max_by_key(|r| (r.compatible && r.is_upgrade, r.is_upgrade, r.compatible))
                    .cloned(),
            })
            .collect();
        UpdatesStatus {
            feed: self.feed.status(&self.config),
            feed_url: self.config.feed_url.clone(),
            channel: self.config.channel,
            check_interval_hours: self.config.check_interval_hours,
            download_kib_per_sec: self.config.download_kib_per_sec,
            embedded: true,
            enabled: self.config.enabled,
            target: current_target().into(),
            serve_port: self
                .server
                .as_ref()
                .map_or(self.config.serve_port, |s| s.local_addr().port()),
            store_dir: self.store_dir.clone(),
            trusted_signers: self.config.trusted_signers.clone(),
            managed: std::env::var_os("INVOCATION_ID").is_some()
                || std::env::var_os("XPC_SERVICE_NAME").is_some(),
            last_upgrade: self.last_upgrade(),
            recovery_launcher: std::env::var_os("BRAID_RECOVERY_LAUNCHER").is_some(),
            pending_core_upgrade: self.base.is_some()
                && self.state_dir.join("pending_core_upgrade.json").is_file(),
            serve_active: self.server.is_some(),
            serve_error: self.serve_error.clone(),
            components,
            staged_releases,
        }
    }

    async fn seed_addresses(&self, release: &SignedReleaseManifest) -> Result<Vec<SocketAddr>> {
        let status = self.engine.status().await?;
        let discovery = self.discovery.lock().expect("release discovery");
        let seeds = &discovery
            .remote
            .get(&release.signature)
            .context("no known seed")?
            .seeds;
        let mut online = Vec::new();
        for (name, addr) in seeds {
            let Some(peer) = status.peers.get(name) else {
                continue;
            };
            // With an in-memory device a non-loopback TCP destination would use the
            // machine's ordinary routing table rather than the encrypted overlay.
            if (!self.has_tun && !addr.ip().is_loopback())
                || peer.session_ids.is_none()
                || addr.ip() != peer.ip
            {
                continue;
            }
            let rtt = peer
                .links
                .iter()
                .filter(|l| l.state.is_up())
                .map(|l| l.rtt_ms.unwrap_or(f64::INFINITY))
                .min_by(f64::total_cmp);
            if let Some(rtt) = rtt {
                online.push((rtt, *addr));
            }
        }
        online.sort_by(|a, b| a.0.total_cmp(&b.0));
        Ok(online.into_iter().map(|(_, addr)| addr).collect())
    }

    async fn apply(
        &mut self,
        component: ComponentKind,
        sha256: Option<String>,
        config_path: Option<PathBuf>,
        core_exe_override: Option<PathBuf>,
    ) -> Result<ApplyUpdateResult> {
        component.require_independent_update()?;
        ensure!(
            self.base.is_some() && self.config.enabled,
            "component updates are disabled or have no base directory"
        );
        ensure!(
            !self
                .state_dir
                .join("pending_core_upgrade.json")
                .try_exists()?,
            "another upgrade is awaiting confirmation"
        );
        self.scan(false, false).await?;
        self.reconcile().await?;
        let candidate = self
            .catalog()
            .into_iter()
            .filter(|r| {
                let m = &r.manifest;
                m.component == component
                    && m.target == current_target()
                    && sha256.as_ref().map_or(r.compatible, |sha| *sha == m.sha256)
            })
            .max_by_key(|r| (r.compatible && r.is_upgrade, r.compatible))
            .context("no trusted release for this component, target and digest")?;
        ensure!(
            candidate.compatible,
            "{}",
            candidate.incompatible_reason.unwrap_or_default()
        );
        ensure!(
            candidate.is_upgrade,
            "release version and rank must exceed the installed version"
        );
        let manifest = candidate.manifest;
        manifest.verify(&self.trusted)?;
        let store = ReleaseStore::new(self.store_dir.clone());
        if !candidate.local_cached {
            let seeds = self.seed_addresses(&manifest).await.unwrap_or_default();
            let mut stop = self.engine.shutdown.subscribe();
            let download = async {
                if !seeds.is_empty() {
                    let result = fetch_artifact(&store, &manifest, &self.trusted, &seeds).await;
                    if result.is_ok() || !candidate.indexed {
                        return result;
                    }
                }
                let url = self
                    .feed
                    .url
                    .as_ref()
                    .context("no online seed for requested release")?;
                let index = self
                    .feed
                    .index
                    .as_ref()
                    .context("no verified release index")?;
                fetch_indexed_artifact(
                    &store,
                    url,
                    index,
                    &manifest,
                    &self.trusted,
                    self.config.download_kib_per_sec,
                )
                .await
            };
            tokio::select! {
                biased;
                _ = stop.wait_for(|stopped| *stopped) => bail!("node is shutting down"),
                result = download => result?,
            }
            self.scan(false, false).await?;
        }

        ensure!(
            self.feed.url.is_none() || self.feed.allows(&manifest),
            "index expired during download"
        );
        let hot_reloaded = if let Some(driver) = component.driver() {
            {
                let _ = (driver, config_path);
                bail!("built-in channels update with Braid");
            }
        } else {
            let testing = core_exe_override.is_some();
            let target = core_exe_override.unwrap_or_else(|| self.binaries[&component].clone());
            let swap = if testing && config_path.is_none() {
                stage_and_swap_core(&store, &manifest, &self.trusted, &target, &self.state_dir)
                    .await?
            } else {
                let config_path = config_path
                    .or_else(|| self.config_path.clone())
                    .context("updating a running profile requires its configuration")?;
                let active = BraidConfig::load(&config_path)?;
                ensure!(
                    active.update == self.config,
                    "update settings changed, check again"
                );
                let status = self.engine.status().await?;
                stage_profile_upgrade(
                    &store,
                    &manifest,
                    &self.trusted,
                    &target,
                    &self.state_dir,
                    &config_path,
                    &status,
                    self.engine.public_key,
                )
                .await?
            };
            if let Err(error) = self.record(&manifest).await {
                swap.rollback()
                    .with_context(|| format!("ledger failed ({error:#}), core rollback failed"))?;
                return Err(error).context("core update rolled back");
            }
            self.binaries.insert(component, target);
            false
        };
        Ok(ApplyUpdateResult {
            ok: true,
            component,
            semver: manifest.semver,
            rank: manifest.rank,
            hot_reloaded,
            restart_triggered: false,
            restart_required: component == ComponentKind::Core,
        })
    }

    async fn record(&mut self, manifest: &SignedReleaseManifest) -> Result<()> {
        let component = manifest.component;
        let record = InstalledRecord::from_manifest(manifest);
        let state = self.state_dir.clone();
        self.installed = self
            .on_disk(move |disk| {
                let ledger = disk
                    .ledger
                    .as_mut()
                    .context("component ledger not loaded")?;
                let previous = ledger.components.clone();
                ledger.components.insert(component, record);
                if let Err(error) = ledger.save(&state) {
                    ledger.components = previous;
                    return Err(error);
                }
                Ok(ledger.components.clone())
            })
            .await?;
        Ok(())
    }
}
