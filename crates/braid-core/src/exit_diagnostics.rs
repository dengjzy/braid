//! On-demand, read-only snapshots of local OS settings. No packets are sent.
use serde_json::Value;
use std::net::SocketAddr;

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn read(program: &'static str, args: &[&'static str]) -> Option<String> {
    use std::{process::Stdio, time::Duration};
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_millis(1500), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() || !output.stderr.is_empty() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

#[cfg(target_os = "macos")]
pub(crate) async fn system_proxies(bound: SocketAddr) -> Value {
    read("/usr/sbin/scutil", &["--proxy"])
        .await
        .and_then(|text| parse_proxies(&text, bound))
        .unwrap_or(Value::Null)
}

#[cfg(not(target_os = "macos"))]
pub(crate) async fn system_proxies(_: SocketAddr) -> Value {
    Value::Null
}

#[cfg(any(target_os = "macos", test))]
fn parse_proxies(text: &str, bound: SocketAddr) -> Option<Value> {
    use std::{collections::HashMap, net::IpAddr};

    // Interface-scoped dictionaries and exception lists are not global settings.
    let body = text
        .trim()
        .strip_prefix("<dictionary> {")?
        .strip_suffix('}')?;
    let mut fields = HashMap::new();
    let mut depth = 0usize;
    for line in body.lines().map(str::trim) {
        if line == "}" {
            depth = depth.checked_sub(1)?;
        } else if line.ends_with("<dictionary> {") || line.ends_with("<array> {") {
            depth += 1;
        } else if depth == 0 {
            if let Some((key, value)) = line.split_once(':') {
                fields.insert(key.trim(), value.trim());
            }
        }
    }
    if depth != 0 {
        return None;
    }

    let field = |key: &str| fields.get(key).copied();
    let proxy = |kind: &str| {
        match field(&format!("{kind}Enable")) {
            Some("1") => {}
            None | Some("0") => return ("disabled", None),
            _ => return ("unknown", None),
        }
        let host = field(&format!("{kind}Proxy")).filter(|s| !s.is_empty());
        let port = field(&format!("{kind}Port"))
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|p| *p != 0);
        let (Some(host), Some(port)) = (host, port) else {
            return ("unknown", None);
        };
        let same_host = if host.trim_end_matches('.').eq_ignore_ascii_case("localhost") {
            // Do not resolve hostnames or treat all of 127/8 as localhost.
            bound.ip() == std::net::Ipv4Addr::LOCALHOST
                || bound.ip() == std::net::Ipv6Addr::LOCALHOST
        } else {
            let literal = host
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(host);
            let Ok(ip) = literal.parse::<IpAddr>() else {
                return ("other", None);
            };
            let ip = ip.to_canonical();
            if !ip.is_loopback() {
                return ("other", None);
            }
            ip == bound.ip().to_canonical()
        };
        let status = if same_host && bound.port() == port {
            "match"
        } else {
            "other"
        };
        (status, Some(port))
    };
    let (http, http_port) = proxy("HTTP");
    let (https, https_port) = proxy("HTTPS");
    let (socks, socks_port) = proxy("SOCKS");
    Some(serde_json::json!({
        "http": http, "https": https, "socks": socks,
        "http_port": http_port, "https_port": https_port, "socks_port": socks_port,
        "automatic": field("ProxyAutoConfigEnable") == Some("1")
            || field("ProxyAutoDiscoveryEnable") == Some("1"),
    }))
}

/// One route lookup only. On Linux, cgroup-based marking and policy routing
/// can cause actual application or sidecar traffic to use a different path.
pub(crate) async fn route_matches(tun: &str) -> Option<bool> {
    #[cfg(target_os = "linux")]
    let interface = {
        let ip = ["/usr/sbin/ip", "/sbin/ip", "/usr/bin/ip", "/bin/ip"]
            .into_iter()
            .find(|path| std::path::Path::new(path).is_file())?;
        let text = read(ip, &["-4", "route", "get", "1.1.1.1"]).await?;
        linux_interface(&text)?.to_owned()
    };
    #[cfg(target_os = "macos")]
    let interface = {
        let text = read("/sbin/route", &["-n", "get", "1.1.1.1"]).await?;
        mac_interface(&text)?.to_owned()
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        Some(interface == tun)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = tun;
        None
    }
}

#[cfg(any(target_os = "linux", test))]
fn linux_interface(text: &str) -> Option<&str> {
    let mut words = text.split_whitespace();
    words.find(|&word| word == "dev")?;
    words.next()
}

#[cfg(any(target_os = "macos", test))]
fn mac_interface(text: &str) -> Option<&str> {
    text.lines()
        .find_map(|line| line.trim().strip_prefix("interface:"))
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn proxies_only_expose_loopback_ports_and_ignore_scoped_overrides() {
        let text = r#"<dictionary> {
  HTTPEnable : 1
  HTTPProxy : 127.0.0.1
  HTTPPort : 1082
  HTTPSEnable : 1
  HTTPSProxy : corporate.example
  HTTPSPort : 8080
  SOCKSEnable : 0
  SOCKSPort : 9090
  ProxyAutoConfigEnable : 1
  ProxyAutoConfigURLString : https://user:secret@example/pac
  __SCOPED__ : <dictionary> {
    en0 : <dictionary> {
      HTTPPort : 7736
    }
  }
}"#;
        let result = parse_proxies(text, "127.0.0.1:7736".parse().unwrap()).unwrap();
        assert_eq!(
            result,
            json!({
                "http": "other", "https": "other", "socks": "disabled",
                "http_port": 1082, "https_port": null, "socks_port": null, "automatic": true
            })
        );
    }

    #[test]
    fn loopback_addresses_and_ports_must_match() {
        let text = "<dictionary> {\nHTTPEnable : 1\nHTTPProxy : localhost\nHTTPPort : 7736\nHTTPSEnable : 1\nHTTPSProxy : [::1]\nHTTPSPort : 7736\nSOCKSEnable : 1\nSOCKSProxy : 127.0.0.1\nSOCKSPort : 7736\n}";
        let v4 = parse_proxies(text, "127.0.0.1:7736".parse().unwrap()).unwrap();
        assert_eq!(v4["http"], "match");
        assert_eq!(v4["https"], "other");
        assert_eq!(v4["socks"], "match");
        assert_eq!(v4["automatic"], false);
        let v6 = parse_proxies(text, "[::1]:7736".parse().unwrap()).unwrap();
        assert_eq!(v6["https"], "match");
        assert_eq!(v6["socks"], "other");
    }

    #[test]
    fn incomplete_and_unavailable_proxy_settings() {
        let bound = "127.0.0.1:7736".parse().unwrap();
        assert!(parse_proxies("not available", bound).is_none());
        let result = parse_proxies(
            "<dictionary> {\nHTTPEnable : 1\nProxyAutoDiscoveryEnable : 1\n}",
            bound,
        )
        .unwrap();
        assert_eq!(result["http"], "unknown");
        assert_eq!(result["https"], "disabled");
        assert_eq!(result["automatic"], true);
    }

    #[test]
    fn route_lookups_extract_only_the_selected_interface() {
        assert_eq!(
            linux_interface("1.1.1.1 via 10.0.0.1 dev eth0 src 10.0.0.2 uid 0\n    cache"),
            Some("eth0")
        );
        assert_eq!(
            linux_interface("1.1.1.1 dev braid0 table 51820"),
            Some("braid0")
        );
        assert_eq!(linux_interface("unreachable"), None);
        assert_eq!(
            mac_interface("route to: 1.1.1.1\n  interface: utun6\n  flags: <UP>"),
            Some("utun6")
        );
        assert_eq!(mac_interface("interface:   "), None);
    }
}
