//! Interactive desktop entry point. Never elevates or replaces an existing profile.
use anyhow::{bail, ensure, Context, Result};
use std::{
    env,
    io::{self, Write},
    path::PathBuf,
};

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Mode {
    Network,
    Panel,
    Check,
}

fn default_profile() -> Result<PathBuf> {
    let var = |key| {
        env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    #[cfg(windows)]
    let dir = var("LOCALAPPDATA")
        .context("无法定位本机应用目录")?
        .join("BraidDesktop");
    #[cfg(unix)]
    let dir = var("XDG_CONFIG_HOME")
        .or_else(|| var("HOME").map(|h| h.join(".config")))
        .context("无法定位用户配置目录")?
        .join("braid-desktop");
    Ok(dir)
}

fn network_requirement() -> Option<&'static str> {
    #[cfg(windows)]
    if !env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("wintun.dll")))
        .is_some_and(|p| p.is_file())
    {
        return Some("程序目录缺少 x64 wintun.dll。请从 Wintun 官网获取并放在 braid.exe 旁。");
    }
    #[cfg(target_os = "linux")]
    if !std::path::Path::new("/dev/net/tun").exists() {
        return Some("本机缺少 /dev/net/tun，请先启用系统 TUN。");
    }
    None
}

fn choose(
    mut input: impl io::BufRead,
    mut output: impl Write,
    missing: Option<&str>,
) -> Result<Option<Mode>> {
    writeln!(output,"\n1  启动虚拟网络与管理页（需要系统网络权限）\n2  仅打开管理页（引擎仍会联网，不创建虚拟网卡）\n3  退出")?;
    if let Some(reason) = missing {
        writeln!(output, "{reason} 可先选 2 配对设备。")?;
    }
    loop {
        write!(output, "选择 1 / 2 / 3，按回车确认  ")?;
        output.flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        match line.trim() {
            "1" => {
                if let Some(reason) = missing {
                    writeln!(output, "{reason} 可选 2 继续。")?
                } else {
                    return Ok(Some(Mode::Network));
                }
            }
            "2" => return Ok(Some(Mode::Panel)),
            "3" => return Ok(None),
            _ => writeln!(output, "请输入 1、2 或 3。")?,
        }
    }
}

pub async fn run(profile: Option<PathBuf>, mode: Option<Mode>, no_open: bool) -> Result<()> {
    let dir = match profile {
        Some(path) => path,
        None => default_profile()?,
    };
    ensure!(!dir.as_os_str().is_empty(), "配置目录不能为空");
    let config = dir.join("braid.yaml");
    println!("\nBraid   /   设备连接\n本机配置  {}", dir.display());
    if !config.try_exists()? {
        super::init::run(&config, None, None)?;
    }
    let parsed = braid_core::config::BraidConfig::load(&config)?;
    let key = parsed.private_key_path(&dir);
    braid_core::identity::Identity::load(&key)
        .with_context(|| format!("无法读取原有密钥 {}，请恢复备份", key.display()))?;
    println!("{}  ·  {}", parsed.node, parsed.overlay.ip);
    let missing = network_requirement();
    let selected = match mode {
        Some(m) => m,
        None => match choose(io::stdin().lock(), io::stdout().lock(), missing)? {
            Some(m) => m,
            None => return Ok(()),
        },
    };
    if matches!(selected, Mode::Check) {
        ensure!(super::doctor::run(&config, false), "本机检查未通过");
        return Ok(());
    }
    if matches!(selected, Mode::Network) {
        if let Some(reason) = missing {
            bail!("{reason}");
        }
    }
    #[cfg(unix)]
    let socket = dir.join("admin.sock");
    #[cfg(windows)]
    let socket = braid_core::admin::default_socket_path();
    println!("在「添加节点」中互换邀请码。请保留本窗口，按 Ctrl+C 停止。");
    super::run_node(
        &config,
        matches!(selected, Mode::Panel),
        socket,
        Some(("127.0.0.1:7735".parse()?, !no_open)),
        None,
        true,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_driver_does_not_start_network_or_force_restart() {
        let mut out = Vec::new();
        assert!(matches!(
            choose(&b"1\n2\n"[..], &mut out, Some("missing")).unwrap(),
            Some(Mode::Panel)
        ));
        assert!(String::from_utf8(out).unwrap().contains("missing"));
    }
    #[test]
    fn never_start_network_on_empty_input() {
        for input in ["", "\n", "invalid\n3\n"] {
            assert!(choose(input.as_bytes(), io::sink(), None)
                .unwrap()
                .is_none());
        }
        assert!(matches!(
            choose(&b"1\n"[..], io::sink(), None).unwrap(),
            Some(Mode::Network)
        ));
    }
}
