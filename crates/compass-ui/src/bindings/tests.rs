use super::*;

#[test]
fn the_page_bindings_match_the_rust_payload_types() {
    let rendered = render();
    if std::env::var_os(UPDATE_VARIABLE).is_some() {
        std::fs::write(PATH, &rendered).unwrap();
        return;
    }
    let committed = std::fs::read_to_string(PATH)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert!(
        committed == rendered,
        "ui/src/bindings.ts differs from the Rust payload types; regenerate it with \
         $env:{UPDATE_VARIABLE} = \"1\"; cargo test -p compass-ui bindings; \
         Remove-Item Env:{UPDATE_VARIABLE}\n\nexpected:\n{rendered}\ncommitted:\n{committed}"
    );
}
