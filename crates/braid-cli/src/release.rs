use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Context, Result};
use braid_core::config::{BraidConfig, DriverKind};
use braid_core::crypto::unix_time_ms;
use braid_core::identity::Identity;
use braid_core::update::{
    component_binary, current_target, ComponentKind, InstalledLedger, ReleaseSpec, ReleaseStore,
};
use braid_core::update::{ReleasePolicy, SignedIndex};
use clap::{Args, Subcommand};
use serde_json::json;

#[derive(Args)]
pub(crate) struct Location {
    /// Use this release directory, overriding the configured store.
    #[arg(long)]
    store: Option<PathBuf>,
    /// Read the release directory and trusted signers from this node configuration.
    #[arg(long)]
    config: Option<PathBuf>,
}

impl Location {
    fn open(&self) -> Result<(ReleaseStore, Option<BraidConfig>, &Path)> {
        let config = self.config.as_ref().map(BraidConfig::load).transpose()?;
        let base = self
            .config
            .as_deref()
            .and_then(Path::parent)
            .unwrap_or(Path::new("."));
        let dir = self.store.clone().unwrap_or_else(|| {
            config
                .as_ref()
                .map_or_else(|| base.join("releases"), |cfg| cfg.update_store_dir(base))
        });
        Ok((ReleaseStore::new(dir), config, base))
    }
}

#[derive(Subcommand)]
pub(crate) enum ReleaseCommand {
    /// Generate a new release signing key and print its public key.
    Keygen {
        #[arg(long)]
        out: PathBuf,
    },
    /// Sign a component binary and publish it in the local release store.
    Pack {
        #[arg(long)]
        key: PathBuf,
        #[arg(long)]
        component: ComponentKind,
        #[arg(long)]
        binary: PathBuf,
        #[arg(long, default_value_t = current_target().to_owned())]
        target: String,
        #[arg(long, default_value = env!("CARGO_PKG_VERSION"))]
        semver: String,
        #[arg(long)]
        rank: Option<u64>,
        #[arg(long)]
        proto_abi: Option<u16>,
        #[arg(long)]
        notes: Option<String>,
        /// Sign v2 compatibility metadata. Supply every compiled driver, including direct.
        #[arg(long, value_delimiter = ',', value_parser = parse_driver)]
        drivers: Vec<DriverKind>,
        #[arg(long, requires = "drivers", value_parser = ["stable", "beta", "preview"])]
        channel: Option<String>,
        #[arg(long, requires = "drivers")]
        minimum_version: Option<String>,
        #[arg(long, requires = "drivers")]
        commit: Option<String>,
        #[arg(long, requires = "drivers", value_parser = clap::value_parser!(u64).range(1..=366))]
        valid_days: Option<u64>,
        #[command(flatten)]
        location: Location,
    },
    /// Restore the last verified backup locally. Stop the node first.
    #[cfg(unix)]
    Rollback {
        #[arg(long)]
        config: PathBuf,
        /// Explicit target when running from the recovery executable.
        #[arg(long)]
        executable: Option<PathBuf>,
    },
    /// Publish index.json for selected v2 releases signed by this key.
    Index {
        #[arg(long)]
        key: PathBuf,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        sequence: u64,
        #[arg(long, default_value_t = 14, value_parser = clap::value_parser!(u64).range(1..=90))]
        valid_days: u64,
        /// Exact digests to publish. Repeat for additional platforms or flavors.
        #[arg(long, required = true)]
        sha256: Vec<String>,
        #[command(flatten)]
        location: Location,
    },
    /// Show local releases, signer trust, and installed component versions.
    List {
        #[command(flatten)]
        location: Location,
        #[arg(long)]
        json: bool,
    },
}

fn parse_driver(value: &str) -> Result<DriverKind, String> {
    serde_json::from_value(json!(value)).map_err(|_| format!("unknown driver {value}"))
}

impl ReleaseCommand {
    pub(crate) fn run(self) -> Result<()> {
        match self {
            Self::Keygen { out } => {
                let signer = Identity::generate();
                signer.write(out)?;
                println!("{}", signer.public_key_string());
            }
            Self::Pack {
                key,
                component,
                binary,
                target,
                semver,
                rank,
                proto_abi,
                notes,
                drivers,
                channel,
                minimum_version,
                commit,
                valid_days,
                location,
            } => {
                component.require_independent_update()?;
                let signer = Identity::load(key)?;
                let (store, _, _) = location.open()?;
                let spec = ReleaseSpec {
                    component,
                    target,
                    semver,
                    rank: match rank {
                        Some(rank) => rank,
                        None => SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
                    },
                    proto_abi: proto_abi.unwrap_or_else(|| component.supported_proto_abi()),
                    notes,
                };
                let policy = if drivers.is_empty() {
                    None
                } else {
                    Some(ReleasePolicy {
                        drivers,
                        channel: serde_json::from_value(json!(channel
                            .as_deref()
                            .unwrap_or("stable")))?,
                        minimum_version: minimum_version.unwrap_or_else(|| "0.1.0".into()),
                        commit,
                        expires_ms: unix_time_ms() + valid_days.unwrap_or(60) * 86_400_000,
                    })
                };
                let manifest = store.pack_with_policy(&signer, &spec, &binary, policy)?;
                println!("{}", serde_json::to_string_pretty(&manifest)?);
            }
            #[cfg(unix)]
            Self::Rollback { config, executable } => {
                let target = executable.map_or_else(std::env::current_exe, Ok)?;
                braid_core::update::rollback_local(&config, &target)?;
                println!("Previous verified version restored. Start Braid to use it.");
            }
            Self::Index {
                key,
                sequence,
                valid_days,
                sha256,
                location,
            } => {
                let signer = Identity::load(key)?;
                let (mut store, _, _) = location.open()?;
                let local = store.scan(&[signer.public_key()])?;
                let mut releases = Vec::new();
                for digest in sha256 {
                    let mut matches = local
                        .iter()
                        .filter(|r| r.trusted && r.manifest.sha256 == digest);
                    let matched = matches
                        .next()
                        .context("missing, invalid or untrusted package digest")?;
                    ensure!(matches.next().is_none(), "ambiguous release digest");
                    releases.push(matched.manifest.clone());
                }
                let index = SignedIndex::sign(
                    &signer,
                    sequence,
                    unix_time_ms() + valid_days * 86_400_000,
                    releases,
                )?;
                index.publish(&store)?;
                println!("{}", serde_json::to_string_pretty(&index)?);
            }
            Self::List { location, json } => list(&location, json)?,
        }
        Ok(())
    }
}

fn list(location: &Location, json: bool) -> Result<()> {
    let (mut store, config, base) = location.open()?;
    let keys = config
        .as_ref()
        .map(|cfg| cfg.update.trusted_keys())
        .transpose()?
        .unwrap_or_default();
    let mut releases = store.scan(&keys)?;
    releases.retain(|release| release.manifest.component.independently_updatable());
    let mut ledger = InstalledLedger::load(&base.join("state"))?;
    ledger
        .components
        .retain(|component, _| component.independently_updatable());
    for component in ComponentKind::installable() {
        let binary = match &config {
            Some(cfg) => component_binary(cfg, base, component)?,
            None => match component.driver() {
                Some(driver) => base.join("bin").join(driver.binary_name()),
                None => std::env::current_exe()?,
            },
        };
        ledger.reconcile(component, &binary, None, &releases)?;
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({ "releases": releases, "installed": ledger.components })
            )?
        );
        return Ok(());
    }
    println!("Installed components");
    for component in ComponentKind::installable() {
        match ledger.components.get(&component) {
            Some(record) => println!(
                "  {component}: {} rank {} ({})",
                record.semver, record.rank, record.target
            ),
            None => println!("  {component}: not installed"),
        }
    }
    println!("Local releases in {}", store.dir().display());
    for entry in releases {
        let m = entry.manifest;
        let trust = if entry.trusted {
            "trusted"
        } else {
            "untrusted"
        };
        println!(
            "  {} {} {} rank {}  {}  {}",
            m.component, m.target, m.semver, m.rank, m.sha256, trust
        );
    }
    Ok(())
}
