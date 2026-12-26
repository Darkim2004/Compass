fn main() {
    println!("cargo:rustc-check-cfg=cfg(window)");
    let is_set = |name: &str| std::env::var_os(name).is_some();
    let on_windows = is_set("CARGO_CFG_WINDOWS");
    if on_windows || is_set("CARGO_FEATURE_LAUNCHER") {
        println!("cargo:rustc-cfg=window");
        // tauri_build does not watch icons/, so a changed icon would not rebuild.
        println!("cargo:rerun-if-changed=icons");
        tauri_build::build();
    }
}
