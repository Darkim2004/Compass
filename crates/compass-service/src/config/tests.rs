use super::*;

#[test]
fn journals_are_created_unless_the_file_turns_it_off() {
    let temp = crate::test_support::TempDir::new();
    let dir = &temp.0;
    let create = || configured_settings(dir, false).unwrap().create_journals;
    assert!(create(), "no config.json");
    for (text, expected) in [
        (r#"{}"#, true),
        (r#"{"exclusions": ["C:\\Temp"]}"#, true),
        (r#"{"create_journals": true}"#, true),
        (r#"{"create_journals": false}"#, false),
    ] {
        std::fs::write(dir.join("config.json"), text).unwrap();
        assert_eq!(create(), expected, "{text}");
    }
    std::fs::write(dir.join("config.json"), r#"{"create_journals": "no"}"#).unwrap();
    assert!(configured_settings(dir, false).is_err());
}

#[test]
fn relative_configured_paths_become_absolute() {
    let resolved = absolute(PathBuf::from("data"));
    assert!(resolved.is_absolute());
    assert_eq!(resolved, std::env::current_dir().unwrap().join("data"));
}

#[test]
fn a_list_of_paths_is_split_at_the_systems_separator() {
    let (list, expected) = if cfg!(windows) {
        (r"C:\a b; ;D:\c:x", [r"C:\a b", r"D:\c:x"])
    } else {
        ("/a b: :/c;x", ["/a b", "/c;x"])
    };
    assert_eq!(split_paths(list), expected.map(PathBuf::from));
}

#[cfg(not(windows))]
mod home {
    use super::*;

    fn scope(home: &str, variables: &[(&str, &str)]) -> (PathBuf, Vec<PathBuf>) {
        home_scope(Some(home.into()), |name| {
            variables
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, value)| value.into())
        })
        .unwrap()
    }

    fn left_out(home: &str, variables: &[(&str, &str)]) -> Vec<PathBuf> {
        scope(home, variables).1
    }

    fn paths<const N: usize>(paths: [&str; N]) -> Vec<PathBuf> {
        paths.map(PathBuf::from).to_vec()
    }

    #[test]
    fn the_home_folder_is_indexed_without_its_cache_and_trash() {
        assert_eq!(
            scope("/home/ada/", &[]),
            (
                PathBuf::from("/home/ada"),
                paths(["/home/ada/.cache", "/home/ada/.local/share/Trash"])
            )
        );
        assert_eq!(
            left_out(
                "/home/ada",
                &[
                    ("XDG_CACHE_HOME", "/var/ada/cache"),
                    ("XDG_DATA_HOME", "/home/ada/data")
                ]
            ),
            paths(["/var/ada/cache", "/home/ada/data/Trash"])
        );
    }

    #[test]
    fn a_folder_variable_that_is_relative_or_holds_the_home_is_not_trusted() {
        let trash = "/home/ada/.local/share/Trash";
        assert_eq!(
            left_out("/home/ada", &[("XDG_CACHE_HOME", "cache")]),
            paths(["/home/ada/.cache", trash])
        );
        for whole in ["/home/ada", "/home", "/", "/home/ada/x/.."] {
            assert_eq!(
                left_out("/home/ada", &[("XDG_CACHE_HOME", whole)]),
                paths([trash]),
                "{whole}"
            );
        }
    }

    #[test]
    fn the_service_leaves_out_caches_snapshots_and_the_trash_of_each_home() {
        let homes = paths(["/home/ada", "/root"]);
        assert_eq!(
            caches_and_snapshots(homes.into_iter()),
            paths([
                "/var/cache",
                "/timeshift",
                "/home/ada/.cache",
                "/home/ada/.local/share/Trash",
                "/root/.cache",
                "/root/.local/share/Trash",
            ])
        );
        assert_eq!(data_dir(false).unwrap(), Path::new("/var/lib/compass"));
        assert_eq!(config_dir(false).unwrap(), Path::new("/etc/compass"));
    }

    #[test]
    fn the_hosts_own_folders_are_the_users_or_one_chosen() {
        let own = |home: Option<&str>, variables: &[(&str, &str)]| {
            [DATA_HOME, CONFIG_HOME].map(|folder| {
                let variable = |name: &str| {
                    let known = variables.iter().find(|(known, _)| *known == name);
                    known.map(|(_, value)| value.into())
                };
                own_dir(folder, home.map(PathBuf::from), variable)
                    .map(|dir| dir.display().to_string())
                    .unwrap_or_default()
            })
        };
        let ada = Some("/home/ada");
        let data = "/home/ada/.local/share/compass";
        let config = "/home/ada/.config/compass";
        assert_eq!(own(ada, &[]), [data, config]);
        let named = [("XDG_DATA_HOME", "/d"), ("XDG_CONFIG_HOME", "/c/../e")];
        assert_eq!(own(ada, &named), ["/d/compass", "/e/compass"]);
        assert_eq!(own(None, &named), ["/d/compass", "/e/compass"]);
        assert_eq!(own(ada, &[("XDG_CONFIG_HOME", "e")]), [data, config]);
        let chosen = [named[0], named[1], ("COMPASS_DATA_DIR", "/chosen")];
        assert_eq!(own(ada, &chosen), ["/chosen", "/chosen"]);
        assert_eq!(own(None, &named[..1]), ["/d/compass", ""]);
        assert_eq!(own(Some("ada"), &[]), ["", ""]);
    }

    #[test]
    fn a_home_that_is_not_unicode_is_indexed_by_its_text_and_holds_its_own_files() {
        use std::os::unix::ffi::OsStringExt;
        let odd = |after: &str| {
            let bytes = [b"/home/ad\xE9".as_slice(), after.as_bytes()].concat();
            OsString::from_vec(bytes)
        };
        let variable = |name: &str| (name == "XDG_CACHE_HOME").then(|| odd("/cached"));
        let (home, left_out) = home_scope(Some(odd("").into()), variable).unwrap();
        assert_eq!(home, PathBuf::from("/home/ad\u{10F0E9}"));
        let expected = [
            "/home/ad\u{10F0E9}/cached",
            "/home/ad\u{10F0E9}/.local/share/Trash",
        ];
        assert_eq!(left_out, paths(expected));

        let own = own_dir(DATA_HOME, Some(odd("").into()), |_| None).unwrap();
        assert_eq!(own, PathBuf::from(odd("/.local/share/compass")));
        let chosen = |name: &str| (name == CHOSEN_DIRECTORY).then(|| odd("/chosen"));
        let own = own_dir(DATA_HOME, None, chosen).unwrap();
        assert_eq!(own, PathBuf::from(odd("/chosen")));
    }

    #[test]
    fn a_home_that_is_not_known_is_a_configuration_error() {
        assert!(home_scope(None, |_| None).is_err());
        assert!(home_scope(Some("ada".into()), |_| None).is_err());
    }

    #[test]
    fn parent_folders_are_resolved_as_the_walk_resolves_them() {
        assert_eq!(absolute("/a/b/../c/".into()), PathBuf::from("/a/c"));
    }
}
