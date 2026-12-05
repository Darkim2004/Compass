use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

/// Long enough for any wait that must succeed.
const PATIENCE: Duration = Duration::from_secs(10);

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
    // The other form of the scheme's URLs; no `v` means version 0.
    let other = parse(&request(
        Method::GET,
        "icon://localhost/icon?size=16&path=D%3A%5C",
    ))
    .unwrap();
    assert_eq!(other.path, "D:\\");
    assert_eq!(other.size, 16);
    // An app of the Shell's app list (issue #16).
    let app = get("path=shell%3AAppsFolder%5CMicrosoft.WindowsNotepad_8wekyb3d8bbwe!App&size=40")
        .unwrap();
    assert_eq!(
        app.path,
        "shell:AppsFolder\\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"
    );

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

#[test]
fn encoded_and_non_ascii_paths_are_decoded() {
    // encodeURIComponent("C:\\Users\\Andr\u{e9}\\caf\u{e9} & +1 #2.exe")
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
    // Forward slashes are separators too.
    assert_eq!(
        get("path=C%3A%2Fx%2Fa.exe&size=32").unwrap().path,
        "C:\\x\\a.exe"
    );
}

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
    // Apps from the Shell's app list, with or without a dot in the name.
    for app in [
        "shell:AppsFolder\\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
        "shell:AppsFolder\\Chrome",
    ] {
        assert_eq!(subject(app), item(&app.to_lowercase()), "{app}");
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
    // Same file type, one key whatever the folder; sizes are apart.
    assert_eq!(
        Key::for_path("C:\\a\\x.txt", 1, 40),
        Key::for_path("D:\\b\\y.TXT", 2, 40)
    );
    assert_ne!(
        Key::for_path("C:\\a\\x.txt", 1, 40),
        Key::for_path("C:\\a\\x.txt", 1, 20)
    );
    // An application's key changes with the file.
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
    // Replacing is a use, and does not evict.
    lru.insert("a", 10);
    lru.insert("d", 4);
    assert_eq!(lru.get(&"c"), None);
    assert_eq!(lru.get(&"a"), Some(&10));
    assert_eq!(lru.get(&"d"), Some(&4));
    assert_eq!(lru.entries.len(), 2);
    assert_eq!(lru.order.len(), 2);
}

#[test]
fn premultiplied_bgra_becomes_straight_rgba() {
    let mut pixels = vec![
        50, 100, 0, 128, // half transparent
        10, 20, 30, 255, // opaque
        0, 0, 0, 0, // transparent
        200, 200, 200, 100, // over-bright: clamped
    ];
    straighten(&mut pixels);
    assert_eq!(
        pixels,
        vec![0, 199, 100, 128, 30, 20, 10, 255, 0, 0, 0, 0, 255, 255, 255, 100]
    );
    // No alpha anywhere: an opaque image.
    let mut opaque = vec![1, 2, 3, 0, 4, 5, 6, 0];
    straighten(&mut opaque);
    assert_eq!(opaque, vec![3, 2, 1, 255, 6, 5, 4, 255]);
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

/// A gate extractions can be held at.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn pass(&self) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.changed.wait(open).unwrap();
        }
    }

    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.changed.notify_all();
    }
}

/// A doorbell made of a flag and a condition variable.
#[derive(Default)]
struct TestBell {
    rung: Mutex<bool>,
    changed: Condvar,
}

impl Doorbell for TestBell {
    fn ring(&self) {
        *self.rung.lock().unwrap() = true;
        self.changed.notify_all();
    }

    fn wait(&self) {
        let mut rung = self.rung.lock().unwrap();
        while !*rung {
            rung = self.changed.wait(rung).unwrap();
        }
        *rung = false;
    }
}

/// Extracts icons by rule: paths containing `slow` wait at the gate,
/// paths containing `bad` fail, `folder` ones are folders; every
/// extraction is reported on `started` and counted.
struct Fake {
    gate: Arc<Gate>,
    started: Mutex<mpsc::Sender<String>>,
    calls: Arc<AtomicUsize>,
}

impl Extractor for Fake {
    type Bell = TestBell;
    type Thread = ();

    fn bell(&self) -> Result<TestBell, String> {
        Ok(TestBell::default())
    }

    fn enter(&self) -> Result<(), String> {
        Ok(())
    }

    fn extract(&self, path: &str, _size: u32) -> Result<Icon, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _ = self.started.lock().unwrap().send(path.to_owned());
        if path.contains("slow") {
            self.gate.pass();
        }
        if path.contains("bad") {
            return Err("no icon".into());
        }
        Ok(Icon {
            png: path.as_bytes().to_vec(),
            is_dir: path.contains("folder"),
        })
    }
}

struct Harness {
    service: Service<Fake>,
    gate: Arc<Gate>,
    started: mpsc::Receiver<String>,
    calls: Arc<AtomicUsize>,
    answers: mpsc::Receiver<(String, u16, Vec<u8>)>,
    sender: mpsc::Sender<(String, u16, Vec<u8>)>,
}

impl Harness {
    fn new(limits: Limits) -> Self {
        let gate = Arc::new(Gate::default());
        let (started_tx, started) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let (sender, answers) = mpsc::channel();
        let fake = Fake {
            gate: Arc::clone(&gate),
            started: Mutex::new(started_tx),
            calls: Arc::clone(&calls),
        };
        Self {
            service: Service::start(fake, limits),
            gate,
            started,
            calls,
            answers,
            sender,
        }
    }

    /// Ask for the 40 px icon of a path; the answer arrives tagged.
    fn ask(&self, tag: &str, path: &str) {
        let sender = self.sender.clone();
        let tag = tag.to_owned();
        let wanted = Wanted {
            path: path.to_owned(),
            size: 40,
            key: Key::for_path(path, 0, 40),
        };
        self.service.submit(
            wanted,
            Box::new(move |answer| {
                let (status, body) = match answer {
                    Ok(png) => (200, png.to_vec()),
                    Err(status) => (status.as_u16(), Vec::new()),
                };
                let _ = sender.send((tag, status, body));
            }),
        );
    }

    /// The answer already given, if any (for "answered at once").
    fn now(&self) -> Option<(String, u16)> {
        self.answers
            .try_recv()
            .ok()
            .map(|(tag, status, _)| (tag, status))
    }

    fn next(&self) -> (String, u16) {
        let (tag, status, _) = self.answers.recv_timeout(PATIENCE).expect("an answer");
        (tag, status)
    }

    fn started(&self) -> String {
        self.started.recv_timeout(PATIENCE).expect("an extraction")
    }

    fn abandoned(&self) -> usize {
        self.service.shared.lock().abandoned.len()
    }
}

const ROOMY: Limits = Limits {
    time_limit: Duration::from_secs(30),
    queue: 64,
    cache: 512,
    failed: 512,
    abandoned: 4,
};

#[test]
fn icons_are_cached_and_failures_remembered() {
    let harness = Harness::new(ROOMY);
    harness.ask("first", "C:\\a.exe");
    assert_eq!(harness.next(), ("first".into(), 200));
    harness.ask("again", "C:\\a.exe");
    assert_eq!(harness.now(), Some(("again".into(), 200)));
    // Another file of a type already seen.
    harness.ask("txt", "C:\\one.txt");
    assert_eq!(harness.next(), ("txt".into(), 200));
    harness.ask("other txt", "D:\\two.TXT");
    let (_, status, body) = harness.answers.try_recv().unwrap();
    assert_eq!((status, body), (200, b"C:\\one.txt".to_vec()));

    harness.ask("bad", "C:\\bad.exe");
    assert_eq!(harness.next(), ("bad".into(), 404));
    harness.ask("bad again", "C:\\bad.exe");
    assert_eq!(harness.now(), Some(("bad again".into(), 404)));
    assert_eq!(harness.calls.load(Ordering::SeqCst), 3);
}

#[test]
fn a_folder_does_not_give_its_extension_an_icon() {
    let harness = Harness::new(ROOMY);
    harness.ask("folder", "C:\\folder.d");
    assert_eq!(harness.next(), ("folder".into(), 200));
    // Extracted anew, not answered with the folder's icon.
    harness.ask("file", "C:\\file.d");
    let (_, status, body) = harness.answers.recv_timeout(PATIENCE).unwrap();
    assert_eq!((status, body), (200, b"C:\\file.d".to_vec()));
}

#[test]
fn the_queue_is_deduplicated_and_newest_first() {
    let harness = Harness::new(ROOMY);
    harness.ask("slow", "C:\\slow.exe");
    assert_eq!(harness.started(), "C:\\slow.exe");
    harness.ask("a", "C:\\a.exe");
    harness.ask("b", "C:\\b.exe");
    harness.ask("c", "C:\\c.exe");
    // Asked again: one extraction, and to the front.
    harness.ask("a2", "C:\\a.exe");
    // Asked while running: attaches to it.
    harness.ask("slow2", "C:\\slow.exe");
    assert_eq!(harness.now(), None);
    harness.gate.open();
    let order: Vec<String> = (0..3).map(|_| harness.started()).collect();
    assert_eq!(order, ["C:\\a.exe", "C:\\c.exe", "C:\\b.exe"]);
    let mut answered: Vec<(String, u16)> = (0..6).map(|_| harness.next()).collect();
    answered.sort();
    let expected: Vec<(String, u16)> = ["a", "a2", "b", "c", "slow", "slow2"]
        .iter()
        .map(|tag| (tag.to_string(), 200))
        .collect();
    assert_eq!(answered, expected);
    assert_eq!(harness.calls.load(Ordering::SeqCst), 4);
}

#[test]
fn a_full_queue_drops_its_oldest_request() {
    let harness = Harness::new(Limits { queue: 2, ..ROOMY });
    harness.ask("slow", "C:\\slow.exe");
    assert_eq!(harness.started(), "C:\\slow.exe");
    harness.ask("a", "C:\\a.exe");
    harness.ask("b", "C:\\b.exe");
    assert_eq!(harness.now(), None);
    harness.ask("c", "C:\\c.exe");
    assert_eq!(harness.now(), Some(("a".into(), 503)));
    harness.gate.open();
    assert_eq!(harness.started(), "C:\\c.exe");
    assert_eq!(harness.started(), "C:\\b.exe");
    let mut answered: Vec<(String, u16)> = (0..3).map(|_| harness.next()).collect();
    answered.sort();
    assert_eq!(
        answered,
        [("b".into(), 200), ("c".into(), 200), ("slow".into(), 200)]
    );
}

#[test]
fn a_slow_extraction_is_given_up_and_not_retried() {
    let harness = Harness::new(Limits {
        time_limit: Duration::from_millis(200),
        ..ROOMY
    });
    harness.ask("slow", "C:\\slow.exe");
    assert_eq!(harness.started(), "C:\\slow.exe");
    harness.ask("next", "C:\\next.exe");
    // The slow one times out; a fresh worker serves the next one.
    assert_eq!(harness.next(), ("slow".into(), 504));
    assert_eq!(harness.next(), ("next".into(), 200));
    assert_eq!(harness.abandoned(), 1);
    harness.ask("slow again", "C:\\slow.exe");
    assert_eq!(harness.now(), Some(("slow again".into(), 404)));
    // The stuck worker returns, discards its result and exits.
    harness.gate.open();
    let deadline = Instant::now() + PATIENCE;
    while harness.abandoned() > 0 {
        assert!(
            Instant::now() < deadline,
            "the abandoned worker did not exit"
        );
        thread::sleep(Duration::from_millis(5));
    }
    harness.ask("still failed", "C:\\slow.exe");
    assert_eq!(harness.now(), Some(("still failed".into(), 404)));
    assert_eq!(harness.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn at_the_cap_of_abandoned_workers_requests_are_refused_until_one_returns() {
    let harness = Harness::new(Limits {
        time_limit: Duration::from_millis(200),
        abandoned: 1,
        ..ROOMY
    });
    harness.ask("slow", "C:\\slow.exe");
    assert_eq!(harness.started(), "C:\\slow.exe");
    harness.ask("queued", "C:\\queued.exe");
    let mut answered = vec![harness.next(), harness.next()];
    answered.sort();
    assert_eq!(answered, [("queued".into(), 503), ("slow".into(), 504)]);
    harness.ask("refused", "C:\\other.exe");
    assert_eq!(harness.now(), Some(("refused".into(), 503)));
    // The stuck extraction returns: icons work again.
    harness.gate.open();
    let deadline = Instant::now() + PATIENCE;
    while harness.abandoned() > 0 {
        assert!(
            Instant::now() < deadline,
            "the abandoned worker did not exit"
        );
        thread::sleep(Duration::from_millis(5));
    }
    harness.ask("served", "C:\\other.exe");
    assert_eq!(harness.next(), ("served".into(), 200));
    // Refused requests were not remembered as failures: the queued one
    // can be served now.
    harness.ask("queued again", "C:\\queued.exe");
    assert_eq!(harness.next(), ("queued again".into(), 200));
}

#[test]
fn stopping_answers_what_is_waiting() {
    let harness = Harness::new(ROOMY);
    harness.ask("slow", "C:\\slow.exe");
    assert_eq!(harness.started(), "C:\\slow.exe");
    harness.ask("queued", "C:\\queued.exe");
    let Harness {
        service,
        gate,
        answers,
        ..
    } = harness;
    drop(service);
    gate.open();
    let mut answered: Vec<(String, u16)> = (0..2)
        .map(|_| {
            let (tag, status, _) = answers.recv_timeout(PATIENCE).unwrap();
            (tag, status)
        })
        .collect();
    answered.sort();
    assert_eq!(answered, [("queued".into(), 503), ("slow".into(), 200)]);
}

#[test]
fn the_shell_gives_notepad_its_icon() {
    let notepad = "C:\\Windows\\System32\\notepad.exe";
    if !Path::new(notepad).exists() {
        return;
    }
    let png = thread::spawn(move || {
        let _apartment = Apartment::enter().unwrap();
        shell_icon_png(notepad, 40)
    })
    .join()
    .unwrap()
    .unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let mut reader = png::Decoder::new(std::io::Cursor::new(&png))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((frame.width, frame.height), (40, 40));
    assert_eq!(frame.color_type, png::ColorType::Rgba);
    let (pixels, _) = pixels[..frame.buffer_size()].as_chunks::<4>();
    assert!(pixels.iter().any(|pixel| pixel[3] > 0));
}
