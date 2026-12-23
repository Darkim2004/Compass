use super::super::Kind;
use super::*;

const MOUSE: &str = "::{6C8EEC18-8D75-41B2-A177-8831D59D2D50}";
const PRINTERS: &str = "::{A8A91A66-3A7D-4424-8D24-04E180695C7A}";
const DEVICE_MANAGER: &str = "::{74246BFC-4C96-11D0-ABEF-0020AF6B0B7A}";

fn listed(id: &str, name: &str, tool: Option<&str>, words: &str) -> Listed {
    Listed {
        id: id.into(),
        name: name.into(),
        tool: tool.map(str::to_owned),
        words: words.into(),
        item: vec![0, 0],
    }
}

fn tool(id: &str, name: &str) -> Listed {
    listed(id, name, None, "")
}

fn task_id(number: usize) -> String {
    format!("{{00000000-0000-0000-0000-{number:012}}}")
}

fn ids(settings: &[WindowsSetting]) -> Vec<&str> {
    settings.iter().map(|one| one.id.as_str()).collect()
}

#[test]
fn a_tool_and_its_task_are_built_from_what_the_shell_lists() {
    let task = listed(
        &task_id(1),
        "Change mouse settings",
        Some("Mouse"),
        "pointer; speed ;;double-click;",
    );
    let built = build(vec![tool(MOUSE, "Mouse")], vec![task]);
    assert_eq!(built[0].kind(), Kind::Tool);
    assert_eq!(built[0].path(), format!("settings:{MOUSE}"));
    assert_eq!(built[0].page_name, None);
    assert_eq!(built[1].kind(), Kind::Single);
    assert_eq!(built[1].names, ["Change mouse settings"]);
    assert_eq!(built[1].words, ["pointer", "speed", "double-click"]);
    assert_eq!(built[1].page_name.as_deref(), Some("Mouse"));
    assert!(built.iter().all(|one| one.symbol.is_none()));
    let item = Destination::ControlPanel {
        item: vec![0, 0],
        task: true,
    };
    assert_eq!(built[1].destination, item);
}

#[test]
fn what_another_program_adds_and_what_has_no_name_is_left_out() {
    let nameless =
        "::{21EC2020-3AEA-1069-A2DD-08002B30309D}\\::{98F2AB62-0E29-4E4C-8EE7-B542E66740B1}";
    let tools = vec![
        tool("{8FE2A5D0-1D2C-4B5D-9F0E-0C4DE4A2B7A1}", "Audio Manager"),
        tool("::{98F2AB62-0E29-4E4C-8EE7-B542E66740B1}", nameless),
        tool("::{36EEF7DB-88AD-4E81-AD49-0E313F0C35F8}", ""),
        tool("C:\\Windows\\System32\\other.cpl", "Other"),
        tool(MOUSE, "Mouse"),
    ];
    let tasks = vec![
        listed(MOUSE, "Not a task", None, ""),
        listed(&task_id(1), "", None, ""),
        listed(&task_id(2), "Change mouse settings", None, ""),
    ];
    assert_eq!(ids(&build(tools, tasks)), [MOUSE, &task_id(2)]);
}

#[test]
fn a_task_with_the_name_of_any_tool_is_left_out() {
    let tools = vec![
        tool(DEVICE_MANAGER, "Device Manager"),
        tool(PRINTERS, "Devices and Printers"),
    ];
    let of_printers = |id, name| listed(id, name, Some("Devices and Printers"), "");
    let (first, second) = (task_id(1), task_id(2));
    let tasks = vec![
        of_printers(&first, "Device manager"),
        of_printers(&second, "Add a device"),
    ];
    let built = build(tools, tasks);
    assert_eq!(ids(&built), [DEVICE_MANAGER, PRINTERS, &second]);
}

#[test]
fn what_the_start_menu_has_already_is_left_out() {
    let tools = vec![tool(WINDOWS_TOOLS, "Windows Tools"), tool(MOUSE, "Mouse")];
    let tasks = vec![listed(TASK_MANAGER, "View running processes", None, "")];
    assert_eq!(ids(&build(tools, tasks)), [MOUSE]);
}

#[test]
fn a_search_word_of_many_tasks_finds_none_of_them() {
    let words_with = |tasks: usize| {
        let tasks = (0..tasks)
            .map(|number| listed(&task_id(number), "Task", None, "Easier;EASIER;speed"))
            .chain([listed(&task_id(99), "Other", None, "rare")]);
        let built = build(Vec::new(), tasks.collect());
        (built[0].words.clone(), built.last().unwrap().words.clone())
    };
    let (kept, _) = words_with(COMMON_WORD);
    assert_eq!(kept, ["Easier", "EASIER", "speed"]);
    let (dropped, rare) = words_with(COMMON_WORD + 1);
    assert!(dropped.is_empty());
    assert_eq!(rare, ["rare"]);
}
