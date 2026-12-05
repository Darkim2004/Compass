use super::*;

const NOTEPAD: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap3="http://schemas.microsoft.com/appx/manifest/uap/windows10/3"
         xmlns:desktop="http://schemas.microsoft.com/appx/manifest/desktop/windows10">
  <Applications>
    <Application Id="App" Executable="Notepad\Notepad.exe" EntryPoint="Windows.FullTrustApplication">
      <uap:VisualElements DisplayName="ms-resource:AppName" />
      <Extensions>
        <uap3:Extension Category="windows.appExecutionAlias" EntryPoint="Windows.FullTrustApplication">
          <uap3:AppExecutionAlias>
            <desktop:ExecutionAlias Alias="notepad.exe"/>
          </uap3:AppExecutionAlias>
        </uap3:Extension>
      </Extensions>
    </Application>
  </Applications>
</Package>"#;

#[test]
fn reads_the_executable_and_namespaced_aliases() {
    assert_eq!(
        applications(NOTEPAD).unwrap(),
        vec![PackageApplication {
            id: "App".into(),
            executable: Some("Notepad\\Notepad.exe".into()),
            aliases: vec!["notepad.exe".into()],
        }]
    );
}

#[test]
fn each_alias_belongs_to_its_own_application() {
    let xml = r#"<Package><Applications>
            <Application Id="Tool" Executable="tool.exe">
              <uap5:ExecutionAlias Alias="tool.exe" />
              <uap5:ExecutionAlias Alias="t.exe" />
            </Application>
            <Application Id="Helper" Executable="helper.exe"/>
            <Application Id="Viewer" Executable="a &amp; b.exe">
              <uap5:ExecutionAlias Alias="view.exe" />
            </Application>
          </Applications>
          <uap5:ExecutionAlias Alias="outside.exe" />
        </Package>"#;
    let found = applications(xml).unwrap();
    let summary: Vec<_> = found
        .iter()
        .map(|app| {
            (
                app.id.as_str(),
                app.executable.as_deref(),
                app.aliases.clone(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                "Tool",
                Some("tool.exe"),
                vec!["tool.exe".into(), "t.exe".into()]
            ),
            ("Helper", Some("helper.exe"), vec![]),
            ("Viewer", Some("a & b.exe"), vec!["view.exe".into()]),
        ]
    );
}

#[test]
fn an_application_without_an_executable_is_kept() {
    let found = applications(r#"<Package><Application Id="Web"/></Package>"#).unwrap();
    assert_eq!(found[0].executable, None);
}

#[test]
fn garbage_is_an_error_not_a_panic() {
    assert!(applications("<Package><Application Id=\"A\" Executable=</Package>").is_err());
    assert_eq!(applications("").unwrap(), vec![]);
    assert_eq!(applications("not xml at all").unwrap(), vec![]);
}
