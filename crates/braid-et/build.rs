use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Packet.def");

    if env::var_os("CARGO_FEATURE_EMBED").is_none()
        || env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("gnu")
        || env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("x86_64")
    {
        return;
    }

    // EasyTier normally enumerates Windows adapters via network-interface.
    // Delay-load Packet.dll for its pnet fallback so standard transports can
    // run without a packet-capture driver even though pnet links to Packet.
    let (dlltool, assembler) = if cfg!(windows) {
        ("dlltool", "as")
    } else {
        ("x86_64-w64-mingw32-dlltool", "x86_64-w64-mingw32-as")
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo supplies OUT_DIR"));
    let exports = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Packet.def");
    let status = Command::new(dlltool)
        .current_dir(&out)
        .args(["--as", assembler, "--input-def"])
        .arg(exports)
        .args([
            "--deterministic-libraries",
            "--output-delaylib",
            "libPacket.a",
        ])
        .status()
        .unwrap_or_else(|err| panic!("start MinGW-w64 {dlltool}: {err}"));
    assert!(status.success(), "{dlltool} failed ({status})");

    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-arg=-ldelayimp");
}
