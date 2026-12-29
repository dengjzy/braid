//! Run from an empty disposable directory. Read a one-time invitation from stdin.
use std::ffi::{CStr, CString};
use std::time::Duration;
fn call(op: &str, arg: &str) -> String {
    let dir = CString::new(".").unwrap();
    let op = CString::new(op).unwrap();
    let arg = CString::new(arg).unwrap();
    unsafe {
        let ptr = braid_mobile::braid_command(dir.as_ptr(), op.as_ptr(), arg.as_ptr());
        let value = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        braid_mobile::braid_free(ptr);
        assert!(!value.starts_with('!'), "{value}");
        value
    }
}
fn main() {
    assert!(
        !std::path::Path::new("braid.yaml").exists(),
        "use an empty directory"
    );
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
    let code = line.trim();
    println!("{}", call("pairInfo", code));
    println!("joined {}", call("pairJoin", code));
    call("start", "");
    for i in 0..24 {
        std::thread::sleep(Duration::from_secs(5));
        if i == 5 {
            println!("{}", call("networkChanged", ""));
        }
        let status: serde_json::Value = serde_json::from_str(&call("dashboard", "")).unwrap();
        println!(
            "running={} peers={}",
            status["running"],
            status["peers"].as_object().unwrap().len()
        );
    }
    call("stop", "");
}
