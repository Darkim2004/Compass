use super::*;
use crate::linux::client::exchange;
use crate::linux::endpoint::Endpoint;
use crate::linux::test_support::TestAddress;
use crate::state::State;
use crate::test_support::{entry, TestServer};
use crate::{Reply, Request};
use nix::unistd::{setfsgid, setfsuid, Gid, Uid};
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
    answer(client, shared, scan_tx, patience)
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
fn root_and_the_hosts_own_account_may_rebuild() {
    assert!(may_rebuild(0, 0));
    assert!(may_rebuild(0, 1000));
    assert!(may_rebuild(1000, 1000));
    assert!(!may_rebuild(1000, 0));
    assert!(!may_rebuild(1001, 1000));
}

#[test]
fn a_missing_group_is_named_with_the_way_to_create_it() {
    let error = group_named("compass-no-such-group").unwrap_err();
    let text = error.to_string();
    assert!(
        text.contains("groupadd --system compass-no-such-group"),
        "{text}"
    );
}

#[test]
#[ignore = "requires root; run it in a throwaway container"]
fn as_root_only_the_group_is_admitted() {
    const MEMBERS: u32 = 45678;
    const OUTSIDER: u32 = 65534;
    assert!(geteuid().is_root(), "run this test as root");

    let address = TestAddress::new();
    let path = address.path();
    fs::set_permissions(path.parent().unwrap(), Permissions::from_mode(0o755)).unwrap();
    let listener = Listener::claim(&path, Access::Group(MEMBERS)).unwrap();
    assert_eq!(mode(&path), 0o660);
    let server = TestServer::serving(address, listener, Vec::new());

    let ask_with_group = |group: u32| {
        let endpoint = Endpoint {
            path: path.clone(),
            is_service: true,
        };
        let client = thread::spawn(move || {
            setfsgid(Gid::from_raw(group));
            setfsuid(Uid::from_raw(OUTSIDER));
            let limit = Limit::total(Duration::from_secs(5));
            exchange(&[endpoint], &Request::Status, limit)
        });
        client.join().unwrap()
    };
    let refused = format!("{:#}", ask_with_group(OUTSIDER).unwrap_err());
    assert!(refused.contains("usermod -aG compass"), "{refused}");
    assert!(matches!(ask_with_group(MEMBERS), Ok(Reply::Status(_))));
    assert_answers(&server);
    server.stop();
}
