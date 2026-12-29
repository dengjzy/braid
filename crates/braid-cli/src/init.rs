//! Create a new node configuration and identity without overwriting anything.

use anyhow::{bail, ensure, Context, Result};
use braid_core::config::BraidConfig;
use braid_core::identity::Identity;
use ipnet::Ipv4Net;
use rand::Rng;
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

pub const DEFAULT_CIDR: &str = "10.173.0.0/16";
const IDENTITY_FILE: &str = "identity.key";

pub struct Summary {
    pub node: String,
    pub ip: Ipv4Addr,
    pub config_path: PathBuf,
    pub identity_path: PathBuf,
    pub public_key: String,
}

pub fn run(config_path: &Path, name: Option<&str>, ip: Option<Ipv4Addr>) -> Result<Summary> {
    run_with_cidr(config_path, name, ip, DEFAULT_CIDR.parse()?)
}

pub fn run_with_cidr(
    config_path: &Path,
    name: Option<&str>,
    ip: Option<Ipv4Addr>,
    cidr: Ipv4Net,
) -> Result<Summary> {
    let ip = overlay_host(cidr, ip)?;
    let identity = Identity::generate();
    let bytes = identity.public_key().to_bytes();
    let node = match name {
        Some(n) => n.to_owned(),
        None => {
            let host = crate::local_hostname().unwrap_or_default();
            let clean = hostname_node_name(&host).unwrap_or_else(|_| "braid".to_owned());
            let prefix = clean[..clean.len().min(58)].trim_end_matches('-');
            format!("{prefix}-{:02x}{:02x}", bytes[2], bytes[3])
        }
    };
    let rendered = render_config(&node, ip, cidr)?;

    ensure!(
        config_path.file_name() != Some(OsStr::new(IDENTITY_FILE)),
        "configuration path {} collides with the identity file name",
        config_path.display()
    );
    let base = config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let identity_path = base.join(IDENTITY_FILE);

    ensure_new_destination(config_path, "configuration")?;
    ensure_new_destination(&identity_path, "identity file")?;

    if base != Path::new(".") {
        fs::create_dir_all(base).with_context(|| format!("create directory {}", base.display()))?;
    }

    let public_key = identity.public_key_string();
    create_new_file(base, config_path, &rendered)
        .with_context(|| format!("create {}", config_path.display()))?;
    if let Err(error) = identity.write(&identity_path) {
        let _ = fs::remove_file(config_path);
        return Err(error)
            .with_context(|| format!("write identity to {}", identity_path.display()));
    }

    Ok(Summary {
        node,
        ip,
        config_path: config_path.to_path_buf(),
        identity_path,
        public_key,
    })
}

fn render_config(node: &str, ip: Ipv4Addr, cidr: Ipv4Net) -> Result<String> {
    validate_node_name(node)?;
    let rendered = format!(
        "node: \"{node}\"\n\
         overlay:\n\
         \x20 cidr: {cidr}\n\
         \x20 ip: {ip}\n\
         \x20 mtu: 1200\n"
    );
    BraidConfig::from_yaml(&rendered).context("generated configuration is invalid")?;
    Ok(rendered)
}

fn hostname_node_name(hostname: &str) -> Result<String> {
    let node = sanitize_hostname(hostname);
    ensure!(
        !node.is_empty(),
        "local hostname {hostname:?} cannot form a valid node name; pass --name"
    );
    Ok(node)
}

fn sanitize_hostname(hostname: &str) -> String {
    let mut node = String::new();
    let mut separator = false;
    for character in hostname.chars() {
        if character.is_ascii_alphanumeric() {
            let needs_separator = separator && !node.is_empty();
            if node.len() + usize::from(needs_separator) + 1 > 63 {
                break;
            }
            if needs_separator {
                node.push('-');
            }
            node.push(character.to_ascii_lowercase());
            separator = false;
        } else if !node.is_empty() {
            separator = true;
        }
    }
    node
}

fn validate_node_name(name: &str) -> Result<()> {
    ensure!(
        valid_node_name(name),
        "invalid node name {name:?}: use 1-63 ASCII letters, digits, or hyphens, starting and ending with a letter or digit"
    );
    Ok(())
}

fn valid_node_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=63).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
}

fn overlay_host(cidr: Ipv4Net, requested: Option<Ipv4Addr>) -> Result<Ipv4Addr> {
    let start = cidr.network();
    let end = cidr.broadcast();
    ensure!(
        start == cidr.addr(),
        "expected a network address for --cidr, try {}/{}",
        start,
        cidr.prefix_len()
    );
    ensure!(
        (1..=30).contains(&cidr.prefix_len()),
        "choose a dedicated subnet with at least two usable hosts"
    );
    ensure!(
        start.octets()[0] != 0
            && end.octets()[0] < 224
            && !cidr.contains(&Ipv4Addr::LOCALHOST)
            && !start.is_loopback()
            && !start.is_link_local()
            && !cidr.contains(&Ipv4Addr::new(169, 254, 0, 0)),
        "choose a unicast network outside reserved or local-only ranges"
    );
    let ip = requested.unwrap_or_else(|| {
        let address = rand::thread_rng().gen_range((u32::from(start) + 1)..u32::from(end));
        Ipv4Addr::from(address)
    });
    ensure!(
        cidr.contains(&ip),
        "overlay IP {ip} is outside {cidr}, set --cidr to the shared network"
    );
    ensure!(
        ip != start && ip != end,
        "overlay IP {ip} is not a usable host address in {cidr}"
    );
    Ok(ip)
}

fn ensure_new_destination(path: &Path, label: &str) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!(
                "refusing to write {label} through existing or dangling symlink {}",
                path.display()
            )
        }
        Ok(_) => bail!("{label} already exists: {}", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn create_new_file(directory: &Path, path: &Path, contents: &str) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(contents.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example_ip() -> Ipv4Addr {
        "10.173.42.7".parse().unwrap()
    }

    #[test]
    fn init_writes_a_valid_configuration_and_identity() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("braid.yaml");
        let summary = run(&config_path, Some("laptop"), Some(example_ip())).unwrap();
        assert_eq!(summary.node, "laptop");
        assert_eq!(summary.ip, example_ip());
        assert_eq!(summary.config_path, config_path);
        assert_eq!(summary.identity_path, dir.path().join("identity.key"));

        let config = BraidConfig::load(&config_path).unwrap();
        assert_eq!(config.node, "laptop");
        assert_eq!(config.overlay.ip, example_ip());
        assert_eq!(config.overlay.cidr.to_string(), "10.173.0.0/16");
        let identity = Identity::load(config.private_key_path(dir.path())).unwrap();
        assert_eq!(identity.public_key_string(), summary.public_key);
        #[cfg(unix)]
        for file in [&config_path, &summary.identity_path] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn init_creates_missing_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("nested/node/braid.yaml");
        let summary = run(&config_path, Some("laptop"), Some(example_ip())).unwrap();
        assert_eq!(
            summary.identity_path,
            dir.path().join("nested/node/identity.key")
        );
        assert!(BraidConfig::load(&config_path).is_ok());
        assert!(Identity::load(&summary.identity_path).is_ok());
    }

    #[test]
    fn custom_subnet_is_saved_and_random_addresses_use_the_host_range() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("braid.yaml");
        let cidr = "172.29.73.0/24".parse().unwrap();
        let ip = "172.29.73.10".parse().unwrap();
        run_with_cidr(&config_path, Some("nas"), Some(ip), cidr).unwrap();
        let cfg = BraidConfig::load(&config_path).unwrap();
        assert_eq!((cfg.overlay.cidr, cfg.overlay.ip), (cidr, ip));
        for _ in 0..64 {
            let selected = overlay_host("192.168.81.4/30".parse().unwrap(), None).unwrap();
            assert!(matches!(selected.octets(), [192, 168, 81, 5 | 6]));
        }
        // The network and broadcast limits depend on the mask, not the last octet.
        let wide = "10.70.0.0/16".parse().unwrap();
        for ip in ["10.70.2.0", "10.70.2.255"] {
            assert!(overlay_host(wide, Some(ip.parse().unwrap())).is_ok());
        }
    }

    #[test]
    fn invalid_subnet_or_host_leaves_no_config_or_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/braid.yaml");
        for range in [
            "0.0.0.0/0",
            "127.4.0.0/16",
            "169.254.1.0/24",
            "224.1.2.0/24",
            "10.70.1.8/24",
            "10.70.1.0/31",
            "10.70.1.8/32",
        ] {
            assert!(run_with_cidr(&path, Some("test"), None, range.parse().unwrap()).is_err());
        }
        for host in ["172.29.73.0", "172.29.73.255", "172.29.74.10"] {
            let subnet = "172.29.73.0/24".parse().unwrap();
            assert!(
                run_with_cidr(&path, Some("test"), Some(host.parse().unwrap()), subnet).is_err()
            );
        }
        assert!(!path.parent().unwrap().exists());
    }

    #[test]
    fn omitted_ip_is_a_random_usable_overlay_host() {
        let dir = tempfile::tempdir().unwrap();
        let summary = run(&dir.path().join("braid.yaml"), Some("laptop"), None).unwrap();
        let octets = summary.ip.octets();
        assert_eq!((octets[0], octets[1]), (10, 173));
        assert_ne!(summary.ip, Ipv4Addr::new(10, 173, 0, 0));
        assert_ne!(summary.ip, Ipv4Addr::new(10, 173, 255, 255));

        for _ in 0..64 {
            let temp = tempfile::tempdir().unwrap();
            let ip = run(&temp.path().join("braid.yaml"), Some("laptop"), None)
                .unwrap()
                .ip;
            let octets = ip.octets();
            assert_eq!((octets[0], octets[1]), (10, 173));
            assert_ne!(ip, Ipv4Addr::new(10, 173, 0, 0));
            assert_ne!(ip, Ipv4Addr::new(10, 173, 255, 255));
        }
    }

    #[test]
    fn existing_config_is_preserved_and_no_key_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("braid.yaml");
        let original = "node: keep\noverlay:\n  cidr: 10.173.0.0/16\n  ip: 10.173.0.2\n";
        fs::write(&config_path, original).unwrap();
        assert!(run(&config_path, Some("laptop"), Some(example_ip())).is_err());
        assert_eq!(fs::read_to_string(&config_path).unwrap(), original);
        assert!(fs::symlink_metadata(dir.path().join("identity.key")).is_err());
    }

    #[test]
    fn existing_key_is_preserved_and_no_config_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("braid.yaml");
        let key_path = dir.path().join("identity.key");
        fs::write(&key_path, "keep me").unwrap();
        assert!(run(&config_path, Some("laptop"), Some(example_ip())).is_err());
        assert_eq!(fs::read_to_string(&key_path).unwrap(), "keep me");
        assert!(fs::symlink_metadata(&config_path).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn dangling_symlinks_at_config_and_key_are_rejected() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("braid.yaml");
        let missing_config = dir.path().join("missing.yaml");
        symlink(&missing_config, &config_path).unwrap();
        assert!(run(&config_path, Some("laptop"), Some(example_ip())).is_err());
        assert!(fs::symlink_metadata(&missing_config).is_err());
        assert!(fs::symlink_metadata(&config_path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(fs::symlink_metadata(dir.path().join("identity.key")).is_err());

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("braid.yaml");
        let key_path = dir.path().join("identity.key");
        let missing_key = dir.path().join("missing.key");
        symlink(&missing_key, &key_path).unwrap();
        assert!(run(&config_path, Some("laptop"), Some(example_ip())).is_err());
        assert!(fs::symlink_metadata(&missing_key).is_err());
        assert!(fs::symlink_metadata(&config_path).is_err());
        assert!(fs::symlink_metadata(&key_path)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn yaml_injection_and_invalid_names_are_rejected_without_files() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("braid.yaml");
        for bad in [
            "laptop\noverlay:\n  ip: 10.173.0.1",
            "laptop: evil",
            "laptop # comment",
            "bad name",
            "-leading",
            "trailing-",
            "",
        ] {
            assert!(run(&config_path, Some(bad), Some(example_ip())).is_err());
            assert!(fs::symlink_metadata(&config_path).is_err());
            assert!(fs::symlink_metadata(dir.path().join("identity.key")).is_err());
        }

        for bad_ip in ["10.174.0.5", "10.173.0.0", "10.173.255.255", "192.168.1.2"] {
            assert!(run(&config_path, Some("laptop"), Some(bad_ip.parse().unwrap())).is_err());
            assert!(fs::symlink_metadata(&config_path).is_err());
            assert!(fs::symlink_metadata(dir.path().join("identity.key")).is_err());
        }
    }

    #[test]
    fn quoted_yaml_scalars_keep_name_like_values_as_strings() {
        let yaml = render_config("true", example_ip(), DEFAULT_CIDR.parse().unwrap()).unwrap();
        let config = BraidConfig::from_yaml(&yaml).unwrap();
        assert_eq!(config.node, "true");
    }

    #[test]
    fn hostnames_are_sanitized_into_valid_node_names() {
        assert_eq!(
            sanitize_hostname("My Laptop!\noverlay: evil"),
            "my-laptop-overlay-evil"
        );
        assert_eq!(sanitize_hostname("UPPER_case-01"), "upper-case-01");
        assert_eq!(sanitize_hostname("---"), "");
        assert_eq!(sanitize_hostname(&"a".repeat(100)), "a".repeat(63));
        assert_eq!(hostname_node_name("bad\nhost").unwrap(), "bad-host");
        assert!(hostname_node_name("!!!").is_err());
    }

    #[test]
    fn omitted_name_uses_a_valid_sanitized_hostname() {
        let dir = tempfile::tempdir().unwrap();
        let summary = run(&dir.path().join("braid.yaml"), None, Some(example_ip())).unwrap();
        assert!(valid_node_name(&summary.node));
        assert!(summary
            .node
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'));
    }

    #[test]
    fn config_path_named_identity_key_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("identity.key");
        assert!(run(&config_path, Some("laptop"), Some(example_ip())).is_err());
        assert!(fs::symlink_metadata(&config_path).is_err());
    }
}
