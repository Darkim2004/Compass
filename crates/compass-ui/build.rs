fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // tauri_build does not watch icons/, so a changed icon would not rebuild.
        println!("cargo:rerun-if-changed=icons");
        tauri_build::build();
    }
}
