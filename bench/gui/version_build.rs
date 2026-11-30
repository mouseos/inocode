// Embeds the resolved toolkit version from this workspace's Cargo.lock as TOOLKIT_VERSION.
fn main() {
    let crate_name = match std::env::var("CARGO_PKG_NAME").unwrap().as_str() {
        "slint-bench" => "slint",
        _ => "eframe",
    };
    let lock = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../Cargo.lock");
    println!("cargo:rerun-if-changed={}", lock.display());
    let text = std::fs::read_to_string(&lock).unwrap_or_default();
    let needle = format!("name = \"{crate_name}\"\nversion = \"");
    let version = text
        .find(&needle)
        .map(|i| &text[i + needle.len()..])
        .and_then(|rest| rest.split('"').next())
        .unwrap_or("unknown");
    println!("cargo:rustc-env=TOOLKIT_VERSION={crate_name} {version}");
}
