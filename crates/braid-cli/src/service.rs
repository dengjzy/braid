//! Installing the node as a supervised service so it survives a reboot.

use anyhow::{bail, Context, Result};
use std::fs;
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
    let mut args = vec![
        exe.display().to_string(),
        "up".to_string(),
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

fn install_systemd(args: &[String], config: &Path) -> Result<Report> {
    let unit = systemd_path();
    let exec = args
        .iter()
        .map(|arg| format!("\"{arg}\""))
        .collect::<Vec<_>>()
        .join(" ");
    let operator = operator_uid();
    let body = format!(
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
         Environment=BRAID_OPERATOR_UID={operator}\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        dir = config
            .parent()
            .map(|path| path.display().to_string())
            .unwrap_or_default(),
    );
    fs::write(&unit, body).with_context(|| format!("write {}", unit.display()))?;
    run("systemctl", &["daemon-reload"])?;
    // `enable --now` leaves an already-running unit on its old command line.
    run("systemctl", &["enable", UNIT_NAME])?;
    run("systemctl", &["restart", UNIT_NAME])?;
    Ok(Report {
        manager: "systemd",
        unit,
    })
}

fn install_launchd(args: &[String]) -> Result<Report> {
    let plist = launchd_path();
    let arguments = args
        .iter()
        .map(|arg| format!("        <string>{}</string>\n", xml_escape(arg)))
        .collect::<String>();
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \x20\x20<key>Label</key><string>{LABEL}</string>\n\
         \x20\x20<key>ProgramArguments</key>\n\
         \x20\x20<array>\n{arguments}  </array>\n\
         \x20\x20<key>RunAtLoad</key><true/>\n\
         \x20\x20<key>KeepAlive</key><true/>\n\
         \x20\x20<key>ProcessType</key><string>Interactive</string>\n\
         \x20\x20<key>StandardOutPath</key><string>/var/log/braid.log</string>\n\
         \x20\x20<key>StandardErrorPath</key><string>/var/log/braid.log</string>\n\
         </dict>\n\
         </plist>\n",
        arguments = arguments,
    );
    fs::write(&plist, body).with_context(|| format!("write {}", plist.display()))?;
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
    use super::xml_escape;

    #[test]
    fn escapes_paths_for_the_launchd_plist() {
        assert_eq!(xml_escape("/a&b<c>/d"), "/a&amp;b&lt;c&gt;/d");
    }
}
