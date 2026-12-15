//! Build both SDKs together so the final program links exactly one Go runtime.
use std::{
    env, fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn run(cmd: &mut Command) {
    let status = cmd.status().unwrap_or_else(|err| panic!("{cmd:?}: {err}"));
    assert!(status.success(), "{cmd:?} failed ({status})");
}

fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for item in fs::read_dir(src).unwrap() {
        let item = item.unwrap();
        let target = dst.join(item.file_name());
        if item.file_type().unwrap().is_dir() {
            copy_tree(&item.path(), &target);
        } else {
            fs::copy(item.path(), target).unwrap();
        }
    }
}

fn go(dir: &Path) -> Command {
    let mut cmd = Command::new("go");
    cmd.current_dir(dir).env("GOWORK", "off");
    cmd
}

// Go disallows -overlay on the module cache. Patch only private copies of the
// pinned modules in OUT_DIR, never a downloaded module or a checkout.
fn prepare_sdk(dir: &Path, module: &str, name: &str) {
    run(go(dir).args(["mod", "download", module]));
    let info = go(dir)
        .args(["list", "-mod=readonly", "-m", "-f", "{{.Dir}}", module])
        .output()
        .expect("look up Go module");
    assert!(info.status.success(), "cannot locate {module}");
    let path = std::str::from_utf8(&info.stdout).unwrap().trim();
    assert!(!path.is_empty(), "missing Go module {module}");
    let sdk = dir.join(name);
    copy_tree(Path::new(path), &sdk);
    let patch = fs::File::open(format!("patches/{name}.patch")).unwrap();
    run(Command::new("patch")
        .current_dir(&sdk)
        .args(["--batch", "--forward", "--fuzz=0", "-p1"])
        .stdin(Stdio::from(patch)));
    let mut manifest = fs::OpenOptions::new()
        .append(true)
        .open(dir.join("go.mod"))
        .unwrap();
    writeln!(manifest, "\nreplace {module} => ./{name}").unwrap();
}

fn main() {
    let target = env::var("TARGET").unwrap();
    let os = match target.as_str() {
        "x86_64-unknown-linux-gnu" => "linux",
        "x86_64-pc-windows-gnu" => "windows",
        _ => panic!("braid-go requires x86_64 Linux GNU or Windows GNU, got {target}"),
    };
    let cc_var = format!("CC_{}", target.replace('-', "_"));
    println!("cargo:rerun-if-changed=go");
    println!("cargo:rerun-if-changed=patches");
    for var in [
        "CC",
        &cc_var,
        "GOFLAGS",
        "GOROOT",
        "GOTOOLCHAIN",
        "CGO_CFLAGS",
        "CGO_LDFLAGS",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    let out = std::path::PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let dir = out.join("go");
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    copy_tree(Path::new("go"), &dir);
    prepare_sdk(&dir, "github.com/netbirdio/netbird", "netbird");
    prepare_sdk(&dir, "tailscale.com", "tailscale");

    // Disable upstream daemons' optional host integration, log upload and
    // updaters. Neither the UDP netstack nor overlay discovery is optional.
    let mut build = go(&dir);
    build
        .env("CGO_ENABLED", "1")
        .env("GOOS", os)
        .env("GOARCH", "amd64");
    if let Some(cc) = env::var_os(cc_var) {
        build.env("CC", cc);
    } else if os == "windows" && env::var("HOST").unwrap() != target {
        build.env("CC", "x86_64-w64-mingw32-gcc-posix");
    }
    run(build.args([
        "build", "-buildmode=c-archive", "-mod=readonly", "-buildvcs=false", "-trimpath",
        "-tags=ts_omit_debug,ts_omit_logtail,ts_omit_osrouter,ts_omit_clientupdate,ts_omit_ssh,ts_omit_webclient,ts_omit_desktop_sessions,ts_omit_portlist",
        "-p", &env::var("NUM_JOBS").unwrap(), "-o",
    ]).arg(out.join("libbraid_go.a")).arg("."));
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=braid_go");
    if os == "windows" {
        for lib in ["ws2_32", "winmm", "bcrypt", "ntdll"] {
            println!("cargo:rustc-link-lib={lib}");
        }
    } else {
        println!("cargo:rustc-link-lib=pthread");
        println!("cargo:rustc-link-lib=dl");
        println!("cargo:rustc-link-lib=m");
    }
}
