//! Points `TIDEPOOL_WEB_DIST` at the built page (`web/dist`), or at a placeholder
//! when the page hasn't been built, so `cargo test` works without node.
use std::path::PathBuf;

fn main() {
    let web = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web");
    let dist = web.join("dist");
    let dir = if dist.join("index.html").exists() {
        println!("cargo:rerun-if-changed={}", dist.display());
        dist
    } else {
        // Watch web/ so a later `vite build` is picked up.
        println!("cargo:rerun-if-changed={}", web.display());
        let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("web-placeholder");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(
            out.join("index.html"),
            "<!doctype html><html><body>Page not built: run ./build.sh</body></html>\n",
        )
        .unwrap();
        out
    };
    println!("cargo:rustc-env=TIDEPOOL_WEB_DIST={}", dir.display());
}
