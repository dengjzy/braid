//! Host IPv4 routing for exit nodes. Install bypasses before diverting traffic
//! and record each successful mutation so a partial setup can also be undone.
use crate::config::{ExitMode, ExitNodeConfig};
use crate::transport::DirectTransport;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use anyhow::Context;
use anyhow::{ensure, Result};
use ipnet::Ipv4Net;
use std::collections::BTreeSet;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::io::Write;
use std::net::Ipv4Addr;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::process::{Command, Stdio};
use std::sync::Arc;

#[cfg(any(target_os = "linux", target_os = "macos"))]
const LAN_NETS: [&str; 4] = [
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "100.64.0.0/10",
];

#[derive(Debug, PartialEq, Eq)]
enum Role {
    Client {
        allow_lan: bool,
        peers: BTreeSet<Ipv4Addr>,
    },
    Server,
}

#[derive(Debug, PartialEq, Eq)]
struct Routes {
    role: Role,
    overlay: Ipv4Net,
    #[cfg(target_os = "macos")]
    physical: Physical,
}

pub struct ExitRouteManager {
    tun_name: Option<String>,
    #[cfg(target_os = "macos")]
    direct: Option<Arc<DirectTransport>>,
    installed: Option<Routes>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    undo: Vec<Undo>,
    pub os_route_active: bool,
    pub os_route_error: Option<String>,
}

impl ExitRouteManager {
    pub(crate) fn tun_name(&self) -> Option<&str> {
        self.tun_name.as_deref()
    }

    pub fn new(tun_name: Option<String>, _direct: Option<Arc<DirectTransport>>) -> Self {
        Self {
            tun_name,
            #[cfg(target_os = "macos")]
            direct: _direct,
            installed: None,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            undo: Vec::new(),
            os_route_active: false,
            os_route_error: None,
        }
    }

    pub fn reconcile(
        &mut self,
        config: &ExitNodeConfig,
        overlay: Ipv4Net,
        peers: &BTreeSet<Ipv4Addr>,
    ) {
        if let Err(error) = self.apply(config, overlay, peers) {
            let mut message = format!("{error:#}");
            if let Err(cleanup) = self.cleanup() {
                message.push_str(&format!(". Cleanup failed: {cleanup:#}"));
            }
            self.os_route_error = Some(message);
        }
    }

    /// Refresh the default physical interface on macOS and learned direct endpoints on both OSes.
    pub fn reconcile_macos_interface(
        &mut self,
        config: &ExitNodeConfig,
        overlay: Ipv4Net,
        peers: &BTreeSet<Ipv4Addr>,
    ) {
        self.reconcile(config, overlay, peers);
    }

    fn apply(
        &mut self,
        config: &ExitNodeConfig,
        overlay: Ipv4Net,
        peers: &BTreeSet<Ipv4Addr>,
    ) -> Result<()> {
        let Some(tun) = self.tun_name.clone() else {
            return Ok(());
        };
        let role = if config.advertise {
            ensure!(config.use_node.is_none(), "conflicting exit node roles");
            Role::Server
        } else if config.use_node.is_some() && config.mode == ExitMode::Tun {
            Role::Client {
                allow_lan: config.allow_lan,
                peers: peers
                    .iter()
                    .copied()
                    .filter(|ip| usable_underlay(*ip, overlay))
                    .collect(),
            }
        } else {
            return self.cleanup();
        };
        ensure!(valid_interface(&tun), "invalid TUN interface name");
        let routes = Routes {
            role,
            overlay: overlay.trunc(),
            #[cfg(target_os = "macos")]
            physical: discover_physical()?,
        };
        if self.installed.as_ref() == Some(&routes) {
            return Ok(());
        }
        self.cleanup()?;
        self.install(&tun, &routes)?;
        self.installed = Some(routes);
        self.os_route_active = true;
        Ok(())
    }

    pub fn disable(&mut self) {
        if let Err(error) = self.cleanup() {
            self.os_route_error = Some(format!("{error:#}"));
            tracing::warn!("exit route cleanup failed: {error:#}");
        }
    }

    fn cleanup(&mut self) -> Result<()> {
        self.installed = None;
        self.os_route_active = false;
        self.os_route_error = None;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.rollback_to(0)?;
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn rollback_to(&mut self, checkpoint: usize) -> Result<()> {
        let mut pending = Vec::new();
        let mut errors = Vec::new();
        for action in self.undo.drain(checkpoint..).rev() {
            if let Err(error) = action.run() {
                errors.push(format!("{error:#}"));
                pending.push(action);
            }
        }
        pending.reverse();
        self.undo.extend(pending);
        ensure!(errors.is_empty(), "{}", errors.join(", "));
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn install(&mut self, _tun: &str, _routes: &Routes) -> Result<()> {
        anyhow::bail!("exit routing is unsupported on this platform");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn run_and_undo(&mut self, program: &'static str, args: &[&str], undo: &[&str]) -> Result<()> {
        run(program, args, None)?;
        self.undo.push(Undo::command(program, undo));
        Ok(())
    }
}

impl Drop for ExitRouteManager {
    fn drop(&mut self) {
        self.disable();
    }
}

fn usable_underlay(ip: Ipv4Addr, overlay: Ipv4Net) -> bool {
    !overlay.contains(&ip)
        && !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !ip.is_link_local()
        && !ip.is_broadcast()
}

// Both nft and pf accept rules on stdin. Interface names interpolated into
// those rules must be single literal tokens.
fn valid_interface(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
enum Undo {
    Command(&'static str, Vec<String>),
    #[cfg(target_os = "linux")]
    Forwarding(String),
    #[cfg(target_os = "macos")]
    Unbind(Arc<DirectTransport>),
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Undo {
    fn command(program: &'static str, args: &[&str]) -> Self {
        Self::Command(program, args.iter().map(|s| s.to_string()).collect())
    }

    fn run(&self) -> Result<()> {
        match self {
            Self::Command(program, args) => {
                let args = args.iter().map(String::as_str).collect::<Vec<_>>();
                match run(program, &args, None) {
                    // The OS may already have removed a route with its interface.
                    Err(error) if already_absent(&error) => Ok(()),
                    result => result.map(|_| ()),
                }
            }
            #[cfg(target_os = "linux")]
            Self::Forwarding(original) => {
                std::fs::write(IP_FORWARD, original).context("restore IPv4 forwarding")
            }
            #[cfg(target_os = "macos")]
            Self::Unbind(direct) => direct.bind_to_interface(None).context("unbind direct UDP"),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, thiserror::Error)]
#[error("{program} {args} failed ({status}): {output}")]
struct CommandFailure {
    program: String,
    args: String,
    status: std::process::ExitStatus,
    output: String,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn already_absent(error: &anyhow::Error) -> bool {
    error.downcast_ref::<CommandFailure>().is_some_and(|f| {
        matches!(f.program.as_str(), "ip" | "nft" | "route")
            && [
                "No such file or directory",
                "not in table",
                "FIB table does not exist",
                "No such process",
            ]
            .iter()
            .any(|needle| f.output.contains(needle))
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run(program: &str, args: &[&str], input: Option<&str>) -> Result<String> {
    let mut child = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("start {program}"))?;
    let write_result = if let Some(input) = input {
        child
            .stdin
            .take()
            .context("missing command stdin")?
            .write_all(input.as_bytes())
    } else {
        Ok(())
    };
    let output = child
        .wait_with_output()
        .with_context(|| format!("wait for {program}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // Darwin route(8) can return zero after RTM_ADD or RTM_DELETE failed.
    // In particular, treating its EEXIST diagnostic as success would later
    // remove somebody else's route. pfctl emits diagnostics on success too.
    if !output.status.success() || (program == "route" && !output.stderr.is_empty()) {
        return Err(CommandFailure {
            program: program.into(),
            args: args.join(" "),
            status: output.status,
            output: text.trim().into(),
        }
        .into());
    }
    write_result.with_context(|| format!("write {program} input"))?;
    Ok(text)
}

#[cfg(target_os = "linux")]
const IP_FORWARD: &str = "/proc/sys/net/ipv4/ip_forward";

#[cfg(target_os = "linux")]
impl ExitRouteManager {
    fn install(&mut self, tun: &str, routes: &Routes) -> Result<()> {
        use crate::transport::BRAID_FWMARK;
        let overlay = routes.overlay.to_string();
        match &routes.role {
            Role::Server => {
                let original =
                    std::fs::read_to_string(IP_FORWARD).context("read IPv4 forwarding")?;
                if original.trim() != "1" {
                    std::fs::write(IP_FORWARD, "1").context("enable IPv4 forwarding")?;
                    self.undo.push(Undo::Forwarding(original));
                }
                self.nft_table("braid_exit", &format!(
                    "chain postrouting {{ type nat hook postrouting priority srcnat; policy accept;\n\
                     iifname \"{tun}\" oifname != \"{tun}\" ip saddr {overlay} masquerade\n}}\n\
                     chain forward {{ type filter hook forward priority filter; policy accept;\n\
                     iifname \"{tun}\" oifname != \"{tun}\" ip saddr {overlay} accept\n\
                     iifname != \"{tun}\" oifname \"{tun}\" ip daddr {overlay} ct state established,related accept\n}}"
                ))?;
            }
            Role::Client { allow_lan, peers } => {
                // WireGuard also commonly uses 51820. Never overwrite another tunnel.
                match run("ip", &["-4", "route", "show", "table", "51820"], None) {
                    Ok(existing) => ensure!(
                        existing.trim().is_empty(),
                        "routing table 51820 is already in use"
                    ),
                    Err(error) if already_absent(&error) => (),
                    Err(error) => return Err(error),
                }
                let cgroup = std::fs::read_to_string("/proc/self/cgroup");
                let mark = format!("{BRAID_FWMARK:#x}");
                let mut rule = String::new();
                if let Some((level, path)) = cgroup.as_deref().ok().and_then(cgroup_v2) {
                    rule = format!(
                        "socket cgroupv2 level {level} {} meta mark set {mark}",
                        serde_json::to_string(path)?
                    );
                } else {
                    self.os_route_error = Some("no dedicated Braid cgroup v2 for channel marking. Using Direct socket marks and peer host routes".into());
                }
                if let Err(error) = self.nft_table("braid_client", &format!(
                    "chain output {{ type route hook output priority mangle; policy accept;\n{rule}\n}}"
                )) {
                    self.os_route_error = Some(format!("channel marking unavailable ({error:#}). Using Direct socket marks and peer host routes"));
                }
                self.ip_rule(&["pref", "5000", "fwmark", &mark, "lookup", "main"])?;
                self.ip_rule(&["pref", "5100", "to", &overlay, "lookup", "main"])?;
                if *allow_lan {
                    for net in LAN_NETS {
                        self.ip_rule(&["pref", "5150", "to", net, "lookup", "main"])?;
                    }
                }
                self.run_and_undo(
                    "ip",
                    &[
                        "-4", "route", "replace", "default", "dev", tun, "table", "51820",
                    ],
                    &["-4", "route", "flush", "table", "51820"],
                )?;
                // A /32 throw route falls through this table to normal host routing.
                for peer in peers {
                    run(
                        "ip",
                        &[
                            "-4",
                            "route",
                            "add",
                            "throw",
                            &format!("{peer}/32"),
                            "table",
                            "51820",
                        ],
                        None,
                    )?;
                }
                self.ip_rule(&["pref", "5200", "from", "all", "lookup", "51820"])?;
            }
        }
        Ok(())
    }

    fn ip_rule(&mut self, selectors: &[&str]) -> Result<()> {
        let add = [&["-4", "rule", "add"][..], selectors].concat();
        let del = [&["-4", "rule", "del"][..], selectors].concat();
        self.run_and_undo("ip", &add, &del)
    }

    fn nft_table(&mut self, name: &str, chains: &str) -> Result<()> {
        // "add table" succeeds for an existing table. The entire replacement is
        // a single nft transaction, including removal of stale chains.
        let rules = format!(
            "add table inet {name}\ndelete table inet {name}\ntable inet {name} {{\n{chains}\n}}\n"
        );
        run("nft", &["-f", "-"], Some(&rules))?;
        self.undo
            .push(Undo::command("nft", &["delete", "table", "inet", name]));
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn cgroup_v2(proc_cgroup: &str) -> Option<(usize, &str)> {
    let path = proc_cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))?;
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
        || path.chars().any(char::is_control)
    {
        return None;
    }
    // Interactive shells and desktop apps often share a session scope. A
    // rule for that scope would bypass the tunnel for unrelated processes.
    let dedicated = path.split('/').any(|part| {
        matches!(part, "braid" | "braid.service" | "braid.scope")
            || (part.starts_with("braid@") && part.ends_with(".service"))
    });
    if !dedicated && !exclusive_service(path).unwrap_or(false) {
        return None;
    }
    Some((path.split('/').count(), path))
}

// A custom systemd service is also suitable when its cgroup exclusively
// contains Braid and its children. Reject delegated subtrees, since the nft
// ancestor match would also cover all processes nested below this cgroup.
#[cfg(target_os = "linux")]
fn exclusive_service(path: &str) -> Option<bool> {
    use std::{fs, path::Path};
    if !path.ends_with(".service") {
        return Some(false);
    }
    let group = Path::new("/sys/fs/cgroup").join(path);
    for entry in fs::read_dir(&group).ok()? {
        if entry.ok()?.file_type().ok()?.is_dir() {
            return Some(false);
        }
    }
    let members = fs::read_to_string(group.join("cgroup.procs")).ok()?;
    Some(braid_process_tree(&members, std::process::id(), |pid| {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        status
            .lines()
            .find_map(|line| line.strip_prefix("PPid:"))?
            .trim()
            .parse()
            .ok()
    }))
}

#[cfg(target_os = "linux")]
fn braid_process_tree(members: &str, daemon: u32, parent: impl Fn(u32) -> Option<u32>) -> bool {
    let Ok(pids) = members
        .lines()
        .map(str::parse::<u32>)
        .collect::<Result<BTreeSet<_>, _>>()
    else {
        return false;
    };
    pids.contains(&daemon)
        && pids.iter().all(|&member| {
            let mut pid = member;
            for _ in 0..pids.len() {
                if pid == daemon {
                    return true;
                }
                let Some(ppid) = parent(pid).filter(|p| pids.contains(p)) else {
                    return false;
                };
                pid = ppid;
            }
            false
        })
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, PartialEq, Eq)]
struct Physical {
    iface: String,
    gateway: Ipv4Addr,
}

#[cfg(any(target_os = "macos", test))]
impl Physical {
    fn parse(iface: &str, gateway: &str) -> Option<Self> {
        if iface == "lo0" || iface.starts_with("utun") || !valid_interface(iface) {
            return None;
        }
        Some(Self {
            iface: iface.into(),
            gateway: gateway.parse().ok()?,
        })
    }
}

#[cfg(any(target_os = "macos", test))]
fn route_field<'a>(output: &'a str, field: &str) -> Option<&'a str> {
    output.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        (name.trim() == field).then(|| value.trim())
    })
}

#[cfg(any(target_os = "macos", test))]
fn parse_default_route(output: &str) -> Option<Physical> {
    Physical::parse(
        route_field(output, "interface")?,
        route_field(output, "gateway")?,
    )
}

#[cfg(any(target_os = "macos", test))]
fn parse_netstat(output: &str) -> Option<Physical> {
    let mut lines = output.lines();
    let header = lines.find(|line| line.split_whitespace().next() == Some("Destination"))?;
    let iface_index = header.split_whitespace().position(|s| s == "Netif")?;
    lines.find_map(|line| {
        let mut fields = line.split_whitespace();
        if fields.next()? != "default" {
            return None;
        }
        let gateway = fields.next()?;
        let iface = line.split_whitespace().nth(iface_index)?;
        Physical::parse(iface, gateway)
    })
}

#[cfg(target_os = "macos")]
fn discover_physical() -> Result<Physical> {
    if let Ok(output) = run("route", &["-n", "get", "default"], None) {
        if let Some(physical) = parse_default_route(&output) {
            return Ok(physical);
        }
    }
    parse_netstat(&run("netstat", &["-rn", "-f", "inet"], None)?)
        .context("no physical IPv4 default gateway")
}

#[cfg(target_os = "macos")]
const PF_ANCHOR: &str = "com.apple/braid.exit";

#[cfg(target_os = "macos")]
impl ExitRouteManager {
    fn install(&mut self, tun: &str, routes: &Routes) -> Result<()> {
        let physical = &routes.physical;
        match &routes.role {
            Role::Server => {
                let original = run("sysctl", &["-n", "net.inet.ip.forwarding"], None)?;
                if original.trim() != "1" {
                    ensure!(original.trim() == "0", "unexpected IPv4 forwarding setting");
                    self.run_and_undo(
                        "sysctl",
                        &["-w", "net.inet.ip.forwarding=1"],
                        &["-w", "net.inet.ip.forwarding=0"],
                    )?;
                }
                self.install_pf(&physical.iface, routes.overlay, None)?;
            }
            Role::Client { allow_lan, peers } => {
                if let Some(direct) = &self.direct {
                    let index = if_addrs::get_if_addrs()?
                        .iter()
                        .filter(|dev| dev.name == physical.iface)
                        .find_map(|dev| dev.index.and_then(std::num::NonZeroU32::new))
                        .context("no index for physical default interface")?;
                    direct
                        .bind_to_interface(Some(index))
                        .context("pin direct UDP to physical interface")?;
                    self.undo.push(Undo::Unbind(direct.clone()));
                }

                let gateway = physical.gateway.to_string();
                for peer in peers {
                    if *peer != physical.gateway {
                        self.macos_bypass("-host", &peer.to_string(), &gateway, tun)?;
                    }
                }
                if *allow_lan {
                    for net in LAN_NETS {
                        let lan = net.parse::<Ipv4Net>()?;
                        if !routes.overlay.contains(&lan) {
                            self.macos_bypass("-net", net, &gateway, tun)?;
                        }
                    }
                }

                let before_pf = self.undo.len();
                if let Err(error) =
                    self.install_pf(&physical.iface, routes.overlay, Some((tun, &gateway)))
                {
                    // Socket pinning and explicit routes remain available without pf.
                    self.rollback_to(before_pf)?;
                    self.os_route_error =
                        Some(format!("channel pf routing unavailable: {error:#}"));
                }
                for half in ["0.0.0.0/1", "128.0.0.0/1"] {
                    self.run_and_undo(
                        "route",
                        &["-n", "add", "-net", half, "-interface", tun],
                        &["-n", "delete", "-net", half, "-interface", tun],
                    )?;
                }
            }
        }
        Ok(())
    }

    fn macos_bypass(&mut self, kind: &str, dest: &str, gateway: &str, tun: &str) -> Result<()> {
        match self.run_and_undo(
            "route",
            &["-n", "add", kind, dest, gateway],
            &["-n", "delete", kind, dest, gateway],
        ) {
            Err(error)
                if error
                    .downcast_ref::<CommandFailure>()
                    .is_some_and(|f| f.output.contains("File exists")) =>
            {
                let address = dest
                    .split('/')
                    .next()
                    .context("missing bypass destination")?;
                let current = run("route", &["-n", "get", address], None)?;
                ensure!(
                    route_field(&current, "interface").is_some_and(|iface| iface != tun),
                    "existing route for {dest} does not bypass {tun}"
                );
                // This route belongs to the OS or another administrator.
                Ok(())
            }
            other => other,
        }
    }

    fn install_pf(
        &mut self,
        iface: &str,
        overlay: Ipv4Net,
        client: Option<(&str, &str)>,
    ) -> Result<()> {
        // Only install inside an anchor actually called by the host ruleset.
        let nat_rules = run("pfctl", &["-sn"], None)?;
        ensure!(
            has_pf_anchor(&nat_rules, "nat-anchor"),
            "no com.apple NAT anchor in pf.conf"
        );
        let mut rules = format!("nat on {iface} inet from {overlay} to any -> ({iface})\n");
        if let Some((tun, gateway)) = client {
            let filters = run("pfctl", &["-sr"], None)?;
            ensure!(
                has_pf_anchor(&filters, "anchor"),
                "no com.apple filter anchor in pf.conf"
            );
            // Matching wheel, root or staff would push unrelated applications out
            // the physical default. Use a service account/group when configured.
            let user = run("id", &["-un"], None)?;
            let group = run("id", &["-gn"], None)?;
            let owner = if matches!(user.trim(), "braid" | "_braid") {
                format!("user {}", user.trim())
            } else if matches!(group.trim(), "braid" | "_braid") {
                format!("group {}", group.trim())
            } else {
                anyhow::bail!(
                    "a dedicated braid user or group is required for the pf channel rule"
                );
            };
            rules.push_str(&format!("pass out quick on {tun} route-to ({iface} {gateway}) inet proto {{ tcp, udp }} from any to ! {overlay} {owner} keep state\n"));
        }

        // Acquire our own enable reference and release it after clearing the
        // anchor. pfctl -E emits its ownership token on stderr on Darwin.
        let result = run("pfctl", &["-E"], None)?;
        let token: u64 = route_field(&result, "Token")
            .context("pfctl did not return an enable token")?
            .parse()?;
        self.undo
            .push(Undo::command("pfctl", &["-X", &token.to_string()]));
        run("pfctl", &["-a", PF_ANCHOR, "-f", "-"], Some(&rules))?;
        self.undo.push(Undo::command(
            "pfctl",
            &["-a", PF_ANCHOR, "-f", "/dev/null"],
        ));
        Ok(())
    }
}

#[cfg(any(target_os = "macos", test))]
fn has_pf_anchor(rules: &str, kind: &str) -> bool {
    rules.lines().any(|line| {
        let mut fields = line.split_whitespace();
        fields.next() == Some(kind)
            && matches!(
                fields.next(),
                Some("\"com.apple/*\"" | "\"com.apple/braid.exit\"")
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unprivileged_no_tun_does_not_mutate_routes() {
        let mut manager = ExitRouteManager::new(None, None);
        let overlay = "10.173.0.0/24".parse().unwrap();
        let peers = BTreeSet::new();
        for config in [
            ExitNodeConfig {
                advertise: true,
                ..Default::default()
            },
            ExitNodeConfig {
                use_node: Some("ubuntu".into()),
                ..Default::default()
            },
        ] {
            manager.reconcile(&config, overlay, &peers);
            manager.reconcile_macos_interface(&config, overlay, &peers);
            assert!(!manager.os_route_active);
            assert!(manager.os_route_error.is_none());
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            assert!(manager.undo.is_empty());
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    #[test]
    fn tun_exit_routes_report_unsupported_platform() {
        let mut manager = ExitRouteManager::new(Some("braid0".into()), None);
        let config = ExitNodeConfig {
            use_node: Some("ubuntu".into()),
            ..Default::default()
        };
        manager.reconcile(&config, "10.173.0.0/24".parse().unwrap(), &BTreeSet::new());
        assert!(!manager.os_route_active);
        assert_eq!(
            manager.os_route_error.as_deref(),
            Some("exit routing is unsupported on this platform")
        );
    }

    #[test]
    fn bypass_destinations_exclude_mesh_and_special_addresses() {
        let overlay = "10.173.0.0/24".parse().unwrap();
        for ip in [
            "127.0.0.1",
            "0.0.0.0",
            "169.254.1.1",
            "10.173.0.10",
            "224.0.0.1",
            "255.255.255.255",
        ] {
            assert!(!usable_underlay(ip.parse().unwrap(), overlay));
        }
        assert!(usable_underlay("192.168.5.2".parse().unwrap(), overlay));
    }

    #[test]
    fn macos_physical_route_parsers_handle_utun_roaming_and_old_netstat() {
        let expected = Physical {
            iface: "en7".into(),
            gateway: "192.0.2.1".parse().unwrap(),
        };
        assert_eq!(
            parse_default_route("route to: default\n   gateway: 192.0.2.1\n interface: en7\n"),
            Some(expected)
        );
        assert!(parse_default_route("gateway: 10.1.2.3\ninterface: utun3\n").is_none());
        for rows in [
            "Destination Gateway Flags Netif Expire\ndefault link#8 UCS utun3\ndefault 192.0.2.1 UGScIg en7",
            "Destination Gateway Flags Refs Use Netif Expire\ndefault 10.1.1.1 UGSc 3 8 utun3\ndefault 192.0.2.1 UGSc 2 9 en7",
        ] {
            let physical = parse_netstat(rows).unwrap();
            assert_eq!(physical.iface, "en7");
            assert_eq!(physical.gateway, Ipv4Addr::new(192, 0, 2, 1));
        }
    }

    #[test]
    fn macos_anchor_must_be_reachable() {
        assert!(has_pf_anchor(
            "nat-anchor \"com.apple/*\" all",
            "nat-anchor"
        ));
        assert!(!has_pf_anchor(
            "rdr-anchor \"com.apple/*\" all",
            "nat-anchor"
        ));
        assert!(!has_pf_anchor(
            "anchor \"com.apple.unrelated/*\" all",
            "anchor"
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cgroup_level_is_relative_to_the_unified_hierarchy() {
        assert_eq!(
            cgroup_v2("1:name=x:/example\n0::/system.slice/braid.service\n"),
            Some((2, "system.slice/braid.service"))
        );
        assert!(braid_process_tree("40\n41\n42", 40, |p| p.checked_sub(1)));
        assert!(!braid_process_tree("17\n40\n41", 40, |p| p.checked_sub(1)));
        assert!(!braid_process_tree("41\n42", 40, |p| p.checked_sub(1)));
        assert_eq!(cgroup_v2("0::/"), None);
        assert_eq!(cgroup_v2("0::/../../docker"), None);
        assert_eq!(
            cgroup_v2("0::/user.slice/user-1000.slice/session-2182.scope"),
            None
        );
        assert_eq!(
            cgroup_v2("0::/system.slice/braid@home.service"),
            Some((2, "system.slice/braid@home.service"))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_route_install_rollback_reconfigure_and_drop() {
        use std::{env, fs, os::unix::fs::PermissionsExt, path::PathBuf};

        // Change PATH only in a fresh test process. Neither ip nor nft can
        // reach the host's routing stack, even if this test runs as root.
        let Ok(root) = env::var("BRAID_EXIT_ROUTE_TEST_DIR") else {
            let dir = tempfile::tempdir().unwrap();
            for program in ["ip", "nft", "route"] {
                let tool = dir.path().join(program);
                fs::write(&tool, r#"#!/bin/sh
printf '%s %s\n' "${0##*/}" "$*" >> "$BRAID_EXIT_ROUTE_TEST_DIR/log"
case "${0##*/} $*" in
    'ip -4 route show table 51820') if [ -f "$BRAID_EXIT_ROUTE_TEST_DIR/busy" ]; then echo 'default dev wg0'; fi ;;
    'ip -4 route add throw '*) if [ -f "$BRAID_EXIT_ROUTE_TEST_DIR/fail" ]; then echo 'simulated route failure' >&2; exit 2; fi ;;
    'nft -f -') while IFS= read -r rule; do :; done ;;
    'route '*) echo 'route: writing to routing socket: File exists' >&2 ;;
esac
exit 0
"#).unwrap();
                fs::set_permissions(tool, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let output = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "exit_node::tests::linux_route_install_rollback_reconfigure_and_drop",
                    "--nocapture",
                ])
                .env("BRAID_EXIT_ROUTE_TEST_DIR", dir.path())
                .env("PATH", dir.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        };
        let root = PathBuf::from(root);
        assert_eq!(env::var_os("PATH").as_deref(), Some(root.as_os_str()));
        let log = || fs::read_to_string(root.join("log")).unwrap();
        let clear = || fs::write(root.join("log"), "").unwrap();
        let mut manager = ExitRouteManager::new(Some("braid0".into()), None);
        let mut config = ExitNodeConfig {
            use_node: Some("ubuntu".into()),
            ..Default::default()
        };
        let overlay: Ipv4Net = "10.173.0.0/24".parse().unwrap();
        let peers = BTreeSet::from([Ipv4Addr::new(203, 0, 113, 8)]);
        fs::write(root.join("busy"), "").unwrap();
        manager.reconcile(&config, overlay, &peers);
        assert!(!manager.os_route_active);
        assert!(manager
            .os_route_error
            .as_ref()
            .unwrap()
            .contains("already in use"));
        assert_eq!(log().trim(), "ip -4 route show table 51820");
        fs::remove_file(root.join("busy")).unwrap();

        clear();
        fs::write(root.join("fail"), "").unwrap();
        manager.reconcile(&config, overlay, &peers);
        assert!(!manager.os_route_active);
        assert!(manager
            .os_route_error
            .as_ref()
            .unwrap()
            .contains("simulated route failure"));
        let calls = log();
        assert!(calls.contains("route add throw 203.0.113.8/32 table 51820"));
        assert!(calls.contains("route flush table 51820"));
        assert!(!calls.contains("pref 5200"));
        assert!(calls.ends_with("nft delete table inet braid_client\n"));
        assert!(manager.undo.is_empty());
        fs::remove_file(root.join("fail")).unwrap();

        clear();
        manager.reconcile(&config, overlay, &peers);
        assert!(manager.os_route_active);
        let calls = log();
        assert!(calls.contains("pref 5000 fwmark 0x52a1d lookup main"));
        assert_eq!(calls.matches("rule add pref 5150").count(), LAN_NETS.len());
        assert!(calls.ends_with("ip -4 rule add pref 5200 from all lookup 51820\n"));
        clear();
        manager.reconcile_macos_interface(&config, overlay, &peers);
        assert!(log().is_empty());
        config.allow_lan = false;
        manager.reconcile(&config, overlay, &peers);
        let calls = log();
        assert!(calls.starts_with("ip -4 rule del pref 5200 from all lookup 51820\n"));
        assert_eq!(calls.matches("rule del pref 5150").count(), LAN_NETS.len());
        assert!(!calls.contains("rule add pref 5150"));

        clear();
        drop(manager);
        assert_eq!(
            log(),
            concat!(
                "ip -4 rule del pref 5200 from all lookup 51820\n",
                "ip -4 route flush table 51820\n",
                "ip -4 rule del pref 5100 to 10.173.0.0/24 lookup main\n",
                "ip -4 rule del pref 5000 fwmark 0x52a1d lookup main\n",
                "nft delete table inet braid_client\n"
            )
        );
        assert!(run("route", &["-n", "add"], None)
            .unwrap_err()
            .to_string()
            .contains("File exists"));
    }
}
