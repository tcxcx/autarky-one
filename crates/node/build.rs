use std::path::Path;

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
        && std::env::var_os("CARGO_FEATURE_SPOKE").is_some()
    {
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
    if std::env::var_os("CARGO_FEATURE_WEBUI").is_some() {
        let dist_dir = Path::new("../../apps/autarky-central/dist");
        let index_html = dist_dir.join("index.html");
        println!("cargo:rerun-if-changed={}", dist_dir.display());
        if !index_html.is_file() {
            panic!(
                "Missing apps/autarky-central/dist/index.html. Build the viewer first: cd apps/autarky-central && bun install && bun run build"
            );
        }
    }
}
