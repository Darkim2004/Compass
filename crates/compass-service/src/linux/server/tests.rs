use super::*;
use crate::linux::stream::TimedSocket;
use crate::linux::test_support::TestAddress;
use crate::state::State;
use crate::test_support::{entry, TestServer};
use crate::units::Unit;
use crate::{Reply, Request};
use compass_core::{Entry, SearchRequest};
use std::io::Read;
use std::sync::{mpsc, Barrier, RwLock};
use std::time::Instant;

fn claim(address: &TestAddress) -> Result<Listener> {
    Listener::claim(&address.path(), Access::Owner)
}

fn refusal(address: &TestAddress) -> String {
    let error = claim(address).err().expect("the socket is refused");
    format!("{error:#}")
}

fn assert_answers(server: &TestServer) {
    let reply = server.request(Request::Status).unwrap();
    assert!(matches!(reply, Reply::Status(_)), "{reply:?}");
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn a_stale_socket_does_not_stop_a_host() {
    let address = TestAddress::new();
    address.leave_stale();
    let listener = claim(&address).unwrap();
    let server = TestServer::serving(address, listener, Vec::new());
    assert_answers(&server);
    server.stop();
}

#[test]
fn a_second_host_is_refused_and_the_first_still_answers() {
    let server = TestServer::start(Vec::new());
    let refused = refusal(&server.address);
    assert!(refused.contains("already serving"), "{refused}");
    assert_answers(&server);
    server.stop();
}

#[test]
fn the_account_of_the_host_may_have_it_rebuild() {
    let server = TestServer::start(Vec::new());
    let reply = server.request(Request::Rebuild).unwrap();
    assert!(matches!(reply, Reply::Ack), "{reply:?}");
    server.stop();
}

#[test]
fn of_several_hosts_claiming_one_stale_socket_exactly_one_wins() {
    let address = TestAddress::new();
    address.leave_stale();
    let together = Barrier::new(8);
    let claims: Vec<_> = thread::scope(|scope| {
        let hosts: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    together.wait();
                    claim(&address)
                })
            })
            .collect();
        hosts.into_iter().map(|host| host.join().unwrap()).collect()
    });
    let mut winners: Vec<_> = claims.into_iter().flatten().collect();
    assert_eq!(winners.len(), 1);
    let server = TestServer::serving(address, winners.remove(0), Vec::new());
    assert_answers(&server);
    server.stop();
}

#[test]
fn only_the_owner_may_open_the_socket_and_its_lock() {
    let address = TestAddress::new();
    let _listener = claim(&address).unwrap();
    let mut lock = address.path().into_os_string();
    lock.push(".lock");
    assert_eq!(mode(&address.path()), 0o600);
    assert_eq!(mode(Path::new(&lock)), 0o600);
}

#[test]
fn a_file_that_is_not_a_socket_is_refused_and_kept() {
    let address = TestAddress::new();
    let path = address.path();
    fs::write(&path, "kept").unwrap();
    let refused = refusal(&address);
    assert!(refused.contains("not a socket"), "{refused}");
    assert!(refused.contains(path.to_str().unwrap()), "{refused}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "kept");
}

#[test]
fn a_socket_another_program_listens_on_is_refused_and_still_answers() {
    let address = TestAddress::new();
    let program = UnixListener::bind(address.path()).unwrap();
    let refused = refusal(&address);
    assert!(refused.contains("another program"), "{refused}");
    let _probe = program.accept().unwrap();
    let _client = UnixStream::connect(address.path()).unwrap();
    program.accept().unwrap();
}

#[test]
fn a_stop_is_prompt_even_when_the_socket_file_is_gone() {
    let server = TestServer::start(Vec::new());
    fs::remove_file(server.address.path()).unwrap();
    let started = Instant::now();
    server.stop();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
}

#[test]
fn a_host_whose_folder_was_made_again_leaves_the_next_hosts_socket_alone() {
    let first = TestServer::start(Vec::new());
    let address = first.address.clone();
    let path = address.path();
    let folder = path.parent().unwrap();
    fs::remove_dir_all(folder).unwrap();
    fs::create_dir(folder).unwrap();
    let listener = claim(&address).unwrap();
    let next = TestServer::serving(address, listener, Vec::new());
    first.stop();
    assert_answers(&next);
    next.stop();
}

fn answer_within(client: UnixStream, patience: Duration) -> Result<()> {
    let entries = (0..20_000)
        .map(|i| entry(&format!("/{}/{i}", "long".repeat(20))))
        .collect();
    let (scan_tx, _scan_rx) = mpsc::channel();
    let shared = Arc::new(RwLock::new(State::new(entries)));
    answer(client, None, shared, scan_tx, Access::Owner, patience)
}

fn assert_dropped_in_time(outcome: Result<()>, started: Instant) {
    let elapsed = started.elapsed();
    let error = format!("{:#}", outcome.unwrap_err());
    assert!(error.contains("in time"), "{error}");
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
}

#[test]
fn a_client_that_sends_nothing_is_dropped() {
    let (host, mut client) = UnixStream::pair().unwrap();
    let started = Instant::now();
    let outcome = answer_within(host, Duration::from_millis(200));
    assert_dropped_in_time(outcome, started);
    assert_eq!(client.read(&mut [0; 1]).unwrap(), 0);
}

#[test]
fn a_client_that_does_not_read_its_reply_is_dropped() {
    let (host, mut client) = UnixStream::pair().unwrap();
    let everything = Request::Search(Box::default());
    crate::protocol::write_request(&mut client, &everything).unwrap();
    let started = Instant::now();
    let outcome = answer_within(host, Duration::from_millis(200));
    assert_dropped_in_time(outcome, started);
}

#[test]
fn root_may_rebuild_and_the_hosts_own_account_only_in_the_foreground() {
    const HOST: u32 = 1000;
    assert!(may_rebuild(0, Access::Owner, HOST));
    assert!(may_rebuild(HOST, Access::Owner, HOST));
    assert!(!may_rebuild(1001, Access::Owner, HOST));
    assert!(may_rebuild(0, Access::Everyone, HOST));
    assert!(!may_rebuild(HOST, Access::Everyone, HOST));
    assert!(!may_rebuild(1001, Access::Everyone, HOST));
}

#[test]
fn every_account_may_open_the_services_socket() {
    let address = TestAddress::new();
    let _listener = Listener::claim(&address.path(), Access::Everyone).unwrap();
    assert_eq!(mode(&address.path()), 0o666);
}

#[test]
fn root_and_the_group_of_the_service_see_every_name() {
    const GROUP: u32 = 990;
    let account = |user, groups: &[u32]| Account {
        user,
        groups: groups.to_vec(),
    };
    assert!(sees_all(&account(0, &[0]), GROUP));
    assert!(sees_all(&account(1000, &[1000, GROUP]), GROUP));
    assert!(!sees_all(&account(1000, &[1000, 27]), GROUP));
}

#[test]
fn a_full_room_turns_guests_away_until_one_leaves() {
    let room = Room::default();
    let mut places: Vec<Place> = (0..MOST_GUESTS).map(|_| room.place().unwrap()).collect();
    assert!(room.place().is_none() && room.place().is_none());
    places.pop();
    let place = room.place();
    assert!(place.is_some() && room.place().is_none());
    drop((place, places));
    assert_eq!(room.0.load(Ordering::SeqCst), 0);
}

#[test]
fn a_guest_is_answered_with_what_it_could_open_and_leaves_its_place() {
    let folder = |path: &str, mode| Entry {
        is_dir: true,
        name: path.rsplit('/').next().unwrap().into(),
        access: compass_core::Access::of_folder(1002, 1002, mode, None),
        ..entry(path)
    };
    let entries = vec![
        folder("/", 0o755),
        folder("/closed", 0o700),
        entry("/closed/report.txt"),
        folder("/open", 0o755),
        entry("/open/report.txt"),
    ];
    let mut state = State::new(entries);
    state.set_units(vec![Unit {
        key: "/".into(),
        volume: "/".into(),
        roots: vec!["/".into()],
    }]);
    let shared = Arc::new(RwLock::new(state));
    let room = Room::default();
    let guest = Guest {
        account: Account {
            user: 54_321,
            groups: vec![54_321],
        },
        _place: room.place().unwrap(),
    };
    let (host, client) = UnixStream::pair().unwrap();
    let (scan_tx, _scan_rx) = mpsc::channel();
    let patience = Duration::from_secs(5);
    let served = thread::spawn(move || {
        answer(
            host,
            Some(guest),
            shared,
            scan_tx,
            Access::Everyone,
            patience,
        )
    });
    let request = Request::Search(Box::new(SearchRequest {
        query: Some("report".into()),
        ..SearchRequest::default()
    }));
    let limit = Limit::total(patience);
    let mut client = TimedSocket::new(client, limit);
    let Reply::Search(found) = crate::exchange::converse(&mut client, &request, limit).unwrap()
    else {
        panic!("expected results");
    };
    let paths: Vec<&str> = found.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["/open/report.txt"]);
    served.join().unwrap().unwrap();
    assert_eq!(room.0.load(Ordering::SeqCst), 0);
}
