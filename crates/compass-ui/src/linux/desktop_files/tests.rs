use super::*;

#[test]
fn the_program_of_a_service_file_is_the_first_word_of_its_command() {
    let file = std::env::temp_dir().join(format!("compass-ui-{}.service", std::process::id()));
    std::fs::write(
        &file,
        "[D-BUS Service]\nName=x\nExec=/usr/bin/compass-ui --hidden\n",
    )
    .unwrap();
    assert_eq!(
        program_of(&file, "D-BUS Service"),
        Some("/usr/bin/compass-ui".into())
    );
    assert_eq!(program_of(&file, "Desktop Entry"), None);
    std::fs::remove_file(&file).unwrap();
    assert_eq!(program_of(&file, "D-BUS Service"), None);
}
