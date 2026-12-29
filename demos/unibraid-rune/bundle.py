#!/usr/bin/env python3
"""Turn a Rune wasm32 cdylib into one offline HTML file. No CDN, server, or filesystem fetch."""
import argparse
import base64
import gzip
import html
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
PROJECT = HERE.parents[1]
FACES = ("Inter-Regular.ttf", "Inter-Medium.ttf", "Inter-SemiBold.ttf")


def rune_checkout():
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    checkouts = cargo_home / "git" / "checkouts"
    return next(checkouts.glob("rune-*/91e1516"), PROJECT / "target/ub-demo/rune")


def executable(override, name, *fallbacks):
    candidate = shutil.which(override or name)
    if candidate:
        return Path(candidate).resolve()
    if not override:
        return next((f.resolve() for f in fallbacks if f.is_file() and os.access(f, os.X_OK)), None)
    return None


def payload(path):
    data = gzip.compress(path.read_bytes(), compresslevel=6, mtime=0)
    return base64.b64encode(data).decode("ascii")


def bundled_program(wasm, bindgen, esbuild):
    with tempfile.TemporaryDirectory(prefix="rune-pack-") as tmp:
        root = Path(tmp)
        subprocess.run([bindgen, "--target", "web", "--no-typescript", "--remove-name-section",
                        "--out-dir", root, "--out-name", "app", wasm], check=True)
        # Rune ships a small Latin subset in Wasm. When Chinese text is shown,
        # its web host requests the full Inter faces alongside the document.
        # Supply them only in the bundled code's lexical scope, without replacing
        # the browser's global fetch or modifying any Rune or Wasm source files.
        (root / "assets.js").write_text("""
const fonts = new Map(FACES.map(name => [new URL(name, document.baseURI).href, name]));

export function inflate(id) {
  const payload = document.getElementById(id).textContent.trim();
  let bytes;
  if (typeof Uint8Array.fromBase64 === "function") {
    bytes = Uint8Array.fromBase64(payload);
  } else {
    const decoded = atob(payload);
    bytes = new Uint8Array(decoded.length);
    for (let i = 0; i < bytes.length; ++i) bytes[i] = decoded.charCodeAt(i);
  }
  return new Blob([bytes]).stream().pipeThrough(new DecompressionStream("gzip"));
}

export async function fetch(resource, init) {
  const font = fonts.get(new URL(resource.url ?? resource, document.baseURI).href);
  if (!font) return globalThis.fetch(resource, init);
  init?.signal?.throwIfAborted();
  return new Response(inflate(font), {headers: {'Content-Type': 'font/ttf'}});
}
""".replace("FACES", json.dumps(FACES)), encoding="utf-8")
        (root / "main.js").write_text("""
import init from './app.js';
import {inflate} from './assets.js';
const status = document.getElementById("loading");
try {
  const wasm = await new Response(inflate("rune-data")).arrayBuffer();
  document.getElementById("rune-data").remove();
  await init({module_or_path: wasm});
  status.remove();
} catch (error) {
  status.textContent = '无法启动演示，请使用新版 Chrome、Edge 或 Firefox 打开。';
  console.error(error);
}
""", encoding="utf-8")
        # wasm-bindgen emits the same module namespace once per binding when several
        # functions share an inline_js block. esbuild reports those duplicate keys.
        subprocess.run([esbuild, "main.js", "--bundle", "--platform=browser", "--format=esm",
                        "--inject:./assets.js", "--log-override:duplicate-object-key=silent",
                        "--target=es2022", "--minify", "--legal-comments=inline", "--log-level=warning",
                        "--outfile=all.js"], check=True, cwd=root)
        js = re.sub("</script", r"<\\/script", (root / "all.js").read_text(), flags=re.I)
        return js, payload(root / "app_bg.wasm")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("wasm", type=Path)
    p.add_argument("html", type=Path)
    p.add_argument("--title", default="Braid")
    p.add_argument("--rune", type=Path, default=rune_checkout(),
                   help="Pinned Rune checkout. Defaults to Cargo's cached Git source.")
    p.add_argument("--notice", action="append", default=[], type=Path)
    p.add_argument("--bindgen", default=os.environ.get("WASM_BINDGEN"))
    p.add_argument("--esbuild", default=os.environ.get("ESBUILD"))
    args = p.parse_args()
    bindgen = executable(args.bindgen, "wasm-bindgen", PROJECT / "target/ub-demo/web-tools/bin/wasm-bindgen")
    node_modules = PROJECT / "webui/node_modules"
    esbuild = executable(args.esbuild, "esbuild", node_modules / ".bin/esbuild",
                         *node_modules.glob(".pnpm/esbuild@*/node_modules/esbuild/bin/esbuild"))
    if not bindgen or not esbuild:
        p.error("Missing wasm-bindgen or esbuild. Set WASM_BINDGEN and ESBUILD to their executable paths.")
    if subprocess.check_output([bindgen, "--version"], text=True).strip() != "wasm-bindgen 0.2.129":
        p.error("This Rune build uses wasm-bindgen 0.2.129")
    assets = args.rune / "crates/rune/assets"
    if not all((assets / name).is_file() for name in FACES):
        p.error("Rune fonts not found. Build first or pass --rune PATH_TO_RUNE_CHECKOUT.")
    notice_files = [args.rune / "LICENSE", args.rune / "THIRD_PARTY_NOTICES.md",
                    assets / "Inter-LICENSE.txt", assets / "IBMPlexMono-LICENSE.txt", *args.notice]
    notices = html.escape("\n\n".join(f"{path.name}\n{path.read_text(encoding='utf-8')}" for path in notice_files))
    program, wasm_data = bundled_program(args.wasm.resolve(strict=True), bindgen, esbuild)
    fonts = "\n".join(f'<script id="{name}" type="application/octet-stream">{payload(assets / name)}</script>'
                      for name in FACES)
    args.html.parent.mkdir(parents=True, exist_ok=True)
    args.html.write_text(f"""<!doctype html>
<html lang="zh-CN">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<title>{html.escape(args.title)}</title>
<style>
html, body {{ margin: 0; width: 100%; height: 100%; overflow: hidden; overscroll-behavior: none; touch-action: pinch-zoom }}
#loading {{ font: 16px system-ui; padding: 24px }}
:focus-visible {{ outline: 2px solid var(--rune-focus, Highlight); outline-offset: 2px }}
</style>
<body>
<main id="loading" aria-live="polite">载入演示…</main>
<template id="license-notices"><pre>{notices}</pre></template>
{fonts}
<script id="rune-data" type="application/octet-stream">{wasm_data}</script>
<script type="module">{program}</script>
</body></html>
""", encoding="utf-8")
    print(f"{args.html} ({args.html.stat().st_size:,} bytes)")


if __name__ == "__main__":
    main()
