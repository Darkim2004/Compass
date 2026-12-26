use super::*;

fn request(method: Method, uri: &str) -> Request<Vec<u8>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Vec::new())
        .unwrap()
}

fn get(query: &str) -> Result<Wanted, StatusCode> {
    parse(&request(
        Method::GET,
        &format!("http://icon.localhost/icon?{query}"),
    ))
}

#[cfg(not(windows))]
#[test]
fn on_linux_only_an_application_has_an_icon_of_its_own() {
    let wanted = get("path=app%3Aorg.gnome.Nautilus.desktop&size=40").unwrap();
    assert_eq!(wanted.path, "app:org.gnome.Nautilus.desktop");
    assert_eq!(
        wanted.key.subject,
        Subject::Item {
            path: "app:org.gnome.Nautilus.desktop".into(),
            version: 0
        }
    );
    for path in ["%2Fetc%2Fhosts", "", "app", "C%3A%5Ca.exe"] {
        let answer = get(&format!("path={path}&size=40"));
        assert_eq!(answer.unwrap_err(), StatusCode::BAD_REQUEST, "{path}");
    }
}

#[cfg(windows)]
#[test]
fn requests_are_read_or_refused() {
    let wanted = get("path=C%3A%5CWindows%5Cnotepad.exe&size=40&v=1700000000").unwrap();
    assert_eq!(wanted.path, "C:\\Windows\\notepad.exe");
    assert_eq!(wanted.size, 40);
    assert_eq!(
        wanted.key.subject,
        Subject::Item {
            path: "c:\\windows\\notepad.exe".into(),
            version: 1_700_000_000
        }
    );
    let other = parse(&request(
        Method::GET,
        "icon://localhost/icon?size=16&path=D%3A%5C",
    ))
    .unwrap();
    assert_eq!(other.path, "D:\\");
    assert_eq!(other.size, 16);
    let app = get("path=shell%3AAppsFolder%5CMicrosoft.WindowsNotepad_8wekyb3d8bbwe!App&size=40")
        .unwrap();
    assert_eq!(
        app.path,
        "shell:AppsFolder\\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"
    );

    let tool = "settings:::{74246BFC-4C96-11D0-ABEF-0020AF6B0B7A}";
    let encoded = "path=settings%3A%3A%3A%7B74246BFC-4C96-11D0-ABEF-0020AF6B0B7A%7D&size=40";
    assert_eq!(get(encoded).unwrap().path, tool);

    let refused = |query: &str| get(query).unwrap_err();
    assert_eq!(
        refused("path=C%3A%5Ca.exe&size=15"),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        refused("path=C%3A%5Ca.exe&size=257"),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        refused("path=C%3A%5Ca.exe&size=big"),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(refused("path=C%3A%5Ca.exe"), StatusCode::BAD_REQUEST);
    assert_eq!(refused("size=40"), StatusCode::BAD_REQUEST);
    assert_eq!(refused("path=&size=40"), StatusCode::BAD_REQUEST);
    assert_eq!(refused("path=a.exe&size=40"), StatusCode::BAD_REQUEST);
    assert_eq!(refused("path=C%3Aa.exe&size=40"), StatusCode::BAD_REQUEST);
    assert_eq!(refused("path=%5Ca.exe&size=40"), StatusCode::BAD_REQUEST);
    assert_eq!(
        refused("path=shell%3ADesktop&size=40"),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        refused("path=C%3A%5Ca%00.exe&size=40"),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        refused("path=C%3A%5Ca.exe&size=40&v=x"),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        parse(&request(
            Method::POST,
            "http://icon.localhost/icon?path=C%3A%5Ca.exe&size=40"
        ))
        .unwrap_err(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        parse(&request(
            Method::GET,
            "http://icon.localhost/other?path=C%3A%5Ca.exe&size=40"
        ))
        .unwrap_err(),
        StatusCode::NOT_FOUND
    );
}

#[cfg(windows)]
#[test]
fn encoded_and_non_ascii_paths_are_decoded() {
    let wanted =
        get("path=C%3A%5CUsers%5CAndr%C3%A9%5Ccaf%C3%A9%20%26%20%2B1%20%232.exe&size=32&v=-5")
            .unwrap();
    assert_eq!(wanted.path, "C:\\Users\\Andr\u{e9}\\caf\u{e9} & +1 #2.exe");
    assert_eq!(
        wanted.key.subject,
        Subject::Item {
            path: "c:\\users\\andr\u{e9}\\caf\u{e9} & +1 #2.exe".into(),
            version: -5
        }
    );
    let greek = get("path=C%3A%5C%CE%91%CE%92.TXT&size=32").unwrap();
    assert_eq!(greek.path, "C:\\\u{391}\u{392}.TXT");
    assert_eq!(
        get("path=C%3A%2Fx%2Fa.exe&size=32").unwrap().path,
        "C:\\x\\a.exe"
    );
}

#[cfg(windows)]
#[test]
fn keys_follow_the_kind_of_item() {
    let subject = |path: &str| Key::for_path(path, 7, 40).subject;
    let item = |path: &str| Subject::Item {
        path: path.into(),
        version: 7,
    };
    for extension in OWN_ICON_EXTENSIONS {
        let path = format!("C:\\Apps\\Tool.{}", extension.to_uppercase());
        assert_eq!(subject(&path), item(&path.to_lowercase()), "{path}");
    }
    assert_eq!(subject("C:\\"), item("c:\\"));
    assert_eq!(subject("d:\\"), item("d:\\"));
    for own in [
        "shell:AppsFolder\\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
        "shell:AppsFolder\\Chrome",
        "settings:::{74246BFC-4C96-11D0-ABEF-0020AF6B0B7A}",
        "settings:{7B086E4E-366C-454A-85CC-B8B533482B10}",
    ] {
        assert_eq!(subject(own), item(&own.to_lowercase()), "{own}");
    }
    assert_eq!(subject("C:\\notes.TXT"), Subject::Extension("txt".into()));
    assert_eq!(
        subject("C:\\a.b\\notes.tar.gz"),
        Subject::Extension("gz".into())
    );
    assert_eq!(
        subject("C:\\repo\\.gitignore"),
        Subject::Extension("gitignore".into())
    );
    assert_eq!(subject("C:\\a.b\\LICENSE"), Subject::NoExtension);
    assert_eq!(subject("C:\\trailing."), Subject::NoExtension);
    assert_eq!(subject("C:\\Users\\"), Subject::Folder);
    assert_eq!(
        Key::for_path("C:\\a\\x.txt", 1, 40),
        Key::for_path("D:\\b\\y.TXT", 2, 40)
    );
    assert_ne!(
        Key::for_path("C:\\a\\x.txt", 1, 40),
        Key::for_path("C:\\a\\x.txt", 1, 20)
    );
    assert_ne!(
        Key::for_path("C:\\a.exe", 1, 40),
        Key::for_path("C:\\a.exe", 2, 40)
    );
}

#[test]
fn the_cache_forgets_the_least_recently_used() {
    let mut lru = Lru::new(2);
    lru.insert("a", 1);
    lru.insert("b", 2);
    assert_eq!(lru.get(&"a"), Some(&1));
    lru.insert("c", 3);
    assert_eq!(lru.get(&"b"), None);
    assert_eq!(lru.get(&"a"), Some(&1));
    assert_eq!(lru.get(&"c"), Some(&3));
    lru.insert("a", 10);
    lru.insert("d", 4);
    assert_eq!(lru.get(&"c"), None);
    assert_eq!(lru.get(&"a"), Some(&10));
    assert_eq!(lru.get(&"d"), Some(&4));
    assert_eq!(lru.entries.len(), 2);
    assert_eq!(lru.order.len(), 2);
}

#[test]
fn responses_carry_the_png_or_only_a_status() {
    let ok = response(Ok(Arc::from(&b"png"[..])));
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(ok.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(ok.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    assert_eq!(ok.body(), b"png");
    let failed = response(Err(StatusCode::GATEWAY_TIMEOUT));
    assert_eq!(failed.status(), StatusCode::GATEWAY_TIMEOUT);
    assert!(failed.body().is_empty());
}
