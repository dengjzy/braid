//! rustc --edition 2021 mobile/release.rs -o /tmp/braid-release
//! Run the executable at the repository root with one or more platform names.
use std::{env, path::PathBuf, process::Command};
fn run(cmd: &mut Command) {
    let status = cmd.status().expect("could not start build tool");
    assert!(status.success(), "build failed with {status}");
}
fn main() {
    let platforms: Vec<_> = env::args().skip(1).collect();
    assert!(
        !platforms.is_empty(),
        "choose linux windows android macos ios"
    );
    let root = env::current_dir().unwrap();
    let target = root.join(env::var_os("CARGO_TARGET_DIR").unwrap_or("target".into()));
    for os in platforms {
        let triple = match os.as_str() {
            "android" => Some("aarch64-linux-android"),
            "ios" => Some("aarch64-apple-ios"),
            _ => None,
        };
        let mut cargo = if let Some(target) = triple {
            let mut cmd = Command::new("python3");
            cmd.args(["-B", "bundle/release.py", "cargo", target]);
            cmd
        } else {
            Command::new("cargo")
        };
        cargo
            .env("CARGO_PROFILE_RELEASE_OPT_LEVEL", "s")
            .env("CARGO_PROFILE_RELEASE_STRIP", "symbols");
        match os.as_str() {
            "linux" | "windows" => {
                assert!(
                    cfg!(target_os = "linux"),
                    "use Linux with the bundle toolchains"
                );
                let mut c = Command::new("bash");
                c.arg("bundle/build.sh").env("BRAID_CHANNELS", "embedded");
                if os == "windows" {
                    c.args(["--target", "x86_64-pc-windows-gnu"]);
                } else {
                    c.env("BRAID_TINY", "1");
                }
                run(&mut c);
            }
            "macos" => {
                assert!(cfg!(target_os = "macos"));
                run(cargo.args([
                    "build",
                    "--locked",
                    "--release",
                    "-p",
                    "braid-cli",
                    "--features",
                    "embedded,small-logs",
                    "--bin",
                    "braid",
                ]));
            }
            "android" => {
                let sdk = PathBuf::from(env::var_os("ANDROID_HOME").expect("set ANDROID_HOME"));
                let ndk = sdk
                    .join("ndk/27.2.12479018/toolchains/llvm/prebuilt")
                    .join(if cfg!(target_os = "macos") {
                        "darwin-x86_64"
                    } else {
                        "linux-x86_64"
                    })
                    .join("bin");
                let cc = ndk.join("aarch64-linux-android26-clang");
                cargo
                    .env("CC_aarch64_linux_android", &cc)
                    .env(
                        "CXX_aarch64_linux_android",
                        ndk.join("aarch64-linux-android26-clang++"),
                    )
                    .env("AR_aarch64_linux_android", ndk.join("llvm-ar"))
                    .env("CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER", &cc);
                run(cargo.args([
                    "rustc",
                    "--locked",
                    "--release",
                    "--target",
                    "aarch64-linux-android",
                    "-p",
                    "braid-mobile",
                    "--lib",
                    "--crate-type",
                    "cdylib",
                    // NDK r27 defaults to 4 KiB. Support 16 KiB Android pages too.
                    "--",
                    "-C",
                    "link-arg=-Wl,-z,max-page-size=16384",
                    "-C",
                    "link-arg=-Wl,-z,common-page-size=16384",
                ]));
                run(Command::new("bash")
                    .arg("mobile/android/build.sh")
                    .arg(target.join("aarch64-linux-android/release/libbraid_mobile.so")));
            }
            "ios" => {
                cargo.env_remove("CARGO_PROFILE_RELEASE_STRIP");
                assert!(cfg!(target_os = "macos"));
                run(cargo
                    .env("IPHONEOS_DEPLOYMENT_TARGET", "16.0")
                    .env("CARGO_TARGET_DIR", root.join("target"))
                    .args([
                        "rustc",
                        "--locked",
                        "--release",
                        "--target",
                        "aarch64-apple-ios",
                        "-p",
                        "braid-mobile",
                        "--lib",
                        "--crate-type",
                        "staticlib",
                    ]));
                run(Command::new("xcodebuild").args([
                    "-project",
                    "mobile/ios/Braid.xcodeproj",
                    "-scheme",
                    "Braid",
                    "-configuration",
                    "Release",
                    "-sdk",
                    "iphoneos",
                    "-destination",
                    "generic/platform=iOS",
                    "-derivedDataPath",
                    "target/ios-build",
                    "CODE_SIGNING_ALLOWED=NO",
                ]));
            }
            _ => panic!("unknown platform {os}"),
        }
    }
}
