use anyhow::{Context, Result};
use braid_core::admin::{self, AdminServer, PingResult};
use braid_core::config::BraidConfig;
use braid_core::engine::{BraidEngine, ComponentStatus, EngineOptions, EngineStatus, PingRound};
use braid_core::hosts::HostsSync;
use braid_core::identity::Identity;
use braid_core::lazy::DriverLifecycle;
use braid_core::link_router::{LinkState, RouteExplanation, RouteReason, RouterEvent};
use braid_core::ticket::{self, Ticket};
use braid_core::tun::{ChannelPacketDevice, PacketDevice};
use braid_core::update::{
    check_pending_for_profile, RollbackOutcome,
};
use braid_core::webui::WebUi;

mod desktop;
mod doctor;
mod init;
mod membership;
mod pairing;
mod release;
mod support;
mod tray;
mod upgrade;
#[cfg(unix)]
mod service;
mod via;
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(unix)]
use tokio::signal::unix::{signal, SignalKind};

// Rust ignores SIGPIPE, so a CLI piped into `head` panics on the first short write.
const DEFAULT_LOG_FILTER: &str = "braid_core=info,braid_direct=info,braid_cli=info,warn";

fn build_log_filter(rust_log: Option<&str>) -> tracing_subscriber::EnvFilter {
    rust_log
        .filter(|value| !value.trim().is_empty())
        .and_then(|value| tracing_subscriber::EnvFilter::try_new(value).ok())
        .unwrap_or_else(|| {
            tracing_subscriber::EnvFilter::try_new(DEFAULT_LOG_FILTER)
                .expect("static default log filter is valid")
        })
}

fn init_logging() {
    let filter = build_log_filter(std::env::var("RUST_LOG").ok().as_deref());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

#[cfg(unix)]
fn restore_sigpipe() {
    // SAFETY: restoring the default disposition has no preconditions.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
}

#[cfg(not(unix))]
fn restore_sigpipe() {}

#[derive(Parser)]
#[command(about = "Run and inspect a Braid overlay node", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Experimental LAN and relay enrollment.
    #[command(subcommand)]
    Pair(pairing::Pair),
    /// Manage network membership through the local admin endpoint.
    Membership(membership::Membership),
    /// Start the desktop wizard. Creates a profile on first use.
    Desktop {
        #[arg(long)]
        profile: Option<PathBuf>,
        #[arg(long, value_enum)]
        mode: Option<desktop::Mode>,
        /// Skip the browser and optional desktop tray icon.
        #[arg(long)]
        no_open: bool,
    },
    /// Generate a private identity file and print the public key.
    Keygen {
        #[arg(long, default_value = "identity.key")]
        out: PathBuf,
    },
    /// Create a new node configuration and identity without overwriting existing files.
    Init {
        #[arg(long, default_value = "braid.yaml")]
        config: PathBuf,
        /// Node name; defaults to the sanitized hostname plus a short identity suffix.
        #[arg(long)]
        name: Option<String>,
        /// Dedicated IPv4 subnet shared by all peers. Avoid LAN, VPN and container routes.
        #[arg(long, default_value = init::DEFAULT_CIDR)]
        cidr: ipnet::Ipv4Net,
        /// This node's unique address in --cidr. Defaults to a random usable host.
        #[arg(long)]
        ip: Option<std::net::Ipv4Addr>,
    },
    /// Sign, stage, and inspect component releases.
    #[command(subcommand)]
    Release(release::ReleaseCommand),
    /// Parse and validate a Braid configuration file.
    CheckConfig {
        #[arg(long)]
        config: PathBuf,
        /// Also resolve the enabled channels using this executable.
        #[arg(long)]
        runtime: bool,
    },
    /// Check local configuration offline or inspect the running node with --live.
    /// Exit 0 for success or warnings, 1 for failed checks, 2 for invalid arguments.
    Doctor {
        #[arg(long, required_unless_present = "live", conflicts_with = "live")]
        config: Option<PathBuf>,
        #[arg(long)]
        live: bool,
        #[arg(long, requires = "live")]
        admin_sock: Option<PathBuf>,
        /// Send an authenticated probe to this configured peer.
        #[arg(long, requires = "live")]
        peer: Option<String>,
        /// Also try this application TCP port through the peer's overlay IP.
        #[arg(long, requires = "peer", value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
        #[arg(long)]
        json: bool,
    },
    /// Read structured, redacted node events. Use --config for offline history.
    Logs(support::Logs),
    /// Print a redacted support report or save a private JSON file.
    Diagnose {
        #[arg(long)]
        admin_sock: Option<PathBuf>,
        /// Include an authenticated probe result, omitting the peer name.
        #[arg(long)]
        peer: Option<String>,
        /// Also test a known TCP service. Neither address nor port is exported.
        #[arg(long, requires = "peer", value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
        #[arg(long, num_args = 0..=1, default_missing_value = "braid-diagnostics.json")]
        export: Option<PathBuf>,
    },
    /// Check for signed updates without installing or restarting.
    Updates {
        #[arg(long)]
        admin_sock: Option<PathBuf>,
        #[arg(long)]
        check: bool,
        #[arg(long)]
        json: bool,
    },
    /// Run the Braid node in the foreground.
    Up {
        #[arg(long)]
        config: PathBuf,
        /// Start the engine and admin endpoint without system TUN or hosts changes.
        #[arg(long)]
        no_tun: bool,
        #[arg(long)]
        admin_sock: Option<PathBuf>,
        /// Loopback address for the local management panel.
        #[arg(long, default_value = "127.0.0.1:7735")]
        ui: std::net::SocketAddr,
        /// Serve the independent read-only v1 API on a loopback socket (off by default).
        #[arg(long, value_name = "IP:PORT", value_parser = read_api_addr)]
        read_api: Option<std::net::SocketAddr>,
        /// Do not serve the web panel.
        #[arg(long)]
        no_ui: bool,
        /// Serve the web panel without opening a browser.
        #[arg(long)]
        no_open: bool,
    },
    /// Show the peer × link matrix.
    Status {
        #[arg(long)]
        admin_sock: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Explain the current path and duplication policy for an interactive packet, without sending traffic.
    Explain {
        peer: String,
        #[arg(long)]
        admin_sock: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Run a program with the selected application proxy. Only works for apps
    /// that honor proxy environment variables.
    ///
    /// Overrides HTTP_PROXY, HTTPS_PROXY, ALL_PROXY and their lowercase forms,
    /// and clears NO_PROXY and no_proxy for this program. No system settings change.
    Via {
        #[arg(long)]
        admin_sock: Option<PathBuf>,
        /// Program and arguments, passed directly without shell expansion.
        #[arg(last = true, required = true, num_args = 1.., value_name = "PROGRAM")]
        argv: Vec<std::ffi::OsString>,
    },
    /// Measure each link and the fused path to a peer.
    Ping {
        peer: String,
        #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u16).range(1..=100))]
        count: u16,
        #[arg(long)]
        admin_sock: Option<PathBuf>,
    },
    /// Re-elect the resident channels.
    Probe {
        /// Probe all configured channels (the default).
        #[arg(long)]
        all: bool,
        #[arg(long)]
        admin_sock: Option<PathBuf>,
    },
    /// Wake a channel and hold it awake.
    Wake {
        driver: String,
        #[arg(long)]
        admin_sock: Option<PathBuf>,
    },
    /// Release a manual wake hold and request that a channel sleep.
    Sleep {
        driver: String,
        #[arg(long)]
        admin_sock: Option<PathBuf>,
    },
    /// Show recent routing events.
    Events {
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        admin_sock: Option<PathBuf>,
    },
    /// Show channel state and local traffic counters.
    Components {
        #[arg(long)]
        admin_sock: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Print a ticket another node consumes to add this node.
    Invite {
        #[arg(long)]
        config: PathBuf,
        /// Address another node can dial; defaults to this host's IPv4 addresses.
        #[arg(long = "endpoint")]
        endpoints: Vec<std::net::SocketAddr>,
    },
    /// Add a peer described by a ticket and print the ticket that peer consumes.
    Join {
        ticket: String,
        #[arg(long)]
        config: PathBuf,
        /// New node on 10.173.0.0/16. For other subnets, run init --cidr before join.
        #[arg(long)]
        ip: Option<std::net::Ipv4Addr>,
        #[arg(long)]
        name: Option<String>,
    },
    #[cfg(unix)]
    #[command(hide = true)]
    ServiceRun(service::Launch),
    #[cfg(unix)]
    #[command(hide = true)]
    ServiceWatch {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        started: u64,
        #[arg(long)]
        parent: u32,
    },
    /// Install the node as a supervised service that starts at boot.
    #[cfg(unix)]
    Install {
        #[arg(long)]
        config: PathBuf,
        /// Start without the web panel.
        #[arg(long)]
        no_ui: bool,
        /// Serve the panel but never try to open a browser (headless hosts).
        #[arg(long)]
        no_open: bool,
    },
    /// Remove the service installed by `braid install`.
    #[cfg(unix)]
    Uninstall,
}

#[tokio::main]
async fn main() -> Result<()> {
    // Tailscale and the other transports enable different rustls providers.
    #[cfg(any(feature = "tailscale-rs", feature = "embedded"))]
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    #[cfg(windows)]
    if std::env::args_os().len() == 1 && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        init_logging();
        if let Err(error) = desktop::run(None, None, false).await {
            eprintln!("{error:#}\n按回车关闭");
            let _ = std::io::stdin().read_line(&mut String::new());
            std::process::exit(1);
        }
        return Ok(());
    }
    let cli = Cli::parse();
    // The daemon writes to child command pipes and must unwind its route guards on errors.
    if !matches!(cli.command, Command::Up { .. } | Command::Desktop { .. }) {
        restore_sigpipe();
    }
    match cli.command {
        #[cfg(unix)]
        Command::ServiceRun(launch) => launch.run()?,
        #[cfg(unix)]
        Command::ServiceWatch { config, started, parent } => service::watch(&config, started, parent).await?,
        Command::Pair(p) => p.run().await?,
        Command::Membership(command) => command.run().await?,
        Command::Desktop {
            profile,
            mode,
            no_open,
        } => {
            init_logging();
            desktop::run(profile, mode, no_open).await?;
        }
        Command::Release(command) => command.run()?,
        Command::Keygen { out } => {
            let identity = Identity::generate();
            identity
                .write(&out)
                .with_context(|| format!("write identity to {}", out.display()))?;
            println!("{}", identity.public_key_string());
        }
        Command::Init { config, name, ip, cidr } => {
            let summary = init::run_with_cidr(&config, name.as_deref(), ip, cidr)?;
            println!("已创建本机 {}  ·  {}", summary.node, summary.ip);
            println!("Config: {}", summary.config_path.display());
            println!(
                "Identity: {} ({})",
                summary.identity_path.display(),
                summary.public_key
            );
        }
        Command::CheckConfig { config, runtime } => {
            let parsed = BraidConfig::load(&config)?;
            if runtime {
                EngineOptions::from_config(&parsed, config.parent().unwrap_or(Path::new(".")))?;
            }
            println!(
                "Configuration valid for {} ({})",
                parsed.node, parsed.overlay.ip
            );
        }
        Command::Doctor { config, live: _, admin_sock, peer, port, json } => {
            let passed = match config {
                Some(path) => doctor::run(&path, json),
                None => support::live(admin_sock, peer, port, json).await,
            };
            if !passed { std::process::exit(1); }
        }
        Command::Logs(options) => options.run().await?,
        Command::Diagnose { admin_sock, peer, port, export } => {
            support::diagnose(admin_sock, peer.as_deref(), port, export).await?
        }
        Command::Updates { admin_sock, check, json } => support::updates(admin_sock, check, json).await?,
        Command::Up {
            config,
            no_tun,
            admin_sock,
            ui,
            read_api,
            no_ui,
            no_open,
        } => {
            init_logging();
            run_node(
                &config,
                no_tun,
                admin_sock.unwrap_or_else(admin::default_socket_path),
                (!no_ui).then_some((ui, !no_open)),
                read_api,
                false,
            )
            .await?;
        }
        Command::Status { admin_sock, json } => {
            let path = admin_sock.unwrap_or_else(admin::default_socket_path);
            let status: EngineStatus = admin::call(&path, "status", json!({})).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                print_status(&status);
            }
        }
        Command::Explain {
            peer,
            admin_sock,
            json,
        } => {
            let path = admin_sock.unwrap_or_else(admin::default_socket_path);
            let status: EngineStatus = admin::call(&path, "status", json!({})).await?;
            let target = status
                .peers
                .get(&peer)
                .with_context(|| format!("unknown peer {peer}"))?;
            let route = target
                .explanation
                .as_ref()
                .context("running daemon lacks route explanations")?;
            if json {
                println!("{}", serde_json::to_string_pretty(route)?);
            } else {
                print_explanation(&peer, route);
            }
        }
        Command::Via { admin_sock, argv } => {
            let path = admin_sock.unwrap_or_else(admin::default_socket_path);
            via::run(&path, &argv).await?;
        }
        Command::Ping {
            peer,
            count,
            admin_sock,
        } => {
            let path = admin_sock.unwrap_or_else(admin::default_socket_path);
            let result: PingResult =
                admin::call(&path, "ping", json!({ "peer": peer, "count": count })).await?;
            print_ping(&result.peer, &result.rounds);
        }
        Command::Probe { admin_sock, .. } => {
            let path = admin_sock.unwrap_or_else(admin::default_socket_path);
            let _: Value = admin::call(&path, "probe_all", json!({})).await?;
            println!("Requested channel re-election.");
        }
        Command::Wake { driver, admin_sock } => {
            let path = admin_sock.unwrap_or_else(admin::default_socket_path);
            let _: Value = admin::call(&path, "wake", json!({ "driver": driver })).await?;
            println!("Wake requested for {driver}.");
        }
        Command::Sleep { driver, admin_sock } => {
            let path = admin_sock.unwrap_or_else(admin::default_socket_path);
            let _: Value = admin::call(&path, "sleep", json!({ "driver": driver })).await?;
            println!("Sleep requested for {driver}.");
        }
        Command::Events { limit, admin_sock } => {
            let path = admin_sock.unwrap_or_else(admin::default_socket_path);
            let events: Vec<RouterEvent> =
                admin::call(&path, "events", json!({ "limit": limit })).await?;
            for event in events {
                println!(
                    "{}  {}  {} → {}  {:?}  {} ms",
                    event.timestamp,
                    event.peer,
                    event.old_link.as_deref().unwrap_or("—"),
                    event.new_link.as_deref().unwrap_or("—"),
                    event.reason,
                    event.detection_ms
                );
            }
        }
        Command::Invite { config, endpoints } => {
            let ticket = invite(&config, endpoints)?;
            println!("{}", ticket.encode());
            eprintln!("On a new node, run `braid init --cidr <shared subnet> --ip <unused address> --name <name>` first. Then run `braid join <ticket> --config braid.yaml`.");
        }
        Command::Join {
            ticket,
            config,
            ip,
            name,
        } => {
            let reply = join(&ticket, &config, ip, name)?;
            println!("{}", reply.encode());
            eprintln!(
                "Peer saved to {}. For a new pair, import this reply on the inviter with `braid join <reply> --config braid.yaml`. Restart running nodes to apply CLI edits.",
                config.display()
            );
        }
        #[cfg(unix)]
        Command::Install {
            config,
            no_ui,
            no_open,
        } => {
            let report = service::install(&config, !no_ui, !no_open)?;
            println!(
                "Installed {} at {}; the node now starts at boot and restarts on failure.",
                report.manager,
                report.unit.display()
            );
            println!("Logs: braid status / journalctl -u braid -f");
        }
        #[cfg(unix)]
        Command::Uninstall => {
            service::uninstall()?;
            println!("Service removed. Configuration, state and keys are untouched.");
        }
        Command::Components { admin_sock, json } => {
            let path = admin_sock.unwrap_or_else(admin::default_socket_path);
            let components: Value = admin::call(&path, "components", json!({})).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&components)?);
            } else {
                print_components(&serde_json::from_value::<Vec<ComponentStatus>>(components)?);
            }
        }
    }
    Ok(())
}

fn invite(config_path: &Path, endpoints: Vec<std::net::SocketAddr>) -> Result<Ticket> {
    let config = BraidConfig::load(config_path)?;
    let base = config_path
        .parent()
        .context("configuration has no parent directory")?;
    let identity = Identity::load(config.private_key_path(base))?;
    let direct = if endpoints.is_empty() {
        ticket::local_ticket_endpoints(&config)
    } else {
        endpoints
    };
    Ok(Ticket::of(&config, identity.public_key_string(), direct))
}

fn join(
    text: &str,
    config_path: &Path,
    ip: Option<std::net::Ipv4Addr>,
    name: Option<String>,
) -> Result<Ticket> {
    let incoming = Ticket::decode(text)?;
    if config_path.exists() {
        let config = BraidConfig::load(config_path)?;
        ticket::check_conflict(&config, &incoming)?;
        ticket::merge_peer(config_path, &incoming)?;
    } else {
        let ip = ip.context("--ip is required when creating a new configuration")?;
        let default_net = init::DEFAULT_CIDR.parse::<ipnet::Ipv4Net>()?;
        anyhow::ensure!(
            default_net.contains(&ip) && default_net.contains(&incoming.overlay_ip),
            "for a custom subnet, first run `braid init --config {} --cidr <shared subnet> --ip {ip} --name <name>`, then repeat join",
            config_path.display()
        );
        let node = match name {
            Some(name) => name,
            None => local_hostname().context("pass --name to name this node")?,
        };
        ticket::bootstrap(
            config_path,
            &incoming,
            &node,
            ip,
            "[::]:7733".parse().context("listen address")?,
        )?;
    }
    ensure_identity(config_path)?;
    invite(config_path, Vec::new())
}

/// A node cannot answer a ticket without a key, so create one when the config has none.
fn ensure_identity(config_path: &Path) -> Result<()> {
    let config = BraidConfig::load(config_path)?;
    let base = config_path
        .parent()
        .context("configuration has no parent directory")?;
    let path = config.private_key_path(base);
    if path.exists() {
        return Ok(());
    }
    let identity = Identity::generate();
    identity.write(&path)?;
    eprintln!(
        "Generated {} for {}",
        identity.public_key_string(),
        path.display()
    );
    Ok(())
}

#[cfg(unix)]
fn local_hostname() -> Option<String> {
    std::env::var("HOSTNAME").ok().or_else(hostname_from_uname)
}

#[cfg(unix)]
fn hostname_from_uname() -> Option<String> {
    let output = std::process::Command::new("uname")
        .arg("-n")
        .output()
        .ok()?;
    let name = String::from_utf8(output.stdout).ok()?;
    let name = name.trim().to_lowercase();
    (!name.is_empty()).then_some(name)
}

#[cfg(windows)]
fn local_hostname() -> Option<String> {
    let name = std::env::var("COMPUTERNAME").ok()?;
    let name = name.trim().to_lowercase();
    (!name.is_empty()).then_some(name)
}

#[cfg(unix)]
fn system_hosts_path() -> PathBuf {
    PathBuf::from("/etc/hosts")
}

#[cfg(windows)]
fn system_hosts_path() -> PathBuf {
    std::env::var_os("SystemRoot")
        .filter(|root| !root.is_empty())
        .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
        .join(r"System32\drivers\etc\hosts")
}

fn read_api_addr(input: &str) -> std::result::Result<std::net::SocketAddr, String> {
    let addr = input
        .parse::<std::net::SocketAddr>()
        .map_err(|error| error.to_string())?;
    if !addr.ip().is_loopback() {
        return Err("read-only API requires loopback".into());
    }
    Ok(addr)
}

async fn run_node(
    config_path: &Path,
    no_tun: bool,
    socket: PathBuf,
    ui: Option<(std::net::SocketAddr, bool)>,
    read_api: Option<std::net::SocketAddr>,
    desktop: bool,
) -> Result<()> {
    let config_path = config_path
        .canonicalize()
        .with_context(|| format!("locate configuration {}", config_path.display()))?;
    let base = config_path
        .parent()
        .context("configuration has no parent directory")?;
    let state_dir = base.join("state");
    #[cfg(unix)]
    service::reap_watchdog();
    let pending =
        match check_pending_for_profile(&state_dir, &std::env::current_exe()?, &config_path)? {
            RollbackOutcome::RolledBack(path) => anyhow::bail!(
                "core upgrade failed stability check; rolled back to previous binary {}",
                path.display()
            ),
            RollbackOutcome::Pending(upgrade) => Some(upgrade),
            RollbackOutcome::None => None,
        };
    let config = BraidConfig::load(&config_path)?;
    let identity = Identity::load(config.private_key_path(base))?;
    let mut options = EngineOptions::from_config(&config, base)?;
    options.config_path = Some(config_path.clone());
    options.base_dir = Some(base.to_path_buf());
    #[cfg(unix)]
    let shutdown = {
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        async move {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
            }
            Ok::<(), std::io::Error>(())
        }
    };
    #[cfg(windows)]
    let shutdown = {
        let mut interrupt = tokio::signal::windows::ctrl_c()?;
        let mut console_break = tokio::signal::windows::ctrl_break()?;
        async move {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = console_break.recv() => {}
            }
            Ok::<(), std::io::Error>(())
        }
    };
    tokio::pin!(shutdown);

    let (device, channel): (Arc<dyn PacketDevice>, _) = if no_tun {
        let (device, channel) = ChannelPacketDevice::new(config.overlay.mtu, 16);
        (Arc::new(device), Some(channel))
    } else {
        #[cfg(target_os = "android")]
        anyhow::bail!("Android CLI requires --no-tun. Use the Android app for VpnService.");
        #[cfg(not(target_os = "android"))]
        {
        use braid_core::tun::TunDevice;
        let tun = TunDevice::new(config.overlay.ip, config.overlay.cidr, config.overlay.mtu)?;
        options.tun_name = Some(tun.name().context("resolve TUN interface name")?);
        (Arc::new(tun), None)
        }
    };
    let hosts_path = system_hosts_path();
    let mut hosts = if !no_tun && config.overlay.hosts_sync {
        let node = std::iter::once((config.node.as_str(), config.overlay.ip));
        let peers = config
            .peers
            .iter()
            .map(|(name, peer)| (name.as_str(), peer.ip));
        Some(
            HostsSync::install(&hosts_path, node.chain(peers))
                .with_context(|| format!("update {}", hosts_path.display()))?,
        )
    } else {
        None
    };

    let mut engine = tokio::select! {
        biased;
        result = &mut shutdown => return result.context("listen for shutdown"),
        result = BraidEngine::start(config.clone(), identity, device, options) => result?,
    };
    let admin = match AdminServer::start(&socket, engine.handle()).await {
        Ok(admin) => admin,
        Err(error) => {
            let _ = engine.shutdown().await;
            return Err(error);
        }
    };
    let api = match read_api {
        Some(addr) => match braid_core::api_v1::Server::start(addr, engine.handle()).await {
            Ok(server) => {
                eprintln!("Read-only API: http://{}/api/v1/status", server.addr());
                Some(server)
            }
            Err(error) => {
                let _ = engine.shutdown().await;
                return Err(error.context("start read-only API"));
            }
        },
        None => None,
    };
    let mut tray = None;
    let panel = match ui {
        Some((addr, open)) => {
            let mut result = WebUi::start(addr, engine.handle(), &config, base, &config_path).await;
            if desktop
                && result
                    .as_ref()
                    .err()
                    .and_then(|e| e.downcast_ref::<std::io::Error>())
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)
            {
                result = WebUi::start(
                    std::net::SocketAddr::new(addr.ip(), 0),
                    engine.handle(),
                    &config,
                    base,
                    &config_path,
                )
                .await;
            }
            match result {
                Ok(panel) => {
                    eprintln!("Braid panel: http://{}/", panel.addr());
                    if desktop && open {
                        tray = tray::start(panel.addr());
                    } else if open {
                        if let Err(error) = braid_core::webui::open_browser(panel.addr()) {
                            eprintln!("Could not open the browser: {error}");
                        }
                    }
                    Some(panel)
                }
                Err(error) => {
                    if desktop {
                        engine.shutdown().await?;
                        return Err(error.context("无法启动本机管理页"));
                    }
                    if pending.is_some() {
                        engine.shutdown().await?;
                        return Err(error.context("start web panel during core upgrade"));
                    }
                    eprintln!("Web panel disabled: {error}");
                    None
                }
            }
        }
        None => None,
    };
    let mut confirmation = pending.map(|boot| {
        let handle = engine.handle();
        let config_path = config_path.clone();
        tokio::spawn(async move {
            upgrade::confirm_boot(&handle, &config_path, &state_dir, &socket, &boot, no_tun).await
        })
    });
    let drain =
        channel.map(|mut port| tokio::spawn(async move { while port.recv().await.is_some() {} }));
    let result = loop {
        tokio::select! {
            result = &mut shutdown => break result.context("listen for shutdown"),
            result = engine.wait() => break result,
            checked = async { confirmation.as_mut().unwrap().await }, if confirmation.is_some() => {
                confirmation = None;
                match checked {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => break Err(err),
                    Err(err) => break Err(err.into()),
                }
            }
        }
    };
    if let Some(confirmation) = confirmation { confirmation.abort(); }
    drop(tray);
    drop(api);
    drop(panel);
    drop(admin);
    let stopped = engine.shutdown().await;
    if let Some(drain) = drain {
        drain.abort();
    }
    let removed = if let Some(hosts) = &mut hosts {
        hosts
            .remove()
            .with_context(|| format!("remove Braid entries from {}", hosts_path.display()))
    } else {
        Ok(())
    };
    result.and(stopped).and(removed)
}

fn print_status(status: &EngineStatus) {
    println!("{} ({})", status.node, status.overlay_ip);
    if let Some(pid) = status.pid {
        let rss = status.rss_bytes.map_or_else(String::new, |bytes| {
            format!("  RSS {:.1} MiB", bytes as f64 / 1_048_576.0)
        });
        println!("Braid PID {pid}{rss}");
    }
    println!(
        "{:<18} {:<35} {:<27} {:>10} {:>8} {:<7} Route",
        "Peer", "Link", "State", "RTT", "Loss", "Path"
    );
    for (name, peer) in &status.peers {
        if peer.links.is_empty() {
            println!("{name:<18} —");
        }
        for link in &peer.links {
            let state = match link.state {
                LinkState::Sleeping => "asleep".into(),
                state => format!("{state:?}"),
            };
            let route = if link.primary {
                "primary"
            } else if link.backup {
                "backup"
            } else {
                "—"
            };
            use braid_core::link_router::DirectKind;
            let path = if let Some(kind) = link.direct_kind {
                match kind {
                    DirectKind::Lan => "LAN",
                    DirectKind::Private => "private",
                    DirectKind::P2p => "P2P",
                    DirectKind::Derp => "DERP",
                    DirectKind::TcpRelay => "TCP",
                }
            } else if link.tcp {
                "TCP"
            } else if link.relay {
                "relay"
            } else {
                "direct"
            };
            let rtt = link
                .rtt_ms
                .map_or_else(|| "—".into(), |rtt| format!("{rtt:.1} ms"));
            println!(
                "{name:<18} {:<35} {state:<27} {rtt:>10} {:>7.1}% {path:<7} {route}",
                link.id,
                link.loss_rate * 100.0
            );
        }
    }
}

fn print_components(components: &[ComponentStatus]) {
    println!(
        "{:<12} {:<10} {:<7} {:>10} {:>10}  {:<24} Residency",
        "Channel", "State", "Online", "TX packets", "RX packets", "Local endpoint"
    );
    for component in components {
        let state = match component.state {
            DriverLifecycle::Disabled => "disabled",
            DriverLifecycle::Sleeping => "asleep",
            DriverLifecycle::Starting => "starting",
            DriverLifecycle::Running => "running",
            DriverLifecycle::Stopping => "stopping",
        };
        let reasons = if component.pinned_by.is_empty() {
            "—".into()
        } else {
            component.pinned_by.join(", ")
        };
        let driver = component.driver.as_str();
        let info = component.sidecar.as_ref();
        let addr = component
            .direct_addr
            .or_else(|| {
                let start = info?.start.as_ref()?;
                Some(std::net::SocketAddr::new(
                    start.self_underlay_ip,
                    start.listen_port,
                ))
            })
            .map_or_else(|| "—".into(), |addr| addr.to_string());
        let online = if component.online { "yes" } else { "no" };
        let stats = &component.stats;
        println!(
            "{driver:<12} {state:<10} {online:<7} {:>10} {:>10}  {addr:<24} {reasons}",
            stats.tx_packets, stats.rx_packets
        );
        if component.mock_loopback {
            println!("  Loopback mock");
        } else if let Some(detail) = &component.detail {
            println!("  {detail}");
        }
        if let Some(error) = component
            .last_error
            .as_deref()
            .or_else(|| info?.last_error.as_deref())
        {
            println!("  {error}");
        }
    }
}

fn print_explanation(peer: &str, route: &RouteExplanation) {
    let reason = match route.reason {
        RouteReason::NoPath => "no usable path",
        RouteReason::NoBackup => "no backup available",
        RouteReason::MissingRtt => "waiting for RTT samples",
        RouteReason::RttDiffTooHigh => "backup RTT difference at or above the limit",
        RouteReason::BackupLossTooHigh => "backup loss at or above the limit",
        RouteReason::RateLimitReached => "peer egress reached the one-second limit",
        RouteReason::Duplicate => "both paths eligible",
    };
    println!(
        "{peer}  {} online path(s)  {}-byte IPv4 simulation (assuming small interactive classification)",
        route.online_paths, route.packet_bytes
    );
    println!("Primary: {}", route.primary.as_deref().unwrap_or("—"));
    println!(
        "Backup candidate: {}",
        route.backup.as_deref().unwrap_or("—")
    );
    let action = if route.duplicate {
        "duplicate"
    } else if route.primary.is_some() {
        "primary only"
    } else {
        "no send"
    };
    println!("Decision: {action} ({reason})");
    if route.primary.is_some() {
        let limit = route.rate_limit_bytes_per_sec;
        let bytes = route
            .projected_egress_bytes
            .map_or_else(|| format!(">= {limit}"), |n| n.to_string());
        println!("1s peer egress including simulated packet: {bytes} B (must be < {limit} B)");
    }
    if let Some(delta) = route.rtt_diff_ms {
        println!(
            "Backup RTT minus primary: {delta:.2} ms (must be < {} ms)",
            route.max_rtt_diff_ms
        );
    }
    if let Some(loss) = route.backup_loss_rate {
        println!(
            "Backup loss: {:.1}% (must be < {:.1}%)",
            100.0 * loss,
            100.0 * route.max_backup_loss_rate
        );
    }
}

fn print_ping(peer: &str, rounds: &[PingRound]) {
    let links: BTreeSet<_> = rounds.iter().flat_map(|round| round.links.keys()).collect();
    for link in links.into_iter().map(String::as_str).chain(["fused"]) {
        let mut sent = 0;
        let mut replies = 0;
        let mut total = 0.0;
        let mut skipped = std::collections::BTreeMap::new();
        for round in rounds {
            if let Some(reason) = round.skipped.get(link) {
                *skipped.entry(reason).or_insert(0usize) += 1;
                continue;
            }
            let sample = if link == "fused" {
                round.fused_ms
            } else if let Some(sample) = round.links.get(link) {
                *sample
            } else {
                continue;
            };
            sent += 1;
            if let Some(rtt) = sample {
                total += rtt;
                replies += 1;
            }
        }
        let mut result = if sent == 0 {
            "not probed".to_string()
        } else {
            format!("{replies}/{sent} replies")
        };
        if replies != 0 {
            result.push_str(&format!("  avg {:.2} ms", total / f64::from(replies)));
        }
        for (reason, count) in skipped {
            result.push_str(&format!("  skipped {count} ({reason})"));
        }
        println!("{peer}  {link}  {result}");
    }
}

#[cfg(test)]
mod logging_tests {
    use super::*;

    #[test]
    fn default_log_filter_enables_info_and_respects_rust_log() {
        let default = build_log_filter(None).to_string();
        assert!(default.contains("braid_core=info"), "got {default}");
        assert!(default.contains("braid_direct=info"), "got {default}");
        assert!(default.contains("braid_cli=info"), "got {default}");
        assert_eq!(build_log_filter(Some("   ")).to_string(), default);
        assert_eq!(
            build_log_filter(Some("braid_core=debug,warn")).to_string(),
            "braid_core=debug,warn"
        );
    }
}

#[cfg(test)]
mod read_api_tests {
    use super::*;

    #[test]
    fn read_api_is_opt_in_and_independent_of_panel() {
        let args = ["braid", "up", "--config", "braid.yaml", "--no-ui"];
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(cli.command, Command::Up { read_api: None, .. }));
        let with_api = |addr| Cli::try_parse_from(args.into_iter().chain(["--read-api", addr]));
        assert!(with_api("0.0.0.0:7747").is_err());
        let cli = with_api("127.0.0.1:7747").unwrap();
        assert!(matches!(
            cli.command,
            Command::Up { read_api: Some(addr), no_ui: true, .. } if addr.port() == 7747
        ));
    }
}
