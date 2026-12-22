//! A server that cleans up by itself, and who may change how.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::{Answer, LOGIN, Machine, id, raw, send};
use rampe_core::Kind;
use rampe_core::cleanup::{Pace, Policy, Settings};
use rampe_core::model::Target;
use rampe_core::release::Release;
use rampe_core::server::{BuildServer, PolicyRequest};
use rampe_core::store::{ReleaseRef, State, Store};
use rampe_server::{Access, Config, Server};
use serde_json::{Value, json};

const ROUTE: &str = "/v1/storage/policy";
const GOOD: &str = r#"{"keep_newest": 2, "keep_days": 3, "max_total_mb": 4000, "automatic": true}"#;

fn post(address: SocketAddr, path: &str, headers: &[&str], body: &[u8]) -> Answer {
    let length = format!("Content-Length: {}", body.len());
    let mut request = format!("POST {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n");
    for header in headers.iter().chain([&&*length]) {
        request.push_str(&format!("{header}\r\n"));
    }
    raw(
        address,
        &[format!("{request}\r\n").as_bytes(), body].concat(),
    )
}

/// A request in the shape that launchers use.
fn change(address: SocketAddr, body: &str) -> Answer {
    let headers = ["Rampe-Request: 1", "Content-Type: application/json"];
    post(address, ROUTE, &headers, body.as_bytes())
}

fn allowing(machine: &Machine) -> SocketAddr {
    machine.serve_as(Access::Unauthenticated, |s| s.with_remote_policy(true))
}

fn client(address: SocketAddr) -> BuildServer {
    BuildServer::new(format!("http://{address}").parse().unwrap())
}

fn policy_file(machine: &Machine) -> PathBuf {
    machine.store.root().join("policy.toml")
}

fn log(machine: &Machine) -> Vec<Value> {
    let log = fs::read_to_string(machine.store.root().join("changes.log")).unwrap_or_default();
    log.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Makes the store look larger than any limit that the network can set to its minimum.
fn fill(machine: &Machine) {
    let downloads = machine.store.root().join("downloads");
    fs::create_dir_all(&downloads).unwrap();
    let big = fs::File::create(downloads.join("big")).unwrap();
    big.set_len(2_000_000_000).unwrap();
}

#[test]
fn a_launcher_changes_the_policy_only_where_it_may() {
    let machine = Machine::new();
    let [old, new] = [b"old", b"new"].map(|data| machine.publish("demo", "Release", data));
    fill(&machine);
    let request = PolicyRequest {
        keep_newest: 3,
        keep_days: 1,
        max_total_mb: 1000,
        automatic: true,
    };
    let closed = client(machine.serve_openly());
    assert_eq!(closed.usage().unwrap().remote_policy, Some(false));
    let error = closed.set_policy(&request).unwrap_err();
    assert_eq!(error.kind, Kind::Refused);
    assert!(error.message.contains("remote_policy"), "{error}");
    // Nothing of the request matters then.
    assert_eq!(change(machine.serve_openly(), "[").status, 403);
    assert!(!policy_file(&machine).exists() && log(&machine).is_empty());

    fs::write(policy_file(&machine), "max_reports = 7\nkeep_days = 30\n").unwrap();
    let open = client(allowing(&machine));
    let usage = open.usage().unwrap();
    assert_eq!((usage.remote_policy, usage.automatic), (Some(true), false));
    let answer = open.set_policy(&request).unwrap();
    assert_eq!(PolicyRequest::from(&answer.settings), request);
    assert_eq!(answer.settings.policy.max_reports, 7);
    assert_eq!(Settings::read(&machine.store).unwrap(), answer.settings);
    let expired: Vec<_> = answer.planned.expired().cloned().collect();
    assert_eq!(expired, [(&old).into()]);
    assert!(answer.planned.dry_run && answer.planned.over_limit);
    assert_eq!(answer.planned.policy, answer.settings.policy);
    // It only says so.
    assert!(machine.blob(&old).exists());
    let lines = log(&machine);
    assert_eq!(lines.len(), 2);
    let before =
        json!({"keep_newest": 5, "keep_days": 30, "max_total_mb": 20_000, "automatic": false});
    for (line, state) in lines.iter().zip(["begun", "done"]) {
        assert_eq!(
            (&line["change"], &line["state"]),
            (&json!("policy"), &json!(state))
        );
        assert_eq!(line["old"], before);
        assert_eq!(line["new"], serde_json::to_value(request).unwrap());
    }

    // What is so already is no change.
    let written = fs::metadata(policy_file(&machine))
        .unwrap()
        .modified()
        .unwrap();
    open.set_policy(&request).unwrap();
    assert_eq!(log(&machine).len(), 2);
    assert_eq!(
        fs::metadata(policy_file(&machine))
            .unwrap()
            .modified()
            .unwrap(),
        written
    );

    open.clean(false).unwrap();
    assert!(!machine.blob(&old).exists() && machine.blob(&new).exists());
    let last = open.usage().unwrap().last_cleanup.unwrap();
    assert_eq!((last.expired, last.automatic), (1, false));
}

#[test]
fn a_policy_that_could_empty_a_server_is_refused() {
    let machine = Machine::new();
    let release = machine.publish("demo", "Release", b"data");
    let address = allowing(&machine);
    fs::write(policy_file(&machine), "keep_days = 9\n").unwrap();
    let with = |name: &str, value: Value| {
        let mut body: Value = serde_json::from_str(GOOD).unwrap();
        body[name] = value;
        body.to_string()
    };
    let mut bad = Vec::new();
    for name in ["keep_newest", "keep_days", "max_total_mb"] {
        for value in [
            json!(0),
            json!(-1),
            json!(1500.0),
            json!(1500.5),
            json!("1500"),
            json!(null),
            json!([1500]),
            json!(true),
            json!(4_294_967_295_u32),
            json!(4_294_967_297_u64),
            json!(u64::MAX),
        ] {
            bad.push(with(name, value));
        }
        bad.push(GOOD.replacen('{', &format!("{{\"{name}\": 1500,"), 1));
        bad.push(GOOD.replace(name, "other"));
        bad.push(with(name, json!(7)).replace(":7", ":1e400"));
        bad.push(with(name, json!(7)).replace(":7", ":99999999999999999999999"));
    }
    bad.extend([
        with("keep_newest", json!(1001)),
        with("keep_days", json!(3651)),
        with("max_total_mb", json!(999)),
        with("max_total_mb", json!(10_000_001)),
        with("automatic", json!(1)),
        with("automatic", json!("on")),
        with("automatic", json!(null)),
        GOOD.replace(", \"automatic\": true", ""),
        // Not for the network.
        with("max_reports", json!(0)),
        with("max_reports_mb", json!(0)),
        with("surprise", json!(1)),
        "[2, 3, 4000, true]".to_owned(),
        " \n[2, 3, 4000, true]".to_owned(),
        format!("[{GOOD}]"),
        "{}".to_owned(),
        "null".to_owned(),
        "\"\"".to_owned(),
        String::new(),
        GOOD[..GOOD.len() - 1].to_owned(),
        format!("{GOOD}{GOOD}"),
        "keep_newest = 2".to_owned(),
        // Too long, also if all of it is right.
        format!("{GOOD}{}", " ".repeat(5000)),
    ]);
    for body in &bad {
        let answer = change(address, body);
        assert_eq!(answer.status, 400, "{body}: {}", answer.text());
        let answer: Value = serde_json::from_slice(&answer.body).unwrap();
        assert_eq!(answer["error"]["kind"], "invalid", "{body}");
    }
    let invalid = raw(
        address,
        &[
            format!("POST {ROUTE} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nRampe-Request: 1\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n").as_bytes(),
            b"\xff\xfe",
        ]
        .concat(),
    );
    assert_eq!(invalid.status, 400);
    assert_eq!(
        fs::read_to_string(policy_file(&machine)).unwrap(),
        "keep_days = 9\n"
    );
    assert!(log(&machine).is_empty() && machine.blob(&release).exists());

    // The outermost that are allowed.
    for (newest, days, mb) in [(1, 1, 1000), (1000, 3650, 10_000_000)] {
        let body = json!({"keep_newest": newest, "keep_days": days, "max_total_mb": mb, "automatic": false});
        assert_eq!(change(address, &body.to_string()).status, 200, "{body}");
    }
}

#[test]
fn other_sites_and_strangers_cannot_change_the_policy() {
    let machine = Machine::new();
    let access = Access::logins(vec![LOGIN.into()]).unwrap();
    let address = machine.serve_as(access, |server| server.with_remote_policy(true));
    let login = &*format!("Tailscale-User-Login: {LOGIN}");
    let stranger = "Tailscale-User-Login: stranger@example.com";
    let (ours, json) = ("Rampe-Request: 1", "Content-Type: application/json");
    let shapes: &[(&[&str], u16)] = &[
        (&[ours, json], 403),
        (&[ours, json, stranger], 403),
        (&[ours, json, login, login], 403),
        (&[ours, json, login, stranger], 403),
        (&[login, json], 403),
        (&[login, json, "Rampe-Request: 0"], 403),
        (&[login, json, ours, ours], 403),
        (&[login, ours], 415),
        (&[login, ours, "Content-Type: text/plain"], 415),
        (
            &[login, ours, "Content-Type: application/json; charset=utf-8"],
            415,
        ),
        (&[login, ours, json, "Content-Type: text/plain"], 415),
        (&[login, ours, json, "Origin: https://evil.example"], 403),
        (&[login, ours, json, "Origin: null"], 403),
        (
            &[login, ours, json, &format!("Origin: http://{address}")],
            403,
        ),
        (&[login, ours, json, "Sec-Fetch-Site: cross-site"], 403),
        (&[login, ours, json, "Sec-Fetch-Site: same-origin"], 403),
        (&[login, ours, json, "Sec-Fetch-Site: none"], 403),
    ];
    for (shape, status) in shapes {
        let answer = post(address, ROUTE, shape, GOOD.as_bytes());
        assert_eq!(answer.status, *status, "{shape:?}");
    }
    let good = [login, ours, json];
    for path in [
        "/v1/storage/policy/",
        "/v1/storage//policy",
        "/v1//storage/policy",
        "//v1/storage/policy",
        "/v1/storage/%70olicy",
        "/v1/storage%2Fpolicy",
        "/v1/storage/./policy",
        "/v1/storage/clean/../policy",
        "/v1/storage/Policy",
        "/v1/storage/policy.toml",
    ] {
        let answer = post(address, path, &good, GOOD.as_bytes());
        assert_eq!(answer.status, 404, "{path}");
    }
    for (method, status) in [
        ("GET", 404),
        ("OPTIONS", 405),
        ("PUT", 405),
        ("DELETE", 405),
    ] {
        assert_eq!(send(address, method, ROUTE, &[login]).status, status);
    }
    let head = format!(
        "POST {ROUTE} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n{login}\r\n{ours}\r\n{json}\r\n"
    );
    let unknown_length = format!("{head}Transfer-Encoding: chunked\r\n\r\n");
    assert_eq!(raw(address, unknown_length.as_bytes()).status, 411);
    let elsewhere = head.replace(&address.to_string(), "evil.example");
    let elsewhere = format!("{elsewhere}Content-Length: {}\r\n\r\n{GOOD}", GOOD.len());
    assert_eq!(raw(address, elsewhere.as_bytes()).status, 421);
    assert!(!policy_file(&machine).exists() && log(&machine).is_empty());

    assert_eq!(post(address, ROUTE, &good, GOOD.as_bytes()).status, 200);
    assert!(log(&machine).iter().all(|line| line["login"] == LOGIN));
}

#[test]
fn changes_at_the_same_moment_and_during_cleanups_never_mix() {
    let machine = Machine::new();
    let address = allowing(&machine);
    fs::write(policy_file(&machine), "max_reports = 7\n").unwrap();
    // Each number in a request tells which one it is.
    let request = |n: u16| PolicyRequest {
        keep_newest: n.into(),
        keep_days: n.into(),
        max_total_mb: 1000 + u64::from(n),
        automatic: n.is_multiple_of(2),
    };
    let is_whole = |settings: &Settings| {
        let n = settings.policy.keep_newest;
        let start = Settings::default().policy.keep_newest;
        let given = PolicyRequest::from(settings);
        settings.policy.max_reports == 7
            && (given == request(n.try_into().unwrap())
                || n == start && given == PolicyRequest::from(&Settings::default()))
    };
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let changing: Vec<_> = (0..4)
            .map(|thread| {
                scope.spawn(move || {
                    for round in 0..15 {
                        let request = request(10 + thread * 100 + round);
                        let answer = client(address).set_policy(&request).unwrap();
                        assert_eq!(PolicyRequest::from(&answer.settings), request);
                    }
                })
            })
            .collect();
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                let settings = Settings::read(&machine.store).unwrap();
                assert!(is_whole(&settings), "{settings:?}");
            }
        });
        scope.spawn(|| {
            let mut data = 0_u32;
            while !done.load(Ordering::Relaxed) {
                data += 1;
                machine.publish("demo", "Release", &data.to_le_bytes());
                let cleaned = client(address).clean(false).unwrap();
                let policy = cleaned.policy;
                let settings = Settings {
                    policy,
                    automatic: policy.keep_newest.is_multiple_of(2),
                };
                assert!(is_whole(&settings) || policy.keep_newest == 5, "{policy:?}");
            }
        });
        for thread in changing {
            thread.join().unwrap();
        }
        done.store(true, Ordering::Relaxed);
    });
    // Each begins with what the one before it left.
    let log = log(&machine);
    let begun: Vec<_> = log
        .iter()
        .filter(|line| line["change"] == "policy" && line["state"] == "begun")
        .collect();
    assert_eq!(begun.len(), 60);
    for pair in begun.windows(2) {
        assert_eq!(pair[0]["new"], pair[1]["old"]);
    }
    let last = PolicyRequest::from(&Settings::read(&machine.store).unwrap());
    assert_eq!(begun[59]["new"], serde_json::to_value(last).unwrap());
}

/// Looks all the time and finds everything old enough.
fn hasty(server: Server) -> Server {
    let pace = Pace {
        interval: Duration::from_millis(200),
        settle: Duration::ZERO,
    };
    server.with_pace(Duration::from_millis(20), pace)
}

#[track_caller]
fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(20), "never: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Makes it look as if nobody had run a release since yesterday.
fn forget_use(machine: &Machine, release: &Release) {
    let lease = machine.record_dir(release).join("lease");
    let lease = fs::File::options().write(true).open(lease).unwrap();
    let yesterday = std::time::SystemTime::now() - Duration::from_secs(25 * 60 * 60);
    lease.set_modified(yesterday).unwrap();
}

/// The server has looked again since now.
fn next_cleanup(machine: &Machine) {
    let last = || machine.store.last_cleanup().map(|last| last.at);
    let now = Some(jiff::Timestamp::now());
    until("a cleanup", || last() > now);
}

#[test]
fn a_server_cleans_up_by_itself_only_if_told_to() {
    let machine = Machine::new();
    let publish = |data: &[u8]| machine.publish("demo", "Release", data);
    let old = publish(b"1");
    let policy = "keep_newest = 1\nkeep_days = 0\n";
    fs::write(policy_file(&machine), policy).unwrap();
    machine.serve_as(Access::Unauthenticated, hasty);
    let new = publish(b"2");
    std::thread::sleep(Duration::from_millis(600));
    assert!(machine.blob(&old).exists());
    assert!(machine.store.last_cleanup().is_none() && log(&machine).is_empty());

    // Without a restart.
    fs::write(policy_file(&machine), format!("{policy}automatic = true\n")).unwrap();
    until("the old one goes", || !machine.blob(&old).exists());
    next_cleanup(&machine);
    assert!(machine.blob(&new).exists());
    // Only those that removed something are in the log, however many there were.
    let lines = log(&machine);
    assert_eq!(lines.len(), 2, "{lines:?}");
    for (line, state) in lines.iter().zip(["begun", "done"]) {
        assert_eq!(
            (&line["state"], &line["change"]),
            (&json!(state), &json!("clean"))
        );
        assert_eq!(
            (&line["by"], &line["login"]),
            (&json!("server"), &Value::Null)
        );
        assert_eq!(line["expired"][0]["release"], old.record().release.as_str());
        assert!(line["freed"].as_u64().unwrap() > 0);
    }

    // What is pinned stays, and what somebody is about to run.
    machine.store.set_pinned(&(&new).into(), true).unwrap();
    let used = publish(b"3");
    let local = machine.store.trusted(&"local".parse().unwrap()).unwrap();
    let build = machine
        .store
        .prepare(&local, &used, &Target::current())
        .unwrap();
    let newest = publish(b"4");
    next_cleanup(&machine);
    next_cleanup(&machine);
    let is_ready =
        |release: &Release| machine.store.state(release, &Target::current()) == State::Ready;
    assert!([&new, &used, &newest].into_iter().all(is_ready));
    drop(build);
    next_cleanup(&machine);
    next_cleanup(&machine);
    assert!(is_ready(&used));
    forget_use(&machine, &used);
    until("what nobody uses any more goes", || !is_ready(&used));
    assert!(is_ready(&new) && is_ready(&newest));
}

#[test]
fn a_server_waits_after_a_change_of_the_policy() {
    let machine = Machine::new();
    let old = machine.publish("demo", "Release", b"1");
    machine.publish("demo", "Release", b"2");
    let pace = Pace {
        interval: Duration::ZERO,
        settle: Duration::from_secs(2),
    };
    let changed = Instant::now();
    fs::write(
        policy_file(&machine),
        "keep_newest = 1\nkeep_days = 0\nautomatic = true\n",
    )
    .unwrap();
    machine.serve_as(Access::Unauthenticated, |server| {
        server.with_pace(Duration::from_millis(20), pace)
    });
    until("the old one goes", || !machine.blob(&old).exists());
    assert!(changed.elapsed() > Duration::from_millis(1900));
}

#[test]
fn a_cleanup_that_takes_long_keeps_nobody_waiting() {
    let machine = Machine::new();
    let old = machine.publish("demo", "Release", b"1");
    let new = machine.publish("demo", "Release", b"2");
    let policy = "keep_newest = 1\nkeep_days = 0\nautomatic = true\n";
    fs::write(policy_file(&machine), policy).unwrap();
    // It has to wait for this, as it would for a slow disk.
    let lock = fs::File::options()
        .write(true)
        .open(machine.store.root().join("lock"))
        .unwrap();
    lock.lock().unwrap();
    let address = machine.serve_as(Access::Unauthenticated, hasty);
    std::thread::sleep(Duration::from_millis(300));
    let blob = &new.record().payloads[0].sha256;
    for path in ["/health", "/v1/releases", &format!("/v1/blobs/{blob}"), "/"] {
        let asked = Instant::now();
        assert_eq!(common::get(address, path).status, 200, "{path}");
        assert!(asked.elapsed() < Duration::from_secs(5), "{path}");
    }
    assert!(machine.blob(&old).exists());
    lock.unlock().unwrap();
    until("the old one goes", || !machine.blob(&old).exists());
}

#[test]
#[cfg(target_os = "linux")] // Elsewhere no file is always full.
fn nothing_happens_that_cannot_be_written_down() {
    let machine = Machine::new();
    let old = machine.publish("demo", "Release", b"1");
    machine.publish("demo", "Release", b"2");
    let policy = "keep_newest = 1\nkeep_days = 0\nautomatic = true\n";
    fs::write(policy_file(&machine), policy).unwrap();
    let path = machine.store.root().join("changes.log");
    std::os::unix::fs::symlink("/dev/full", &path).unwrap();
    let address = machine.serve_as(Access::Unauthenticated, |server| {
        hasty(server.with_remote_policy(true))
    });
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(change(address, GOOD).status, 500);
    assert_eq!(fs::read_to_string(policy_file(&machine)).unwrap(), policy);
    assert!(machine.blob(&old).exists());
    // As soon as there is room again.
    fs::remove_file(&path).unwrap();
    until("the old one goes", || !machine.blob(&old).exists());
}

#[test]
fn a_report_on_its_way_makes_no_release_go() {
    let machine = Machine::new();
    let releases =
        [1, 2, 3, 4].map(|seed| machine.publish("demo", "Release", &common::noise(seed, 100_000)));
    fs::write(
        policy_file(&machine),
        "automatic = true\nmax_total_mb = 2\n",
    )
    .unwrap();
    let address = machine.serve_as(Access::Unauthenticated, hasty);
    next_cleanup(&machine);
    // One file of 5 MB, of which the last part takes its time.
    let release = releases[3].record().release.as_str();
    let run = json!({
        "run": "run", "source": "local", "app": "demo", "release": release,
        "target": "macos-arm64", "action": "play", "variant": null, "note": null,
        "started": "2026-12-22T10:15:30Z", "ended": "2026-12-22T10:15:31Z",
        "outcome": {"status": "exited", "code": 0}, "output_bytes": 0, "output_dropped": 0,
        "files": [{"path": "video", "bytes": 5_000_000}], "files_dropped": [],
    });
    let head = format!("{}\n", json!({"log": 0, "run": run}));
    let length = head.len() + 5_000_000;
    let request = format!(
        "POST /v1/releases/demo/{release}/runs/run HTTP/1.1\r\nHost: {address}\r\nRampe-Request: 1\r\nContent-Type: application/x-rampe-report\r\nContent-Length: {length}\r\n\r\n{head}"
    );
    let mut stream = std::net::TcpStream::connect(address).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    stream.write_all(&vec![b'x'; 4_900_000]).unwrap();
    let temporary = || machine.store.usage().unwrap().temporary;
    until("most of it is there", || temporary() > 4_800_000);
    next_cleanup(&machine);
    next_cleanup(&machine);
    assert!(temporary() > 4_800_000);
    assert!(releases.iter().all(|r| machine.blob(r).exists()));
    // Nor when it is here.
    stream.write_all(&vec![b'x'; 100_000]).unwrap();
    until("it is here", || {
        machine.store.usage().unwrap().reports > 5_000_000
    });
    next_cleanup(&machine);
    assert!(releases.iter().all(|r| machine.blob(r).exists()));
}

#[test]
fn a_cleanup_that_waits_takes_the_policy_that_counts_then() {
    let machine = Machine::new();
    let releases = [b"1", b"2", b"3"].map(|data| machine.publish("demo", "Release", data));
    fs::write(policy_file(&machine), "keep_newest = 1\nkeep_days = 0\n").unwrap();
    let address = allowing(&machine);
    let turn = fs::File::create(machine.store.root().join("cleanup.lock")).unwrap();
    turn.lock().unwrap();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| client(address).clean(false).unwrap());
        until("it waits", || log(&machine).len() == 1);
        std::thread::sleep(Duration::from_millis(200));
        let answer = client(address).set_policy(&PolicyRequest {
            keep_newest: 100,
            ..PolicyRequest::from(&Settings::default())
        });
        assert_eq!(answer.unwrap().settings.policy.keep_newest, 100);
        turn.unlock().unwrap();
        assert_eq!(waiting.join().unwrap().policy.keep_newest, 100);
    });
    assert!(releases.iter().all(|r| machine.blob(r).exists()));
}

#[test]
fn only_a_value_that_stays_can_be_beyond_the_limits() {
    let machine = Machine::new();
    fs::write(
        policy_file(&machine),
        "keep_newest = 0\nkeep_days = 5000\nmax_total_mb = 20\n",
    )
    .unwrap();
    let address = allowing(&machine);
    let send = |newest: u64, days: u64, mb: u64| {
        let body = json!({"keep_newest": newest, "keep_days": days, "max_total_mb": mb, "automatic": true});
        change(address, &body.to_string()).status
    };
    // Also not in the direction of the limits, and not together with one that stays.
    for bad in [
        (0, 5000, 21),
        (0, 4999, 20),
        (0, 5001, 20),
        (0, 0, 20),
        (0, 5000, 0),
    ] {
        assert_eq!(send(bad.0, bad.1, bad.2), 400, "{bad:?}");
    }
    assert!(log(&machine).is_empty());
    assert_eq!(send(0, 5000, 20), 200);
    assert_eq!(send(2, 5000, 20), 200);
    // It isn't what is there any more.
    assert_eq!(send(0, 5000, 20), 400);
    let settings = Settings::read(&machine.store).unwrap();
    let policy = settings.policy;
    assert!(settings.automatic);
    assert_eq!(
        (policy.keep_newest, policy.keep_days, policy.max_total_mb),
        (2, 5000, 20)
    );
}

#[test]
fn a_value_that_changes_meanwhile_is_not_one_that_stays() {
    let machine = Machine::new();
    fs::write(policy_file(&machine), "max_total_mb = 20\n").unwrap();
    let address = allowing(&machine);
    let lock = fs::File::options()
        .append(true)
        .open(machine.store.root().join("lock"))
        .unwrap();
    lock.lock().unwrap();
    let body = json!({"keep_newest": 5, "keep_days": 14, "max_total_mb": 20, "automatic": true});
    let answer = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| change(address, &body.to_string()));
        // It has seen the 20 by then, and can only go on with the lock.
        std::thread::sleep(Duration::from_millis(500));
        assert!(!waiting.is_finished());
        fs::write(policy_file(&machine), "max_total_mb = 5000\n").unwrap();
        lock.unlock().unwrap();
        waiting.join().unwrap()
    });
    assert_eq!(answer.status, 400, "{}", answer.text());
    assert!(answer.text().contains("max_total_mb"));
    assert_eq!(
        fs::read_to_string(policy_file(&machine)).unwrap(),
        "max_total_mb = 5000\n"
    );
    assert!(log(&machine).is_empty());
}

const SERVE: &str = "RAMPE_TEST_SERVES";

/// Not a test, but the process that [`own_process`] starts.
#[test]
fn serves_in_a_process_of_its_own() {
    let Some(root) = std::env::var_os(SERVE) else {
        return;
    };
    let config = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        access: Access::Unauthenticated,
    };
    let store = Store::open(Path::new(&root)).unwrap();
    let error = hasty(Server::bind(store, config).unwrap()).run();
    panic!("{error:?}");
}

/// Serves in a process that can be killed. The real command would only clean up after minutes.
fn own_process(machine: &Machine) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "serves_in_a_process_of_its_own", "--nocapture"])
        .env(SERVE, machine.store.root())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Ends it, and says what it told.
fn end(mut server: Child) -> String {
    server.kill().unwrap();
    let output = server.wait_with_output().unwrap();
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn a_server_that_is_killed_while_it_cleans_up_goes_on_at_the_next_start() {
    let machine = Machine::new();
    // Many files take a while to remove.
    let out = machine.dir.path().join("project-demo/out");
    fs::create_dir_all(&out).unwrap();
    for number in 0..600 {
        fs::write(out.join(number.to_string()), number.to_string()).unwrap();
    }
    let count = |name: &str| {
        let dir = machine.store.root().join(name);
        fs::read_dir(dir).unwrap().count()
    };
    let begun = || {
        let log = fs::read_to_string(machine.store.root().join("changes.log"));
        let log = log.unwrap_or_default();
        log.matches("\"state\":\"begun\"").count()
    };
    let policy = "automatic = true\nkeep_newest = 1\nkeep_days = 0\n";
    fs::write(policy_file(&machine), policy).unwrap();
    let local = machine.store.trusted(&"local".parse().unwrap()).unwrap();
    let mut interrupted = 0;
    for (round, pause) in [0, 2, 8].into_iter().enumerate() {
        let [old, new] = [0, 1].map(|number| {
            let data = format!("{round} {number}");
            let release = machine.publish("demo", "Release", data.as_bytes());
            // Unpacks it.
            let build = machine.store.prepare(&local, &release, &Target::current());
            drop(build.unwrap());
            forget_use(&machine, &release);
            release
        });
        let before = begun();
        let server = own_process(&machine);
        let start = Instant::now();
        while begun() == before {
            assert!(start.elapsed() < Duration::from_secs(30), "it never begins");
        }
        std::thread::sleep(Duration::from_millis(pause));
        end(server);
        interrupted += usize::from(count("tmp") > 0 || count("blobs") > 1);

        // Whatever it left, each release is whole or gone.
        let state = |release: &Release| machine.store.state(release, &Target::current());
        assert_eq!(state(&new), State::Ready);
        let there = machine.store.has_file(&old.record().payloads[0].sha256);
        assert!(there || state(&old) == State::Expired);
        for release in [&old, &new] {
            local
                .release(&id("demo"), &release.record().release)
                .unwrap();
        }

        let server = own_process(&machine);
        until("the rest goes", || {
            count("tmp") == 0 && count("blobs") == 1 && count("builds") == 1
        });
        next_cleanup(&machine);
        end(server);
        assert_eq!(state(&new), State::Ready);
    }
    println!("interrupted {interrupted} of 3");
}

#[test]
fn a_server_says_once_why_it_does_not_clean_up() {
    let machine = Machine::new();
    let [old, bad] = [b"1", b"2"].map(|data| machine.publish("demo", "Release", data));
    machine.publish("demo", "Release", b"3");
    let policy = "automatic = true\nkeep_newest = 1\nkeep_days = 0\n";
    fs::write(policy_file(&machine), policy).unwrap();
    let record = machine.record_dir(&bad).join("release.json");
    fs::write(record, "{}").unwrap();
    let server = own_process(&machine);
    for _ in 0..3 {
        next_cleanup(&machine);
    }
    let said = end(server);
    let name = ReleaseRef::from(&bad).to_string();
    assert_eq!(said.matches("can't do its work").count(), 1, "{said}");
    assert!(said.contains(&name), "{said}");
    assert!(machine.blob(&old).exists() && log(&machine).is_empty());
}

#[test]
fn a_server_says_once_that_it_stays_over_its_limit() {
    let machine = Machine::new();
    let release = machine.publish("demo", "Release", &common::noise(1, 3_000_000));
    machine.publish("demo", "Release", b"2");
    machine.store.set_pinned(&(&release).into(), true).unwrap();
    let policy = "automatic = true\nmax_total_mb = 1\n";
    fs::write(policy_file(&machine), policy).unwrap();
    let server = own_process(&machine);
    next_cleanup(&machine);
    // Other numbers are no news.
    machine.publish("demo", "Release", b"3");
    for _ in 0..2 {
        next_cleanup(&machine);
    }
    let said = end(server);
    assert_eq!(
        said.matches("over its limit of 1.0 MB").count(),
        1,
        "{said}"
    );
    assert!(said.contains("3.0 MB are pinned"), "{said}");
    let over = client(machine.serve_openly())
        .usage()
        .unwrap()
        .over
        .unwrap();
    assert!(over.pinned > 3_000_000 && over.goes == 0, "{over:?}");
}

/// What a server from before all this answers.
fn older_server() -> SocketAddr {
    let policy = json!({"keep_newest": 5, "keep_days": 14, "max_total_mb": 20_000, "max_reports": 1000, "max_reports_mb": 5000});
    let usage = json!({"policy": policy, "total": 1, "payloads": 1, "builds": 0, "runs": 0, "reports": 0, "temporary": 0, "downloads": 0, "releases": []});
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = [0; 4096];
            let read = stream.read(&mut request).unwrap();
            let (status, kind, body) = match request[..read].starts_with(b"GET /v1/storage ") {
                true => ("200 OK", "application/json", usage.to_string()),
                false => (
                    "404 Not Found",
                    "text/plain; charset=utf-8",
                    "There is nothing here.\n".to_owned(),
                ),
            };
            let length = body.len();
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            );
        }
    });
    address
}

#[test]
fn old_and_new_understand_each_other() {
    // An older server neither allows it nor forbids it.
    let older = client(older_server());
    let usage = older.usage().unwrap();
    assert_eq!((usage.over, usage.blocked_by.len()), (None, 0));
    assert_eq!(
        (usage.remote_policy, usage.automatic, usage.last_cleanup),
        (None, false, None)
    );
    let request = PolicyRequest::from(&Settings::default());
    assert_eq!(
        older.set_policy(&request).unwrap_err().kind,
        Kind::Unavailable
    );

    // An older launcher refuses a `policy` with anything else in it.
    let machine = Machine::new();
    machine.publish("demo", "Release", b"1");
    let address = allowing(&machine);
    assert_eq!(change(address, GOOD).status, 200);
    let headers = ["Rampe-Request: 1", "Content-Type: application/json"];
    let dry_run = post(
        address,
        "/v1/storage/clean",
        &headers,
        b"{\"dry_run\": true}",
    );
    for answer in [common::get(address, "/v1/storage"), dry_run] {
        let answer: Value = serde_json::from_slice(&answer.body).unwrap();
        let known = [
            "keep_days",
            "keep_newest",
            "max_reports",
            "max_reports_mb",
            "max_total_mb",
        ];
        let mut names: Vec<_> = answer["policy"].as_object().unwrap().keys().collect();
        names.sort();
        assert_eq!(names, known);
    }
    // And this one doesn't mind what a newer server adds.
    let newer = json!({"keep_newest": 1, "surprise": 1});
    assert_eq!(
        serde_json::from_value::<Policy>(newer).unwrap().keep_newest,
        1
    );
    assert!(Store::exists(machine.store.root()));
}
