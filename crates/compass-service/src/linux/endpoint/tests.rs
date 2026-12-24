use super::*;

const ME: u32 = 1000;

fn choice(named: Option<&str>, runtime: Option<&str>) -> Result<Choice> {
    let owner = |directory: &Path| match directory.to_str().unwrap() {
        "/run/user/1000" => Some(ME),
        "/run/user/1001" => Some(1001),
        _ => None,
    };
    choose(named.map(Into::into), runtime.map(Into::into), owner, ME)
}

fn client(named: Option<&str>, runtime: Option<&str>) -> Vec<String> {
    let endpoints = choice(named, runtime).unwrap().for_client();
    for endpoint in &endpoints {
        assert_eq!(
            endpoint.is_service,
            endpoint.path == Path::new(SERVICE_SOCKET)
        );
    }
    endpoints
        .into_iter()
        .map(|endpoint| endpoint.path.to_str().unwrap().to_owned())
        .collect()
}

#[test]
fn the_accounts_own_folder_holds_its_host_and_is_tried_before_the_service() {
    let runtime = Some("/run/user/1000");
    let host = choice(None, runtime).unwrap().for_foreground().unwrap();
    assert_eq!(host, Path::new("/run/user/1000/compass.sock"));
    assert_eq!(
        client(None, runtime),
        ["/run/user/1000/compass.sock", SERVICE_SOCKET]
    );
}

#[test]
fn a_folder_that_is_not_the_accounts_own_is_not_used() {
    for runtime in [
        None,
        Some(""),
        Some("run/user/1000"),
        Some("/run/user/1001"),
        Some("/run/user/4242"),
    ] {
        let refused = choice(None, runtime).unwrap().for_foreground().unwrap_err();
        assert!(refused.to_string().contains("COMPASS_SOCKET"), "{refused}");
        assert_eq!(client(None, runtime), [SERVICE_SOCKET], "{runtime:?}");
    }
}

#[test]
fn a_named_socket_is_the_only_one_and_must_be_absolute() {
    let named = Some("/tmp/mine.sock");
    for runtime in [None, Some("/run/user/1000")] {
        let host = choice(named, runtime).unwrap().for_foreground().unwrap();
        assert_eq!(host, Path::new("/tmp/mine.sock"));
        assert_eq!(client(named, runtime), ["/tmp/mine.sock"]);
    }
    for relative in ["", "mine.sock"] {
        let refused = choice(Some(relative), Some("/run/user/1000"))
            .err()
            .unwrap();
        assert!(refused.to_string().contains("absolute"), "{refused}");
    }
}
