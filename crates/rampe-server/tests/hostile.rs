//! The launcher's side against a server that lies, breaks off or never ends. Between the two is a
//! relay that changes what the honest server answers.

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Machine, id, noise};
use rampe_core::ahead::{Care, Margin};
use rampe_core::link::ServerUrl;
use rampe_core::linked::Linked;
use rampe_core::model::Target;
use rampe_core::release::Release;
use rampe_core::server::{BuildServer, Patience};
use rampe_core::source::TrustedSource;
use rampe_core::store::{ReleaseRef, State, Store};
use rampe_core::sync::{self, Bounds, Follow, Synced};
use rampe_core::{Error, Kind};

/// What a relay does with a request (its head) once it has the honest answer.
type Lie = Box<dyn Fn(&str, Vec<u8>, &mut TcpStream) + Send + Sync>;

struct Relay {
    address: SocketAddr,
    /// The head of every request.
    asked: Arc<Mutex<Vec<String>>>,
}

impl Relay {
    fn new(honest: SocketAddr, lie: Lie) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (lie, heads) = (Arc::new(lie), asked.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (lie, heads) = (lie.clone(), heads.clone());
                std::thread::spawn(move || {
                    let mut stream = stream.unwrap();
                    let mut head = Vec::new();
                    let mut byte = [0];
                    while !head.ends_with(b"\r\n\r\n") {
                        if stream.read(&mut byte).unwrap_or(0) == 0 {
                            return;
                        }
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8(head).unwrap();
                    heads.lock().unwrap().push(head.clone());
                    let request = head.replacen("\r\n", "\r\nConnection: close\r\n", 1);
                    let answer = honest_answer(honest, &request);
                    lie(&head, answer, &mut stream);
                });
            }
        });
        Relay { address, asked }
    }

    fn asked_for(&self, path: &str) -> Vec<String> {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .filter(|head| head.contains(path))
            .cloned()
            .collect()
    }
}

fn honest_answer(honest: SocketAddr, request: &str) -> Vec<u8> {
    let lines = request.split("\r\n").map(|line| match line {
        host if host.to_lowercase().starts_with("host:") => format!("Host: {honest}"),
        other => other.to_owned(),
    });
    let request = lines.collect::<Vec<_>>().join("\r\n");
    let mut server = TcpStream::connect(honest).unwrap();
    server.write_all(request.as_bytes()).unwrap();
    let mut answer = Vec::new();
    server.read_to_end(&mut answer).unwrap();
    answer
}

/// Passes on everything but the answers for paths with `what` in them. Those get another body, and
/// a length that fits it.
fn changed(what: &'static str, change: impl Fn(&mut Vec<u8>) + Send + Sync + 'static) -> Lie {
    Box::new(move |head, answer, stream| {
        let mut answer = answer;
        if head.contains(what) {
            let split = common::split(&answer);
            let mut body = split.body;
            change(&mut body);
            let lines = split.head.lines().filter(|l| !l.starts_with("content-"));
            answer = lines
                .map(|l| format!("{l}\r\n"))
                .collect::<String>()
                .into_bytes();
            answer.extend(format!("content-length: {}\r\n\r\n", body.len()).bytes());
            answer.extend(body);
        }
        let _ = stream.write_all(&answer);
    })
}

fn answered(what: &'static str, with: impl Fn(&mut TcpStream) + Send + Sync + 'static) -> Lie {
    Box::new(move |head, answer, stream| match head.contains(what) {
        true => with(stream),
        false => drop(stream.write_all(&answer)),
    })
}

struct Launcher {
    _dir: tempfile::TempDir,
    store: Store,
}

impl Launcher {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("launcher")).unwrap();
        Launcher { _dir: dir, store }
    }

    /// One that trusts `machine`, wherever that is reached.
    fn trusting(machine: &Machine, address: SocketAddr) -> Self {
        let launcher = Self::new();
        launcher.add(&machine.linked("lab", address));
        launcher
    }

    fn add(&self, linked: &Linked) {
        self.store.add_source(linked).unwrap();
    }

    fn files(&self, dir: &str) -> usize {
        fs::read_dir(self.store.root().join(dir)).unwrap().count()
    }
}

/// A launcher that syncs from `machine` through a relay.
fn synced(machine: &Machine, lie: Lie) -> (Launcher, Result<Synced, Error>) {
    let relay = Relay::new(machine.serve_openly(), lie);
    let launcher = Launcher::new();
    let linked = machine.linked("lab", relay.address);
    launcher.add(&linked);
    let result = sync::sync(&launcher.store, &linked);
    (launcher, result)
}

#[track_caller]
fn refuses(machine: &Machine, lie: Lie, reason: &str) {
    let (launcher, result) = synced(machine, lie);
    let synced = result.unwrap();
    assert!(synced.new.is_empty());
    assert!(
        synced.refused[0].reason.contains(reason),
        "{}",
        synced.refused[0].reason
    );
    assert!(launcher.store.release_refs().unwrap().is_empty());
}

#[test]
fn records_that_do_not_hold_are_never_kept() {
    let machine = Machine::new();
    machine.publish("demo", "First", b"data");
    refuses(
        &machine,
        changed("release.json", |body| {
            let text = String::from_utf8(body.clone()).unwrap();
            *body = text.replace("First", "Other").into_bytes();
        }),
        "changed after signing",
    );
    refuses(
        &machine,
        changed("release.json", |body| body.truncate(100)),
        "changed after signing",
    );
    refuses(
        &machine,
        changed("release.sig", Vec::clear),
        "can't be read",
    );
    refuses(
        &machine,
        changed("release.sig", |body| body.resize(5000, b' ')),
        "larger than",
    );
    refuses(
        &machine,
        changed("release.json", |body| body.resize(2 << 20, b' ')),
        "larger than",
    );
}

#[test]
fn a_key_trusted_for_another_source_does_not_help() {
    let [ours, theirs] = [Machine::new(), Machine::new()];
    ours.publish("demo", "Ours", b"data");
    theirs.publish("demo", "Theirs", b"data");
    let launcher = Launcher::new();
    let address = theirs.serve_openly();
    launcher.add(&theirs.linked("theirs", address));
    // The server at our source's address offers what the other one signed, and that is genuine.
    let ours = ours.linked("ours", address);
    launcher.add(&ours);
    let synced = sync::sync(&launcher.store, &ours).unwrap();
    assert!(synced.new.is_empty());
    assert!(
        synced.refused[0]
            .reason
            .contains("not trusted for the source `ours`")
    );
    assert!(launcher.store.release_refs().unwrap().is_empty());
}

#[test]
fn a_genuine_release_under_another_name_is_refused() {
    let machine = Machine::new();
    let old = machine
        .publish("demo", "Old and broken", b"old")
        .record()
        .release
        .clone();
    let new = machine
        .publish("demo", "New", b"new")
        .record()
        .release
        .clone();
    let other = machine
        .publish("other", "Another app", b"other")
        .record()
        .release
        .clone();
    let honest = machine.serve_openly();
    // Whatever is asked for, the answer is the old release.
    let relay = Relay::new(
        honest,
        Box::new(move |head, answer, stream| {
            let file = head.split(' ').nth(1).unwrap().rsplit('/').next().unwrap();
            let answer = match file {
                "release.json" | "release.sig" => {
                    let path = format!("/v1/releases/demo/{old}/{file}");
                    let request =
                        format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
                    honest_answer(honest, &request)
                }
                _ => answer,
            };
            let _ = stream.write_all(&answer);
        }),
    );
    let launcher = Launcher::new();
    let linked = machine.linked("lab", relay.address);
    launcher.add(&linked);
    let synced = sync::sync(&launcher.store, &linked).unwrap();
    assert_eq!(synced.new.len(), 1);
    let refused: BTreeSet<_> = synced.refused.iter().map(|r| &r.release).collect();
    assert_eq!(refused, BTreeSet::from([&new, &other]));
    assert!(
        synced
            .refused
            .iter()
            .all(|r| r.reason.contains("signed as demo/"))
    );
    assert_eq!(launcher.store.release_refs().unwrap().len(), 1);
}

#[test]
fn redirects_are_not_followed() {
    let machine = Machine::new();
    machine.publish("demo", "First", b"data");
    let honest = machine.serve_openly();
    let elsewhere = Relay::new(honest, changed("nothing", |_| {}));
    let location = format!("http://{}/v1/releases", elsewhere.address);
    let (_, result) = synced(
        &machine,
        answered("/v1/releases ", move |stream| {
            let answer =
                format!("HTTP/1.1 307 X\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n");
            stream.write_all(answer.as_bytes()).unwrap();
        }),
    );
    let error = result.unwrap_err();
    assert_eq!(error.kind, Kind::Unreachable);
    assert!(error.message.contains("redirects"), "{error}");
    assert!(elsewhere.asked.lock().unwrap().is_empty());
}

fn endless(stream: &mut TcpStream) {
    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
    while stream.write_all(&[b' '; 4096]).is_ok() {}
}

#[test]
fn endless_and_unusable_lists_end() {
    let machine = Machine::new();
    let (_, result) = synced(&machine, answered("/v1/releases", endless));
    assert_eq!(result.unwrap_err().kind, Kind::Refused);
    for list in [
        "",
        "[]",
        "{\"token\":\"a\",\"releases\":[{\"app\":\"..\",\"release\":\"x\"}],\"payloads\":[]}",
    ] {
        let lie = changed("/v1/releases", |body| *body = list.as_bytes().to_vec());
        let (_, result) = synced(&machine, lie);
        assert_eq!(result.unwrap_err().kind, Kind::Unreachable, "{list}");
    }
    // Nobody there at all.
    let gone = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let launcher = Launcher::trusting(&machine, gone);
    let error = sync::sync(&launcher.store, &machine.linked("lab", gone)).unwrap_err();
    assert_eq!(error.kind, Kind::Unreachable);
}

const HURRY: Patience = Patience {
    answer: Duration::from_millis(700),
    silence: Duration::from_millis(700),
    download: Duration::from_millis(1500),
};

fn hurried(machine: &Machine, address: SocketAddr) -> TrustedSource {
    let url: ServerUrl = format!("http://{address}").parse().unwrap();
    let keys = vec![machine.store.public_key().unwrap()];
    TrustedSource::new(id("lab"), keys, BuildServer::with_patience(url, HURRY))
}

#[test]
fn a_trickle_does_not_hold_the_launcher() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let honest = machine.serve_openly();
    let trickle = |stream: &mut TcpStream| {
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n");
        while stream.write_all(b" ").is_ok() {
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let relay = Relay::new(honest, answered("release.json", trickle));
    let start = Instant::now();
    let source = hurried(&machine, relay.address);
    let error = source
        .release(&id("demo"), &release.record().release)
        .unwrap_err();
    assert_eq!(error.kind, Kind::Unreachable);
    // Every byte came in time, the whole didn't.
    assert!(start.elapsed() < Duration::from_secs(5));

    let silent = |stream: &mut TcpStream| {
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\n\r\nx");
        std::thread::sleep(Duration::from_secs(60));
    };
    let relay = Relay::new(honest, answered("/v1/blobs/", silent));
    let source = hurried(&machine, relay.address);
    let launcher = Launcher::trusting(&machine, honest);
    let error = download(&launcher, &source, &release_of(&source, &release)).unwrap_err();
    assert_eq!(error.kind, Kind::Unreachable);
    assert!(start.elapsed() < Duration::from_secs(10));

    // A download that always goes on, but far too slowly.
    let slow = |stream: &mut TcpStream| {
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
        for _ in 0..400 {
            if stream.write_all(b"x").is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let large = machine.publish("demo", "Large", &noise(1, 10_000));
    let relay = Relay::new(honest, answered("/v1/blobs/", slow));
    let source = hurried(&machine, relay.address);
    let start = Instant::now();
    let error = download(&launcher, &source, &release_of(&source, &large)).unwrap_err();
    assert_eq!(error.kind, Kind::Unreachable);
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_sync_ends_whatever_the_server_does() {
    let machine = Machine::new();
    let nothing = |stream: &mut TcpStream| {
        let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\n\r\n");
    };
    // Asked directly, because a sync that takes this for an answer never comes back.
    let relay = Relay::new(machine.serve_openly(), answered("/v1/releases", nothing));
    let server = machine.linked("lab", relay.address).server();
    let error = server.offer(None).unwrap_err();
    assert_eq!(error.kind, Kind::Unreachable);
    assert!(error.message.contains("nothing changed"), "{error}");
    let (_, result) = synced(&machine, answered("/v1/releases", nothing));
    assert_eq!(result.unwrap_err().kind, Kind::Unreachable);

    // Every sync asks for a part, and the next one goes on from there.
    for title in ["1", "2", "3", "4", "5"] {
        machine.publish("demo", title, b"data");
    }
    let relay = Relay::new(machine.serve_openly(), changed("nothing", |_| {}));
    let launcher = Launcher::new();
    let linked = machine.linked("lab", relay.address);
    launcher.add(&linked);
    let sync = |bounds| Follow::with_bounds(linked.clone(), bounds).next(&launcher.store);
    let known = || launcher.store.release_refs().unwrap().len();
    let bounds = Bounds {
        releases: 2,
        ..Bounds::default()
    };
    for expected in [2, 4] {
        assert_eq!(sync(bounds).unwrap_err().kind, Kind::Unreachable);
        assert_eq!(known(), expected);
    }
    assert_eq!(relay.asked_for("release.json").len(), 4);
    let no_time = Bounds {
        time: Duration::ZERO,
        ..Bounds::default()
    };
    let error = sync(no_time).unwrap_err();
    assert!(error.message.contains("sync again"), "{error}");
    assert_eq!(known(), 4);
    assert_eq!(sync(bounds).unwrap().new.len(), 1);
    // Nothing is new, so nothing takes time.
    sync(no_time).unwrap();
}

#[test]
fn a_server_under_an_unknown_name_says_what_to_do() {
    let machine = Machine::new();
    let named = |stream: &mut TcpStream| {
        let _ = stream.write_all(b"HTTP/1.1 421 X\r\nContent-Length: 0\r\n\r\n");
    };
    let (_, result) = synced(&machine, answered("/v1/releases", named));
    let error = result.unwrap_err();
    assert!(error.message.contains("--public-url"), "{error}");
}

/// The release as this source offers it.
fn release_of(source: &TrustedSource, release: &Release) -> Release {
    source
        .release(&id("demo"), &release.record().release)
        .unwrap()
}

fn download(launcher: &Launcher, source: &TrustedSource, release: &Release) -> Result<(), Error> {
    launcher
        .store
        .download(source, release, &Target::current(), &mut |_| {
            ControlFlow::Continue(())
        })
}

#[test]
fn payloads_that_differ_are_never_used() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", &noise(1, 300_000));
    let honest = machine.serve_openly();
    let endless_file: Lie = answered("/v1/blobs/", endless);
    // Says the right length first, so only the hash can tell.
    let cases: [(Lie, &str); 5] = [
        (
            changed("/v1/blobs/", |body| body[150_000] ^= 1),
            "SHA-256 differs",
        ),
        (
            changed("/v1/blobs/", |body| body.truncate(1000)),
            "another size",
        ),
        (changed("/v1/blobs/", |body| body.push(0)), "another size"),
        (endless_file, "larger than"),
        (
            answered("/v1/blobs/", |stream| {
                stream.write_all(b"HTTP/1.1 200 OK\r\n\r\nshort").unwrap();
            }),
            "ends after 5 of",
        ),
    ];
    for (lie, reason) in cases {
        let relay = Relay::new(honest, lie);
        let source = machine.linked("lab", relay.address).online();
        let launcher = Launcher::trusting(&machine, relay.address);
        let release = release_of(&source, &release);
        let error = download(&launcher, &source, &release).unwrap_err();
        assert_eq!(error.kind, Kind::Refused);
        assert!(error.message.contains(reason), "{error}");
        let prepared = launcher
            .store
            .prepare(&source, &release, &Target::current());
        assert_eq!(prepared.err().unwrap().kind, Kind::Refused);
        for dir in ["blobs", "partial", "builds", "tmp"] {
            assert_eq!(launcher.files(dir), 0, "{dir} after {reason}");
        }
    }
}

/// Sends the honest answer up to `bytes` and then breaks the connection.
fn broken_off(bytes: usize) -> Lie {
    Box::new(move |head, answer, stream| {
        let end = match head.contains("/v1/blobs/") {
            true => bytes.min(answer.len()),
            false => answer.len(),
        };
        let _ = stream.write_all(&answer[..end]);
    })
}

fn only_file(dir: &Path) -> std::path::PathBuf {
    fs::read_dir(dir).unwrap().next().unwrap().unwrap().path()
}

#[test]
fn a_download_goes_on_where_it_stopped() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", &noise(1, 900_000));
    let size = release.record().payloads[0].size;
    let honest = machine.serve_openly();
    let broken = Relay::new(honest, broken_off(400_000));
    let working = Relay::new(honest, changed("nothing", |_| {}));
    let launcher = Launcher::trusting(&machine, honest);
    let source = machine.linked("lab", broken.address).online();
    let release = release_of(&source, &release);
    let error = download(&launcher, &source, &release).unwrap_err();
    assert_eq!(error.kind, Kind::Unreachable);
    assert!(error.message.contains("Start it again"), "{error}");
    assert_eq!(
        launcher.store.state(&release, &Target::current()),
        State::Available
    );
    assert_eq!(launcher.files("blobs"), 0);

    let have = fs::metadata(only_file(&launcher.store.root().join("partial")))
        .unwrap()
        .len();
    assert!(have > 300_000 && have < 400_000, "{have}");
    let source = machine.linked("lab", working.address).online();
    let mut heard = Vec::new();
    let store = &launcher.store;
    store
        .download(&source, &release, &Target::current(), &mut |b| {
            heard.push(b);
            ControlFlow::Continue(())
        })
        .unwrap();
    let asked = working.asked_for("/v1/blobs/");
    assert_eq!(asked.len(), 1);
    assert!(
        asked[0]
            .to_lowercase()
            .contains(&format!("range: bytes={have}-\r\n")),
        "{}",
        asked[0]
    );
    assert!(heard[0] > have && heard.last() == Some(&size));
    assert_eq!(store.state(&release, &Target::current()), State::Ready);
    assert_eq!(launcher.files("partial"), 0);

    // Nothing is left to download now.
    download(&launcher, &source, &release).unwrap();
    assert_eq!(working.asked_for("/v1/blobs/").len(), 1);
}

#[test]
fn what_is_prepared_is_unpacked_and_nobodys_until_it_is_wanted() {
    let machine = Machine::new();
    let first = machine.publish("demo", "First", &noise(1, 300_000));
    let second = machine.publish("demo", "Second", &noise(2, 300_000));
    let address = machine.serve_openly();
    let launcher = Launcher::trusting(&machine, address);
    let store = &launcher.store;
    let source = machine.linked("lab", address).online();
    let target = Target::current();
    let care = Care {
        margin: Margin {
            bytes: 0,
            percent: 0,
        },
        ..Care::default()
    };
    let prepare = |release: &Release, go_on: bool| {
        let now = jiff::Timestamp::now();
        store.prepare_ahead(release, &target, &care, now, &mut |_| match go_on {
            true => ControlFlow::Continue(()),
            false => ControlFlow::Break(()),
        })
    };

    let first = release_of(&source, &first);
    let name = ReleaseRef::from(&first);
    // Also when it stops on the way: nobody wanted what is there of it.
    assert_eq!(prepare(&first, false).unwrap_err().kind, Kind::Unreachable);
    assert!(store.is_prepared(&name) && !store.is_unpacked(&first, &target));
    prepare(&first, true).unwrap();
    assert!(store.is_prepared(&name) && store.is_unpacked(&first, &target));
    store.prepare(&source, &first, &target).unwrap();
    assert!(!store.is_prepared(&name));

    // Somebody fetched this one, so only the rest is done for them. That can be stopped too.
    let second = release_of(&source, &second);
    let name = ReleaseRef::from(&second);
    download(&launcher, &source, &second).unwrap();
    assert!(!store.is_unpacked(&second, &target));
    let error = prepare(&second, false).unwrap_err();
    assert!(error.message.contains("unpacking"), "{error}");
    assert_eq!(store.state(&second, &target), State::Ready);
    assert!(!store.is_unpacked(&second, &target));
    prepare(&second, true).unwrap();
    assert!(store.is_unpacked(&second, &target) && !store.is_prepared(&name));
}

#[test]
fn a_damaged_first_half_is_downloaded_again() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", &noise(1, 900_000));
    let honest = machine.serve_openly();
    let relay = Relay::new(honest, changed("nothing", |_| {}));
    let source = machine.linked("lab", relay.address).online();
    let release = release_of(&source, &release);
    let payload = &release.record().payloads[0];
    let mut half = fs::read(machine.blob(&release)).unwrap();
    half.truncate(500_000);
    half[1234] ^= 1;
    for (left, requests) in [
        (half, 2),
        // Longer than it can be.
        (vec![0; payload.size as usize + 1], 1),
        // Complete, but the process ended before it was checked.
        (vec![0; payload.size as usize], 1),
        (fs::read(machine.blob(&release)).unwrap(), 0),
    ] {
        let launcher = Launcher::trusting(&machine, honest);
        let partial = launcher
            .store
            .root()
            .join("partial")
            .join(payload.sha256.as_str());
        fs::write(partial, left).unwrap();
        let before = relay.asked_for("/v1/blobs/").len();
        download(&launcher, &source, &release).unwrap();
        assert_eq!(relay.asked_for("/v1/blobs/").len() - before, requests);
        let file = fs::read(only_file(&launcher.store.root().join("blobs"))).unwrap();
        assert_eq!(file, fs::read(machine.blob(&release)).unwrap());
    }
}

#[test]
fn a_server_without_ranges_works_too() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", &noise(1, 300_000));
    let honest = machine.serve_openly();
    let relay = Relay::new(
        honest,
        Box::new(move |head, _, stream| {
            let head: String = head
                .lines()
                .filter(|l| !l.to_lowercase().starts_with("range"))
                .map(|l| format!("{l}\r\n"))
                .collect();
            let head = head.trim_end().to_owned() + "\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(&honest_answer(honest, &head));
        }),
    );
    let source = machine.linked("lab", relay.address).online();
    let release = release_of(&source, &release);
    let launcher = Launcher::trusting(&machine, honest);
    let payload = &release.record().payloads[0];
    let partial = launcher
        .store
        .root()
        .join("partial")
        .join(payload.sha256.as_str());
    fs::write(
        partial,
        &fs::read(machine.blob(&release)).unwrap()[..100_000],
    )
    .unwrap();
    download(&launcher, &source, &release).unwrap();
    assert_eq!(
        launcher.store.state(&release, &Target::current()),
        State::Ready
    );
}

#[test]
fn two_downloads_of_one_file_share_the_work() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", &noise(1, 3_000_000));
    let relay = Relay::new(machine.serve_openly(), changed("nothing", |_| {}));
    let source = || machine.linked("lab", relay.address).online();
    let release = release_of(&source(), &release);
    let launcher = Launcher::trusting(&machine, relay.address);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| download(&launcher, &source(), &release).unwrap());
        }
    });
    assert_eq!(relay.asked_for("/v1/blobs/").len(), 1);
}

#[test]
fn what_the_server_has_lost_or_removed_shows() {
    let machine = Machine::new();
    let [one, two] =
        [("One", b"1"), ("Two", b"2")].map(|(title, data)| machine.publish("demo", title, data));
    let launcher = Launcher::new();
    let linked = machine.linked("lab", machine.serve_openly());
    launcher.add(&linked);
    let here = Target::current();
    let store = &launcher.store;
    let states = || {
        sync::sync(store, &linked).unwrap();
        let listing = store.trusted(&id("lab")).unwrap().releases().unwrap();
        listing
            .releases
            .iter()
            .map(|r| store.state(r, &here))
            .collect::<Vec<_>>()
    };
    assert_eq!(states(), [State::Available, State::Available]);

    // Cleaned up on the server.
    fs::rename(machine.blob(&two), machine.dir.path().join("away")).unwrap();
    assert_eq!(states(), [State::Expired, State::Available]);
    let online = linked.online();
    let error = download(&launcher, &online, &release_of(&online, &two)).unwrap_err();
    assert_eq!(error.kind, Kind::Unavailable);
    fs::rename(machine.dir.path().join("away"), machine.blob(&two)).unwrap();
    assert_eq!(states(), [State::Available, State::Available]);

    // Removed on the server: what is here stays usable, the rest goes.
    download(&launcher, &online, &release_of(&online, &one)).unwrap();
    machine.store.remove(&(&one).into()).unwrap();
    machine.store.remove(&(&two).into()).unwrap();
    assert_eq!(states(), [State::Ready]);
    let one = store
        .trusted(&id("lab"))
        .unwrap()
        .releases()
        .unwrap()
        .releases
        .remove(0);
    let build = store
        .prepare(&store.trusted(&id("lab")).unwrap(), &one, &here)
        .unwrap();
    assert_eq!(fs::read(build.dir().join("data")).unwrap(), b"1");
}

#[test]
fn sources_are_added_and_forgotten_with_everything() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let launcher = Launcher::new();
    let store = &launcher.store;
    let linked = machine.linked("lab", machine.serve_openly());
    launcher.add(&linked);
    assert_eq!(store.add_source(&linked).unwrap_err().kind, Kind::Invalid);
    let local = Linked {
        name: id("local"),
        ..linked.clone()
    };
    assert_eq!(store.add_source(&local).unwrap_err().kind, Kind::Invalid);
    assert_eq!(store.sources().unwrap(), std::slice::from_ref(&linked));

    sync::sync(store, &linked).unwrap();
    let kept = store.release_refs().unwrap().remove(0);
    // Without the network it says what to do, and not that the files are gone.
    let offline = store.trusted(&id("lab")).unwrap();
    let error = store.prepare(
        &offline,
        &release_of(&offline, &release),
        &Target::current(),
    );
    assert!(error.err().unwrap().message.contains("rampe fetch"));

    store.set_pinned(&kept, true).unwrap();
    assert_eq!(
        store.remove_source(&id("lab")).unwrap_err().kind,
        Kind::Busy
    );
    assert_eq!(store.sources().unwrap().len(), 1);
    store.set_pinned(&kept, false).unwrap();
    store.remove_source(&id("lab")).unwrap();
    assert!(store.sources().unwrap().is_empty() && store.release_refs().unwrap().is_empty());
    // A sync that was under way when the source went brings nothing back.
    assert_eq!(sync::sync(store, &linked).unwrap_err().kind, Kind::NotFound);
    assert!(store.release_refs().unwrap().is_empty());
}

fn titles(store: &Store, source: &str) -> Vec<String> {
    let listing = store.trusted(&id(source)).unwrap().releases().unwrap();
    assert!(listing.refused.is_empty(), "{:?}", listing.refused);
    let titles = listing.releases.iter().map(|r| r.record().title.clone());
    titles.collect()
}

/// A question can be open for minutes. What it brings is about the server that was asked, and that
/// one may be called something else by then, or be gone.
#[test]
fn an_answer_for_an_old_name_changes_nothing() {
    for is_renamed in [true, false] {
        let [first, second] = [Machine::new(), Machine::new()];
        first.publish("demo", "First", b"first");
        second.publish("demo", "Second", b"second");
        let launcher = Launcher::new();
        let old = first.linked("lab", first.serve_openly());
        launcher.add(&old);
        let store = &launcher.store;
        let mut follow = Follow::new(old.clone());
        follow.next(store).unwrap();
        assert_eq!(titles(store, "lab"), ["First"]);

        let changed = Mutex::new(false);
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_secs(1));
                match is_renamed {
                    true => drop(store.rename_source(&id("lab"), &id("attic")).unwrap()),
                    false => store.remove_source(&id("lab")).unwrap(),
                }
                let new = second.linked("lab", second.serve_openly());
                launcher.add(&new);
                sync::sync(store, &new).unwrap();
                *changed.lock().unwrap() = true;
                first.publish("demo", "Third", b"third");
            });
            let result = follow.next(store);
            assert!(*changed.lock().unwrap(), "it was asked before that");
            result
        });
        let error = result.unwrap_err();
        assert_eq!(error.kind, Kind::NotFound, "{error}");
        assert!(!store.still_has(&old));
        assert_eq!(titles(store, "lab"), ["Second"]);
        // Nor does it start again.
        assert_eq!(follow.next(store).unwrap_err().kind, Kind::NotFound);
        assert_eq!(sync::sync(store, &old).unwrap_err().kind, Kind::NotFound);
        assert_eq!(titles(store, "lab"), ["Second"]);
        if is_renamed {
            sync::sync(store, &store.source(&id("attic")).unwrap()).unwrap();
            assert_eq!(titles(store, "attic"), ["Third", "First"]);
        }
    }
}

/// A repository can have had the name before, with the same key: one computer that serves its
/// releases and exports them has only one.
#[test]
fn a_release_from_a_repository_is_the_servers_once_that_offers_it() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let linked = machine.linked("lab", machine.serve_openly());
    let launcher = Launcher::new();
    launcher.add(&linked);
    sync::sync(&launcher.store, &linked).unwrap();
    let dir = launcher.store.root().join("releases/lab/demo");
    let origin = dir
        .join(release.record().release.as_str())
        .join("repository");
    assert!(!origin.exists());
    fs::write(&origin, "owner/apps\n").unwrap();
    let listing = launcher.store.trusted(&id("lab")).unwrap().releases();
    assert_eq!(listing.unwrap().refused.len(), 1);
    assert_eq!(sync::sync(&launcher.store, &linked).unwrap().new.len(), 1);
    assert!(!origin.exists());
    assert_eq!(titles(&launcher.store, "lab"), ["First"]);
}
