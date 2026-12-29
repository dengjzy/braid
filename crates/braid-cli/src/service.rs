//! Installing the node as a supervised service so it survives a reboot.

use anyhow::{bail, ensure, Context, Result};
use braid_core::update::install_recovery_launcher;
mod launcher;
pub(crate) use launcher::{reap_watchdog, watch, Launch};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const LABEL: &str = "com.braid.node";
const UNIT_NAME: &str = "braid.service";

pub struct Report {
    pub manager: &'static str,
    pub unit: PathBuf,
}

/// Install and start the service, replacing an existing install.
pub fn install(config: &Path, ui: bool, open: bool) -> Result<Report> {
    require_root()?;
    let exe = std::env::current_exe().context("locate the braid binary")?;
    let config = config
        .canonicalize()
        .with_context(|| format!("locate {}", config.display()))?;
    ensure!(cfg!(target_os = "macos") || cfg!(target_os = "linux"), "unsupported service platform");
    let launcher = install_recovery_launcher(&exe)?;
    let mut args = vec![
        launcher.display().to_string(),
        "service-run".to_string(),
        "--config".to_string(),
        config.display().to_string(),
        "--admin-sock".to_string(),
        braid_core::admin::SERVICE_SOCKET.to_string(),
    ];
    if !ui {
        args.push("--no-ui".to_string());
    } else if !open {
        // Headless hosts still want the panel, they just cannot open a browser.
        args.push("--no-open".to_string());
    }
    if cfg!(target_os = "macos") {
        install_launchd(&args)
    } else if cfg!(target_os = "linux") {
        install_systemd(&args, &config)
    } else {
        bail!("braid install supports macOS and Linux; run `braid up` directly elsewhere")
    }
}

pub fn uninstall() -> Result<()> {
    require_root()?;
    if cfg!(target_os = "macos") {
        let plist = launchd_path();
        run(
            "launchctl",
            &["bootout", "system", &plist.display().to_string()],
        )
        .ok();
        run("launchctl", &["unload", "-w", &plist.display().to_string()]).ok();
        remove(&plist)?;
        Ok(())
    } else {
        run("systemctl", &["disable", "--now", UNIT_NAME]).ok();
        remove(&systemd_path())?;
        run("systemctl", &["daemon-reload"]).ok();
        Ok(())
    }
}

fn escape_systemd(value: &str) -> Result<String> {
    if value.contains('\n') || value.contains('\r') {
        bail!("service path contains a newline");
    }
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '%' => escaped.push_str("%%"),
            other => escaped.push(other),
        }
    }
    Ok(escaped)
}

fn systemd_unit(args: &[String], config: &Path) -> Result<String> {
    let exec = args
        .iter()
        .map(|arg| Ok(format!("\"{}\"", escape_systemd(arg)?)))
        .collect::<Result<Vec<_>>>()?
        .join(" ");
    let operator = operator_uid();
    let dir = config
        .parent()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let dir = escape_systemd(&dir)?;
    Ok(format!(
        "[Unit]\n\
         Description=Braid overlay node\n\
         Documentation=https://github.com/\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={exec}\n\
         WorkingDirectory={dir}\n\
         Restart=always\n\
         RestartSec=5\n\
         KillSignal=SIGTERM\n\
         LimitNOFILE=65536\n\
         Environment=BRAID_OPERATOR_UID={operator}\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    ))
}

fn install_systemd(args: &[String], config: &Path) -> Result<Report> {
    let unit = systemd_path();
    let body = systemd_unit(args, config)?;
    write_atomic(&unit, &body)?;
    run("systemctl", &["daemon-reload"])?;
    // `enable --now` leaves an already-running unit on its old command line.
    run("systemctl", &["enable", UNIT_NAME])?;
    run("systemctl", &["restart", UNIT_NAME])?;
    Ok(Report {
        manager: "systemd",
        unit,
    })
}

fn launchd_plist(args: &[String]) -> String {
    let arguments = args
        .iter()
        .map(|arg| format!("        <string>{}</string>\n", xml_escape(arg)))
        .collect::<String>();
    let operator = operator_uid();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \x20\x20<key>Label</key><string>{LABEL}</string>\n\
         \x20\x20<key>ProgramArguments</key>\n\
         \x20\x20<array>\n{arguments}  </array>\n\
         \x20\x20<key>EnvironmentVariables</key>\n\
         \x20\x20<dict>\n\
         \x20\x20\x20\x20<key>BRAID_OPERATOR_UID</key>\n\
         \x20\x20\x20\x20<string>{operator}</string>\n\
         \x20\x20</dict>\n\
         \x20\x20<key>RunAtLoad</key><true/>\n\
         \x20\x20<key>KeepAlive</key><true/>\n\
         \x20\x20<key>ProcessType</key><string>Interactive</string>\n\
         \x20\x20<key>StandardOutPath</key><string>/var/log/braid.log</string>\n\
         \x20\x20<key>StandardErrorPath</key><string>/var/log/braid.log</string>\n\
         </dict>\n\
         </plist>\n",
        arguments = arguments,
    )
}

fn install_launchd(args: &[String]) -> Result<Report> {
    let plist = launchd_path();
    let body = launchd_plist(args);
    write_atomic(&plist, &body)?;
    run(
        "launchctl",
        &["bootout", "system", &plist.display().to_string()],
    )
    .ok();
    run(
        "launchctl",
        &["bootstrap", "system", &plist.display().to_string()],
    )?;
    Ok(Report {
        manager: "launchd",
        unit: plist,
    })
}

/// Install a service definition by writing a same-directory temp file and renaming it.
fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .context("service file has no parent directory")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("create directory {}", parent.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("service file name is not valid UTF-8")?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o644);
    }
    let pid = std::process::id();
    let mut created = None;
    for attempt in 0..128u32 {
        let candidate = parent.join(format!(".{file_name}.tmp-{pid}-{attempt}"));
        match options.open(&candidate) {
            Ok(file) => {
                created = Some((candidate, file));
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("create temporary file in {}", parent.display()));
            }
        }
    }
    let (temp_path, mut file) =
        created.context("could not allocate a temporary service file")?;
    let written = (|| -> std::io::Result<()> {
        file.write_all(contents.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o644))?;
        }
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(error) = written {
        let _ = fs::remove_file(&temp_path);
        return Err(error).with_context(|| format!("write {}", path.display()));
    }
    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(error).with_context(|| format!("replace {}", path.display()));
    }
    Ok(())
}

/// The user who ran `braid install`, so the CLI keeps working under the service.
fn operator_uid() -> u32 {
    std::env::var("SUDO_UID")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        // SAFETY: getuid has no preconditions.
        .unwrap_or_else(|| unsafe { libc::getuid() })
}

fn systemd_path() -> PathBuf {
    PathBuf::from("/etc/systemd/system").join(UNIT_NAME)
}

fn launchd_path() -> PathBuf {
    PathBuf::from("/Library/LaunchDaemons").join(format!("{LABEL}.plist"))
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
    }
}

fn require_root() -> Result<()> {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        bail!("braid install needs root: run it with sudo");
    }
    Ok(())
}

fn run(program: &str, args: &[&str]) -> Result<()> {
    let status = std::process::Command::new(program)
        .args(args)
        .status()
        .with_context(|| format!("run {program}"))?;
    if !status.success() {
        bail!("{program} {args:?} exited with {status}");
    }
    Ok(())
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_paths_for_the_launchd_plist() {
        assert_eq!(xml_escape("/a&b<c>/d"), "/a&amp;b&lt;c&gt;/d");
    }

    #[test]
    fn launchd_plist_includes_operator_uid() {
        let plist = launchd_plist(&[
            "/opt/braid".into(),
            "up".into(),
            "--config".into(),
            "/etc/braid/braid.yaml".into(),
        ]);
        assert!(plist.contains("<key>EnvironmentVariables</key>"));
        assert!(plist.contains("<key>BRAID_OPERATOR_UID</key>"));
        assert!(plist.contains(&format!("<string>{}</string>", operator_uid())));
        assert!(plist.contains("<string>/opt/braid</string>"));
    }

    #[test]
    fn systemd_unit_escapes_arguments_and_working_directory() -> Result<()> {
        let unit = systemd_unit(
            &[
                "/opt/a\"b\\c%d".into(),
                "up".into(),
                "--config".into(),
                "/tmp/braid dir/braid.yaml".into(),
            ],
            Path::new("/tmp/a\"b\\c%d/braid.yaml"),
        )?;
        assert!(unit.contains("ExecStart=\"/opt/a\\\"b\\\\c%%d\" \"up\" \"--config\" \"/tmp/braid dir/braid.yaml\""));
        assert!(unit.contains("WorkingDirectory=/tmp/a\\\"b\\\\c%%d"));
        assert!(unit.contains("LimitNOFILE=65536"));
        assert!(systemd_unit(&["/tmp/a\nb".into()], Path::new("/tmp/braid.yaml")).is_err());
        assert!(systemd_unit(&["/tmp/a\rb".into()], Path::new("/tmp/braid.yaml")).is_err());
        assert!(systemd_unit(&["/tmp/braid".into()], Path::new("/tmp/a\nb/braid.yaml")).is_err());
        assert!(systemd_unit(&["/tmp/braid".into()], Path::new("/tmp/a\rb/braid.yaml")).is_err());
        Ok(())
    }

    #[test]
    fn write_atomic_replaces_service_files_with_expected_mode() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("braid.service");
        fs::write(&path, b"old")?;
        write_atomic(&path, "new contents")?;
        assert_eq!(fs::read_to_string(&path)?, "new contents");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path)?.permissions().mode() & 0o777,
                0o644
            );
        }
        let leftovers = fs::read_dir(dir.path())?
            .filter(|entry| {
                entry
                    .as_ref()
                    .is_ok_and(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            })
            .count();
        assert_eq!(leftovers, 0);
        Ok(())
    }
}
