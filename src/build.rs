fn main() {
    println!("cargo:rerun-if-changed=src/capabilities");
    println!("cargo:rerun-if-changed=src/icons");
    println!("cargo:rerun-if-changed=tauri.conf.json");
    tauri_build::try_build(
        tauri_build::Attributes::new().capabilities_path_pattern("./src/capabilities/**/*"),
    )
    .expect("failed to run tauri-build");
}
