use std::{env, fs, path::PathBuf};

fn main() {
    const PAGE: &str = "src/webui_page.html";
    println!("cargo:rerun-if-changed={PAGE}");
    let html = fs::read(PAGE).expect("read embedded Web UI");
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&html, 10);
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("panel.zlib"), compressed).expect("write compressed Web UI");
}
