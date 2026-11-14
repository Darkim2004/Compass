fn main() {
    // The Tauri context (configuration, icons, capabilities) is only used by
    // the Windows build; see Cargo.toml.
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // tauri-build asks to rerun only when tauri.conf.json or the
        // capabilities change, so new icons would keep the executable's
        // previously compiled icon resource. Watch them too.
        println!("cargo:rerun-if-changed=icons");
        tauri_build::build();
    }
}
