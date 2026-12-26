use super::*;

#[test]
fn a_unit_is_named_after_the_programs_desktop_entry() {
    assert_eq!(
        unit_name("org.gnome.Calculator.desktop", 7),
        "app-compass-org.gnome.Calculator-7.scope"
    );
    assert_eq!(
        unit_name("snap-store/é.desktop", 7),
        r"app-compass-snap\x2dstore\x2f\xc3\xa9-7.scope"
    );
}

#[test]
fn only_a_program_started_here_has_a_process() {
    let launched = |pid: Option<i32>| {
        let data = VariantDict::new(None);
        if let Some(pid) = pid {
            data.insert("pid", pid);
        }
        pid_of(&data.end())
    };
    assert_eq!(launched(Some(42)), Some(42));
    assert_eq!(launched(Some(0)), None);
    assert_eq!(launched(None), None);
}
