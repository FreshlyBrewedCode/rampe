//! What may be changed over the network, by whom, and what a report can't do.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use common::front::Front;
use common::{Answer, LOGIN, Machine, id, raw, send, split};
use rampe_core::Kind;
use rampe_core::linked::Linked;
use rampe_core::model::{Id, Target};
use rampe_core::release::Release;
use rampe_core::report::{Effort, Sending, Wanted};
use rampe_core::run::{self, RunRecord};
use rampe_core::server::NoteRequest;
use rampe_core::store::{ReleaseRef, Store};
use rampe_core::sync;
use rampe_server::{Access, Limits};
use serde_json::{Value, json};

const REPORT: &str = "application/x-rampe-report";
const JSON: &str = "application/json";
const NOTE: &str = "application/x-rampe-note+json";

/// A request in the shape that launchers use. Like them it sends the body only when the server
/// wants it. A server that has said no closes, and a body that is still on its way would then take
/// the answer away. How much of one fits into the system before that differs between Linux and macOS.
fn change(address: SocketAddr, path: &str, content_type: &str, body: &[u8]) -> Answer {
    let mut stream = TcpStream::connect(address).unwrap();
    let patience = Some(Duration::from_secs(20));
    stream.set_read_timeout(patience).unwrap();
    let length = body.len();
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: {length}\r\nExpect: 100-continue\r\nRampe-Request: 1\r\nContent-Type: {content_type}\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).unwrap();
    let mut answer = Vec::new();
    let mut byte = [0];
    while !answer.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() > 0 {
        answer.push(byte[0]);
    }
    if answer.starts_with(b"HTTP/1.1 100 ") {
        answer.clear();
        stream.write_all(body).unwrap();
    }
    stream.read_to_end(&mut answer).unwrap();
    split(&answer)
}

fn post(address: SocketAddr, path: &str, headers: &[&str], body: &[u8]) -> Answer {
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for header in headers {
        request.push_str(&format!("{header}\r\n"));
    }
    raw(
        address,
        &[format!("{request}\r\n").as_bytes(), body].concat(),
    )
}

const RUN: &str = "20261222-101530-d4e5f6";

fn run_json(release: &Release) -> Value {
    json!({
        "run": RUN, "source": "whatever", "app": "demo", "release": release.record().release,
        "target": "macos-arm64", "action": "play", "variant": null, "note": "too dark",
        "started": "2026-12-22T10:15:30Z", "ended": "2026-12-22T10:15:31Z",
        "outcome": {"status": "exited", "code": 0},
        "output_bytes": 3, "output_dropped": 0,
        "files": [{"path": "saves/one.txt", "bytes": 4}], "files_dropped": [],
    })
}

/// A report with this record, a log of three bytes and `files` as the contents of all files.
fn report(run: &Value, files: &[u8]) -> Vec<u8> {
    let head = json!({"log": 3, "run": run});
    [format!("{head}\n").as_bytes(), b"log", files].concat()
}

fn path_of(release: &Release) -> String {
    format!("/v1/releases/demo/{}/runs/{RUN}", release.record().release)
}

/// All lines of the log.
fn log(machine: &Machine) -> Vec<Value> {
    let log = fs::read_to_string(machine.store.root().join("changes.log")).unwrap();
    log.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The lines about changes that were made.
fn done(machine: &Machine) -> Vec<Value> {
    let mut log = log(machine);
    log.retain(|entry| entry["state"] == "done");
    log
}

fn count(dir: &Path) -> usize {
    fs::read_dir(dir).unwrap().count()
}

#[test]
fn other_sites_cannot_change_anything() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address = machine.serve(Access::logins(vec![LOGIN.into()]).unwrap());
    let base = format!("/v1/releases/demo/{}", release.record().release);
    let routes = [
        (format!("{base}/remove"), JSON, b"{}".to_vec()),
        (
            format!("{base}/pinned"),
            JSON,
            b"{\"pinned\":true}".to_vec(),
        ),
        (
            "/v1/storage/clean".to_owned(),
            JSON,
            b"{\"dry_run\":false}".to_vec(),
        ),
        (
            format!("{}/note", path_of(&release)),
            NOTE,
            b"{\"note\":\"too bright\"}".to_vec(),
        ),
        (
            path_of(&release),
            REPORT,
            report(&run_json(&release), b"file"),
        ),
    ];
    let login = format!("Tailscale-User-Login: {LOGIN}");
    let ours = "Rampe-Request: 1";
    for (path, good_type, body) in &routes {
        let content_type = format!("Content-Type: {good_type}");
        let shapes: [&[&str]; 14] = [
            // The launcher's request, but from nobody, a stranger or two people.
            &[ours, &content_type],
            &[
                ours,
                &content_type,
                "Tailscale-User-Login: stranger@example.com",
            ],
            &[ours, &content_type, &login, &login],
            // What a form or a script without asking first can send.
            &[&login],
            &[&login, "Content-Type: text/plain"],
            &[&login, "Content-Type: application/x-www-form-urlencoded"],
            &[&login, "Content-Type: multipart/form-data; boundary=x"],
            &[&login, &content_type],
            &[&login, ours, "Content-Type: text/plain"],
            &[&login, ours, "Content-Type: text/plain", &content_type],
            &[&login, "Rampe-Request: 0", &content_type],
            // Everything right, but a browser says that it comes from a page.
            &[&login, ours, &content_type, "Origin: https://evil.example"],
            &[&login, ours, &content_type, "Origin: null"],
            &[&login, ours, &content_type, "Sec-Fetch-Site: cross-site"],
        ];
        for shape in shapes {
            let answer = post(address, path, shape, body);
            assert!(
                matches!(answer.status, 403 | 415),
                "{path} {shape:?}: {}",
                answer.head
            );
        }
        // The question that a browser asks before it would send such a request.
        let preflight = [
            &*login,
            "Origin: https://evil.example",
            "Access-Control-Request-Method: POST",
            "Access-Control-Request-Headers: rampe-request, content-type",
        ];
        let answer = send(address, "OPTIONS", path, &preflight);
        assert_eq!(answer.status, 405);
        assert!(!answer.head.to_lowercase().contains("access-control"));
        // A link or an image.
        assert_eq!(send(address, "GET", path, &[&login]).status, 404);
    }
    let name = ReleaseRef::from(&release);
    assert!(machine.record_dir(&release).exists() && !machine.store.is_pinned(&name));
    assert!(machine.store.runs().unwrap().is_empty());
    assert!(!machine.store.root().join("changes.log").exists());

    for (path, good_type, body) in routes.iter().rev() {
        let headers = [ours, &login, &format!("Content-Type: {good_type}")];
        let answer = post(address, path, &headers, body);
        // Pinned by now, so it can't be removed.
        let expected = if path.ends_with("/remove") { 409 } else { 200 };
        assert_eq!(answer.status, expected, "{path}: {}", answer.text());
    }
    let log = done(&machine);
    let changes: Vec<_> = log
        .iter()
        .map(|entry| entry["change"].as_str().unwrap())
        .collect();
    assert_eq!(changes, ["report", "note", "clean", "pin"]);
    assert!(
        log.iter()
            .all(|entry| entry["login"] == LOGIN && entry["time"].is_string())
    );
    assert_eq!(log[0]["run"], RUN);
}

#[test]
fn a_report_is_kept_once_as_what_it_says() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address = machine.serve(Access::logins(vec![LOGIN.into()]).unwrap());
    let send = |body: &[u8]| {
        let headers = [
            "Rampe-Request: 1",
            &format!("Tailscale-User-Login: {LOGIN}"),
            &format!("Content-Type: {REPORT}"),
        ];
        post(address, &path_of(&release), &headers, body)
    };
    let mut run = run_json(&release);
    // Claims about itself that are the server's to make.
    run["received"] = json!({"at": "2000-01-01T00:00:00Z", "login": "stranger@example.com"});
    run["received"]["note"] = run["received"].clone();
    run["report"] = json!({"state": "unsent"});
    run["args"] = json!(["--seed=7", "", "a\u{1b}b"]);
    // From a launcher that knows more than this server: the rest is kept.
    run["surprise"] = json!(1);
    run["note_report"] = json!({"state": "unsent"});
    assert_eq!(send(&report(&run, b"file")).status, 200);

    let kept = machine.store.run(RUN).unwrap();
    assert_eq!(kept.release, ReleaseRef::from(&release));
    assert_eq!(kept.note.as_deref(), Some("too dark"));
    assert_eq!(kept.args, ["--seed=7", "", "a\u{1b}b"]);
    assert_eq!(kept.report, Sending::Off);
    let received = kept.received.clone().unwrap();
    assert_eq!(received.login.as_deref(), Some(LOGIN));
    assert!(received.at > "2026-01-01T00:00:00Z".parse().unwrap());
    let note = received.note.unwrap();
    assert_eq!((note.at, note.login.as_deref()), (received.at, Some(LOGIN)));
    assert_eq!(kept.note_report, Sending::Off);
    let dir = machine.store.run_dir(&kept.run);
    assert_eq!(fs::read(dir.join("output.log")).unwrap(), b"log");
    let file = dir.join("files/saves/one.txt");
    assert_eq!(fs::read(&file).unwrap(), b"file");
    let mode = std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&file).unwrap().permissions());
    assert_eq!(mode & 0o111, 0);

    // Once more, also with something else in it: the first one stays.
    run["note"] = json!("changed my mind");
    assert_eq!(send(&report(&run, b"FILE")).status, 200);
    assert_eq!(
        machine.store.run(RUN).unwrap().note.as_deref(),
        Some("too dark")
    );
    assert_eq!(fs::read(dir.join("files/saves/one.txt")).unwrap(), b"file");
    assert_eq!(log(&machine).len(), 2);

    // The same run for another release, or a run of this machine under that id.
    let other = machine.publish("demo", "Second", b"more");
    let answer = change(machine.serve_openly(), &path_of(&other), REPORT, b"");
    assert_eq!(
        (answer.status, answer.text().contains("another run")),
        (400, true)
    );
    let path = dir.join("run.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["received"] = Value::Null;
    fs::write(&path, record.to_string()).unwrap();
    assert_eq!(send(&report(&run, b"file")).status, 400);
    assert_eq!(fs::read_to_string(&path).unwrap(), record.to_string());
}

#[test]
fn bad_reports_leave_nothing() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let good = run_json(&release);
    let with = |name: &str, value: Value| {
        let mut run = good.clone();
        run[name] = value;
        run
    };
    let files = |paths: &[&str]| {
        let files: Vec<_> = paths
            .iter()
            .map(|p| json!({"path": p, "bytes": 1}))
            .collect();
        report(&with("files", json!(files)), &vec![b'x'; paths.len()])
    };
    let many: Vec<String> = (0..1001).map(|n| format!("f{n}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let long = "x".repeat(300);
    let deep = ["x".repeat(200), "y".repeat(200), "z".repeat(200)].join("/");
    let failed = |error: String| json!({"status": "failed", "error": error});
    let dropped = |path: &str, count: usize| json!(vec![json!({"path": path, "bytes": 1}); count]);
    let head = |head: Value| [format!("{head}\n").as_bytes(), b"logfile"].concat();
    let huge = json!([{"path": "a", "bytes": 300_000_000}]);
    let overflow = json!([{"path": "a", "bytes": u64::MAX}, {"path": "b", "bytes": 5}]);
    for (body, reason) in [
        (files(&["../escaped"]), "stays inside"),
        (files(&["/tmp/escaped"]), "stays inside"),
        (files(&["a/../../escaped"]), "stays inside"),
        (files(&["./a"]), "stays inside"),
        (files(&["a\0b"]), "stays inside"),
        (files(&[""]), "stays inside"),
        (files(&["a", "a"]), "one path"),
        (files(&["a/b", "a//b"]), "one path"),
        (files(&["a", "a/b"]), "unusable"),
        (files(&["a/b", "a"]), "unusable"),
        (files(&[&long]), "unusable"),
        (files(&many), "larger than allowed"),
        (report(&with("files", huge), b"file"), "larger than allowed"),
        (
            report(&with("files", overflow), b"file"),
            "larger than allowed",
        ),
        (
            head(json!({"log": 100_000_000, "run": good})),
            "larger than allowed",
        ),
        (head(json!({"log": 4, "run": good})), "length"),
        (head(json!({"log": 2, "run": good})), "length"),
        (
            head(json!({"log": 3, "run": good, "surprise": 1})),
            "can't be read",
        ),
        (report(&good, b"files"), "length"),
        (report(&good, b"fil"), "length"),
        (
            report(&with("run", json!("another")), b"file"),
            "another run",
        ),
        (
            report(&with("run", json!("../run")), b"file"),
            "can't be read",
        ),
        (
            report(&with("outcome", json!({"status": "running"})), b"file"),
            "hasn't ended",
        ),
        (
            report(&with("note", json!("\u{1b}[2J")), b"file"),
            "control characters",
        ),
        (
            report(&with("note", json!("n".repeat(65_537))), b"file"),
            "the note is longer",
        ),
        (
            report(&with("outcome", failed("E".repeat(4097))), b"file"),
            "the error is longer",
        ),
        (
            report(&with("outcome", failed("\u{9b}2J".into())), b"file"),
            "control characters",
        ),
        (
            report(&with("args", json!(vec![""; 1001])), b"file"),
            "extra arguments",
        ),
        (
            report(&with("args", json!(["x".repeat(65_537)])), b"file"),
            "extra arguments",
        ),
        (report(&with("args", json!(["a\0b"])), b"file"), "NUL"),
        (
            report(&with("args", json!("a b")), b"file"),
            "can't be read",
        ),
        (
            report(&with("key", json!("abc")), b"file"),
            "no fingerprint",
        ),
        (
            report(&with("key", json!("K".repeat(32))), b"file"),
            "no fingerprint",
        ),
        (
            report(
                &with("files_dropped", dropped("../../etc/passwd", 1)),
                b"file",
            ),
            "stays inside",
        ),
        (
            report(&with("files_dropped", dropped("a\u{9b}b", 1)), b"file"),
            "stays inside",
        ),
        (
            report(
                &with("files_dropped", dropped(&"x".repeat(513), 1)),
                b"file",
            ),
            "path is longer",
        ),
        (
            report(&with("files_dropped", dropped("x", 1001)), b"file"),
            "larger than allowed",
        ),
        // What git and other tools act on when somebody works in the directory.
        (files(&[".git/config"]), "tools such as git"),
        (files(&["sub/.GIT/config"]), "tools such as git"),
        (files(&[".envrc"]), "tools such as git"),
        (files(&["a//.b"]), "tools such as git"),
        (files(&["HEAD", "config"]), "tools such as git"),
        (files(&["repo/Head"]), "tools such as git"),
        (files(&[&deep]), "path is longer"),
        // Would be fine, but for its length.
        (
            format!(
                "{{\"log\":3,{}\"run\":{good}}}\nlogfile",
                " ".repeat(5 << 20)
            )
            .into_bytes(),
            "can't be read",
        ),
        (b"no newline".to_vec(), "can't be read"),
        (b"".to_vec(), "can't be read"),
        (vec![b' '; 5 << 20], "can't be read"),
    ] {
        let answer = change(address, &path_of(&release), REPORT, &body);
        assert_eq!(answer.status, 400, "{reason}: {}", answer.head);
        assert!(
            answer.text().contains(reason),
            "{reason}: {}",
            answer.text()
        );
        assert_eq!(count(&machine.store.root().join("runs")), 0, "{reason}");
        assert_eq!(count(&machine.store.root().join("tmp")), 0, "{reason}");
    }
    assert!(!machine.store.root().join("escaped").exists());

    // Too large, seen before anything of it is read.
    let headers = format!(
        "POST {} HTTP/1.1\r\nHost: {address}\r\nRampe-Request: 1\r\nContent-Type: {REPORT}\r\nContent-Length: 99999999999\r\nConnection: close\r\n\r\n",
        path_of(&release)
    );
    let answer = raw(address, headers.as_bytes());
    assert_eq!(
        (answer.status, answer.text().contains("allowed")),
        (400, true)
    );
    let endless = headers.replace("Content-Length: 99999999999", "Transfer-Encoding: chunked");
    assert_eq!(raw(address, endless.as_bytes()).status, 411);

    // Broken off in the middle.
    let body = report(&good, b"file");
    let mut stream = TcpStream::connect(address).unwrap();
    let head = headers.replace("99999999999", &body.len().to_string());
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(&body[..body.len() - 2]).unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let _ = stream.read_to_end(&mut Vec::new());
    std::thread::sleep(Duration::from_millis(100));
    assert!(machine.store.runs().unwrap().is_empty());

    // Releases that aren't there, and paths that are none.
    for path in [
        path_of(&release).replace("demo", "other"),
        path_of(&release).replace(release.record().release.as_str(), "r1"),
        path_of(&release).replace("demo", ".."),
        path_of(&release).replace(RUN, "%2e%2e"),
        path_of(&release).replace(RUN, ".."),
        path_of(&release).replace("/v1/releases/", "/v1/releases/local/"),
    ] {
        let answer = change(address, &path, REPORT, &body);
        assert_eq!(answer.status, 404, "{path}");
    }
    assert!(machine.store.runs().unwrap().is_empty());
    assert_eq!(
        change(address, &path_of(&release), REPORT, &body).status,
        200
    );
}

/// A computer that fetched `release` from the machine at `address`.
struct Launcher {
    _dir: tempfile::TempDir,
    store: Store,
    linked: Linked,
}

impl Launcher {
    fn new(machine: &Machine, address: SocketAddr) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("launcher")).unwrap();
        let linked = machine.linked("lab", address);
        store.add_source(&linked).unwrap();
        sync::sync(&store, &linked).unwrap();
        Launcher {
            _dir: dir,
            store,
            linked,
        }
    }

    fn run(&self, keep_report: bool) -> RunRecord {
        let listing = self
            .store
            .trusted(&self.linked.name)
            .unwrap()
            .releases()
            .unwrap();
        let online = self.linked.online();
        let build = self
            .store
            .prepare(&online, &listing.releases[0], &Target::current());
        let request = run::Request {
            note: Some("fine".into()),
            keep_report,
            ..run::Request::default()
        };
        let running = run::start(&self.store, build.unwrap(), request, None).unwrap();
        running.wait(&AtomicBool::new(false)).unwrap()
    }

    /// The source is somewhere else from now on.
    fn move_source(&mut self, address: SocketAddr) {
        self.linked.url = format!("http://{address}").parse().unwrap();
        let path = self.store.root().join("sources/lab.toml");
        let key = &self.linked.keys[0];
        fs::write(
            path,
            format!("url = \"{}\"\nkeys = [\"{key}\"]\n", self.linked.url),
        )
        .unwrap();
    }
}

fn lab() -> Id {
    id("lab")
}

#[test]
fn a_report_waits_until_the_server_is_back() {
    let machine = Machine::new();
    machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let mut launcher = Launcher::new(&machine, address);
    let store_root = launcher.store.root().to_owned();
    let run = launcher.run(false);
    assert_eq!(run.report, Sending::Unsent);

    let nobody = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    launcher.move_source(nobody);
    let tried = launcher.store.send_waiting(&lab()).unwrap();
    assert!(matches!(
        tried[0].report,
        Sending::Failed { retry: true, .. }
    ));
    let known = launcher.store.run(run.run.as_str()).unwrap();
    assert_eq!(known.report, tried[0].report);

    // A link put among the files after the run must not carry anything else along.
    let files = launcher.store.run_dir(&run.run).join("files");
    let secret = store_root.join("policy.toml");
    fs::write(&secret, "# secret\n").unwrap();
    std::os::unix::fs::symlink(&secret, files.join("link")).unwrap();
    let path = launcher.store.run_dir(&run.run).join("run.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["files"] = json!([{"path": "link", "bytes": 9}]);
    fs::write(&path, record.to_string()).unwrap();

    launcher.move_source(address);
    let sent = launcher.store.send_waiting(&lab()).unwrap();
    assert!(
        matches!(sent[0].report, Sending::Sent { .. }),
        "{:?}",
        sent[0].report
    );
    assert!(launcher.store.send_waiting(&lab()).unwrap().is_empty());
    let there = machine.store.run(run.run.as_str()).unwrap();
    assert!(there.files.is_empty());
    assert_eq!(there.files_dropped[0].path, "link");
    assert_eq!(there.note.as_deref(), Some("fine"));
    let log = |store: &Store| fs::read(store.run_dir(&run.run).join("output.log")).unwrap();
    assert_eq!(log(&machine.store), log(&launcher.store));
    // Sending again by hand is harmless.
    launcher.store.send_report(&run.run).unwrap();
    assert_eq!(machine.store.runs().unwrap().len(), 1);
}

#[test]
fn nothing_is_sent_that_should_stay() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let mut launcher = Launcher::new(&machine, machine.serve_openly());
    assert_eq!(launcher.run(true).report, Sending::Off);
    let path = launcher.store.root().join("sources/lab.toml");
    let config = fs::read_to_string(&path).unwrap();
    fs::write(&path, config.replace("reports = true", "reports = false")).unwrap();
    assert_eq!(launcher.run(false).report, Sending::Off);
    assert!(launcher.store.send_waiting(&lab()).unwrap().is_empty());
    assert!(machine.store.runs().unwrap().is_empty());
    launcher.move_source(machine.serve_openly());

    // Another server under the same name gets nothing.
    let run = launcher.run(false);
    let other = Machine::new();
    let linked = other.linked("lab", other.serve_openly());
    let config = fs::read_to_string(&path).unwrap();
    fs::remove_file(&path).unwrap();
    launcher.store.add_source(&linked).unwrap();
    let tried = launcher.store.send_waiting(&lab()).unwrap();
    assert!(matches!(
        tried[0].report,
        Sending::Failed { retry: false, .. }
    ));
    assert!(other.store.runs().unwrap().is_empty());
    fs::write(&path, config).unwrap();
    let sent = launcher.store.send_report(&run.run).unwrap();
    assert!(matches!(sent.report, Sending::Sent { .. }));

    // The release is gone there, so nobody wants to hear of it any more.
    let run = launcher.run(false);
    machine.store.remove(&(&release).into()).unwrap();
    let tried = launcher.store.send_waiting(&lab()).unwrap();
    let Sending::Failed {
        retry: false,
        reason,
        ..
    } = &tried[0].report
    else {
        panic!("{:?}", tried[0].report);
    };
    assert!(reason.contains("gone"), "{reason}");
    assert!(launcher.store.send_waiting(&lab()).unwrap().is_empty());

    // A run of something published here has nowhere to go.
    machine.publish("demo", "Second", b"data");
    let local = machine.store.trusted(&id("local")).unwrap();
    let newest = local.releases().unwrap().releases.remove(0);
    let build = machine
        .store
        .prepare(&local, &newest, &Target::current())
        .unwrap();
    let running = run::start(&machine.store, build, run::Request::default(), None).unwrap();
    let own = running.wait(&AtomicBool::new(false)).unwrap();
    assert_eq!(own.report, Sending::Off);
    assert_eq!(
        machine.store.send_report(&own.run).unwrap_err().kind,
        Kind::Invalid
    );
    assert!(launcher.store.run(run.run.as_str()).is_ok());
}

#[test]
fn a_report_never_goes_to_another_server_with_the_old_name() {
    let [first, second] = [Machine::new(), Machine::new()];
    first.publish("demo", "First", b"data");
    second.publish("demo", "Second", b"data");
    let launcher = Launcher::new(&first, first.serve_openly());
    let store = &launcher.store;
    let run = launcher.run(false).run;
    // One that a rename doesn't reach, as if an older Rampe had written it down meanwhile.
    let stray = launcher.run(false).run;
    store.rename_source(&lab(), &id("attic")).unwrap();
    let path = store.run_dir(&stray).join("run.json");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace("\"attic\"", "\"lab\"")).unwrap();
    let new = second.linked("lab", second.serve_openly());
    store.add_source(&new).unwrap();
    sync::sync(store, &new).unwrap();

    let tried = store.send_waiting(&lab()).unwrap();
    assert!(!tried.iter().any(|r| is_sent(&r.report)));
    let _ = store.send_run(&stray, Effort::Asked);
    assert!(second.store.runs().unwrap().is_empty());
    let sent = store.send_waiting(&id("attic")).unwrap();
    assert!(sent.iter().any(|r| r.run == run));
    let there = first.store.run(run.as_str()).unwrap();
    assert_eq!(there.note.as_deref(), Some("fine"));
    assert!(second.store.runs().unwrap().is_empty());
}

#[test]
fn waiting_ends_with_the_right_report() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let name = ReleaseRef::from(&release);
    let receive = |run: &str| {
        let mut record = run_json(&release);
        record["run"] = json!(run);
        let body = report(&record, b"file");
        let received =
            machine
                .store
                .receive_report(&name, &id(run), None, body.len() as u64, &body[..]);
        received.unwrap();
        // So that the order in time is clear.
        std::thread::sleep(Duration::from_millis(5));
    };
    let soon = Some(Duration::from_millis(400));
    let wait = |wanted: &Wanted| machine.store.wait_for_report(wanted, soon);
    receive("one");
    // Any report means a new one, a report for a release may be there already.
    assert_eq!(wait(&Wanted::default()).unwrap_err().kind, Kind::Timeout);
    let of_release = Wanted {
        release: Some(name.clone()),
        ..Wanted::default()
    };
    let one = wait(&of_release).unwrap();
    assert_eq!(one.run, id("one"));
    receive("two");
    receive("three");
    let after = |after: RunRecord| Wanted {
        after: Some(after),
        ..Wanted::default()
    };
    let two = wait(&after(one)).unwrap();
    assert_eq!(two.run, id("two"));
    let three = wait(&after(two)).unwrap();
    assert_eq!(three.run, id("three"));
    assert_eq!(wait(&after(three)).unwrap_err().kind, Kind::Timeout);
    let other_app = Wanted {
        app: Some(id("other")),
        ..of_release
    };
    assert_eq!(wait(&other_app).unwrap_err().kind, Kind::Timeout);

    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            machine
                .store
                .wait_for_report(&Wanted::default(), Some(Duration::from_secs(20)))
        });
        std::thread::sleep(Duration::from_millis(500));
        receive("four");
        assert_eq!(waiting.join().unwrap().unwrap().run, id("four"));
    });
}

#[test]
fn storage_can_be_managed_from_afar() {
    let machine = Machine::new();
    let [old, new] = [b"old", b"new"].map(|data| machine.publish("demo", "Release", data));
    fs::write(
        machine.store.root().join("policy.toml"),
        "keep_newest = 1\nkeep_days = 0\n",
    )
    .unwrap();
    let url = format!("http://{}", machine.serve_openly());
    let server = rampe_core::server::BuildServer::new(url.parse().unwrap());
    let (app, old, new) = (id("demo"), &old, &new);
    let release = |r: &Release| r.record().release.clone();

    let usage = server.usage().unwrap();
    assert_eq!(usage.releases.len(), 2);
    assert_eq!(usage.policy.keep_newest, 1);
    server.set_pinned(&app, &release(old), true).unwrap();
    assert!(machine.store.is_pinned(&old.into()));
    let error = server.remove(&app, &release(old)).unwrap_err();
    assert_eq!(error.kind, Kind::Busy);
    assert!(error.message.contains("pinned"), "{error}");
    server.set_pinned(&app, &release(old), false).unwrap();

    let planned = server.clean(true).unwrap();
    assert!(planned.dry_run && machine.blob(old).exists());
    let cleaned = server.clean(false).unwrap();
    assert_eq!(cleaned.releases, planned.releases);
    assert!(!machine.blob(old).exists() && machine.blob(new).exists());
    server.remove(&app, &release(new)).unwrap();
    assert!(!machine.record_dir(new).exists());
    assert_eq!(
        server.remove(&app, &release(new)).unwrap_err().kind,
        Kind::NotFound
    );

    let log = done(&machine);
    let changes: Vec<_> = log
        .iter()
        .map(|entry| entry["change"].as_str().unwrap())
        .collect();
    assert_eq!(changes, ["pin", "unpin", "clean", "remove"]);
    assert_eq!(log[2]["expired"][0]["release"], release(old).as_str());
    assert_eq!(log[3]["login"], Value::Null);
    let all = self::log(&machine);
    let removals: Vec<_> = all.iter().filter(|e| e["change"] == "remove").collect();
    let states: Vec<_> = removals
        .iter()
        .map(|e| e["state"].as_str().unwrap())
        .collect();
    // Pinned, removed, and not there any more.
    assert_eq!(
        states,
        ["begun", "failed", "begun", "done", "begun", "failed"]
    );
    assert!(removals[1]["error"].as_str().unwrap().contains("pinned"));
    assert_eq!(removals[1]["begun"], removals[0]["time"]);

    // If it can't be written down, it doesn't happen.
    let path = machine.store.root().join("changes.log");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let error = server.remove(&app, &release(old)).unwrap_err();
    assert_eq!(error.kind, Kind::Unreachable);
    assert!(machine.record_dir(old).exists());
    for body in [
        "",
        "{}",
        "{\"dry_run\":1}",
        "{\"dry_run\":false,\"force\":true}",
        "[true]",
    ] {
        let address = url.trim_start_matches("http://").parse().unwrap();
        assert_eq!(
            change(address, "/v1/storage/clean", JSON, body.as_bytes()).status,
            400
        );
    }
}

/// Sends a report with this id and a file of `bytes` bytes for a release.
fn send_report(address: SocketAddr, release: &Release, run: &str, bytes: usize) -> Answer {
    let mut record = run_json(release);
    record["run"] = json!(run);
    record["files"] = json!([{"path": "a", "bytes": bytes}]);
    let path = path_of(release).replace(RUN, run);
    let answer = change(address, &path, REPORT, &report(&record, &vec![b'x'; bytes]));
    // So that the order in time is clear.
    std::thread::sleep(Duration::from_millis(5));
    answer
}

fn run_ids(store: &Store) -> Vec<String> {
    let mut ids: Vec<_> = store
        .runs()
        .unwrap()
        .iter()
        .map(|r| r.run.to_string())
        .collect();
    ids.sort();
    ids
}

#[test]
fn the_oldest_reports_make_room_for_new_ones() {
    let machine = Machine::new();
    let store = &machine.store;
    let [kept, other] = [b"a", b"b"].map(|data| machine.publish("demo", "Release", data));
    let address = machine.serve_openly();
    let policy = store.root().join("policy.toml");
    fs::write(&policy, "max_reports = 2\n").unwrap();
    store.set_pinned(&(&kept).into(), true).unwrap();
    // The ids say nothing about the age.
    for (release, run) in [(&kept, "z1"), (&other, "y2"), (&other, "x3")] {
        assert_eq!(send_report(address, release, run, 10).status, 200);
    }
    assert_eq!(run_ids(store), ["x3", "z1"]);
    let last = done(&machine).pop().unwrap();
    assert_eq!(
        (&last["run"], &last["pushed_out"]),
        (&json!("x3"), &json!(["y2"]))
    );

    // Only those of pinned releases are left, so the new one has to stay away.
    store.set_pinned(&(&other).into(), true).unwrap();
    let answer = send_report(address, &other, "w4", 10);
    assert_eq!(answer.status, 400);
    assert!(answer.text().contains("max_reports"), "{}", answer.text());
    assert_eq!(run_ids(store), ["x3", "z1"]);

    // By size.
    store.set_pinned(&(&other).into(), false).unwrap();
    fs::write(&policy, "max_reports_mb = 1\n").unwrap();
    for run in ["w4", "v5"] {
        assert_eq!(send_report(address, &other, run, 600_000).status, 200);
    }
    assert_eq!(run_ids(store), ["v5", "z1"]);
    // One that never fits is refused before it is sent.
    let head = format!(
        "POST {} HTTP/1.1\r\nHost: {address}\r\nRampe-Request: 1\r\nContent-Type: {REPORT}\r\nContent-Length: 2000000\r\nConnection: close\r\n\r\n",
        path_of(&other)
    );
    let answer = raw(address, head.as_bytes());
    assert_eq!(answer.status, 400);
    assert!(answer.text().contains("no room"), "{}", answer.text());
    assert_eq!(run_ids(store), ["v5", "z1"]);
}

#[test]
fn reports_push_no_release_out() {
    let machine = Machine::new();
    for data in [b"a", b"b", b"c"] {
        machine.publish("demo", "Release", data);
    }
    let address = machine.serve_openly();
    let release = machine.publish("demo", "Release", b"d");
    let before = machine.store.usage().unwrap();
    assert_eq!((before.reports, before.runs), (0, 0));
    assert_eq!(send_report(address, &release, "r1", 2_000_000).status, 200);
    let usage = machine.store.usage().unwrap();
    assert!(usage.reports > 2_000_000 && usage.runs == usage.reports);
    assert!(usage.total > before.total + 2_000_000);

    let policy = rampe_core::cleanup::Policy {
        max_total_mb: 1,
        ..Default::default()
    };
    let now = "2026-12-22T00:00:00Z".parse().unwrap();
    let cleaned = machine.store.clean(&policy, now, true).unwrap();
    assert!(
        cleaned.releases.iter().all(|d| d.keep),
        "{:?}",
        cleaned.releases
    );
    assert!(!cleaned.over_limit);
}

#[test]
fn only_a_few_reports_arrive_at_once() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let limits = Limits {
        reports: 1,
        ..Limits::default()
    };
    let address = machine.serve_as(Access::Unauthenticated, |server| server.with_limits(limits));
    let mut slow = TcpStream::connect(address).unwrap();
    let head = format!(
        "POST {} HTTP/1.1\r\nHost: {address}\r\nRampe-Request: 1\r\nContent-Type: {REPORT}\r\nContent-Length: 1000\r\n\r\n",
        path_of(&release)
    );
    slow.write_all(head.as_bytes()).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    // Not a client error, so launchers try again later.
    assert_eq!(send_report(address, &release, "r1", 1).status, 503);
    drop(slow);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(send_report(address, &release, "r1", 1).status, 200);
}

#[test]
#[cfg(target_os = "linux")] // Elsewhere no file is always full.
fn a_full_disk_hides_no_change() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let path = machine.store.root().join("changes.log");
    std::os::unix::fs::symlink("/dev/full", path).unwrap();
    let base = format!("/v1/releases/demo/{}", release.record().release);
    for (path, body) in [
        (format!("{base}/remove"), "{}"),
        (format!("{base}/pinned"), "{\"pinned\":true}"),
        ("/v1/storage/clean".to_owned(), "{\"dry_run\":false}"),
    ] {
        assert_eq!(change(address, &path, JSON, body.as_bytes()).status, 500);
    }
    assert_eq!(send_report(address, &release, "r1", 1).status, 500);
    let name = ReleaseRef::from(&release);
    let body = report(&run_json(&release), b"file");
    let length = body.len() as u64;
    let kept = machine
        .store
        .receive_report(&name, &id(RUN), None, length, &body[..]);
    assert!(kept.unwrap().new);
    let answer = change_note(address, &release, &json!({"note": "brighter"}));
    assert_eq!(answer.status, 500);
    let run = machine.store.run(RUN).unwrap();
    assert_eq!(run.note.as_deref(), Some("too dark"));
    fs::remove_dir_all(machine.store.run_dir(&run.run)).unwrap();
    assert!(machine.record_dir(&release).exists() && machine.blob(&release).exists());
    assert!(!machine.store.is_pinned(&(&release).into()));
    assert!(machine.store.runs().unwrap().is_empty());
}

#[test]
fn a_whole_id_means_that_run() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    for run in ["times", "times2"] {
        assert_eq!(send_report(address, &release, run, 1).status, 200);
    }
    assert_eq!(machine.store.run("times").unwrap().run, id("times"));
    assert_eq!(machine.store.run("times2").unwrap().run, id("times2"));
    assert_eq!(machine.store.run("time").unwrap_err().kind, Kind::Invalid);
}

#[test]
fn what_a_launcher_cannot_send_as_it_is_still_arrives() {
    let machine = Machine::new();
    machine.publish("demo", "First", b"data");
    let launcher = Launcher::new(&machine, machine.serve_openly());
    let run = launcher.run(false).run;
    // As a launcher left it that didn't have these limits.
    let dir = launcher.store.run_dir(&run);
    fs::create_dir(dir.join("files/.git")).unwrap();
    fs::write(dir.join("files/.git/config"), "[core]").unwrap();
    let path = dir.join("run.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["outcome"] = json!({"status": "failed", "error": "\u{1b}".repeat(5000)});
    record["files"] = json!([{"path": ".git/config", "bytes": 6}]);
    record["files_dropped"] = json!([{"path": "a\nb", "bytes": 1}]);
    fs::write(&path, record.to_string()).unwrap();
    let sent = launcher.store.send_report(&run).unwrap();
    assert!(
        matches!(sent.report, Sending::Sent { .. }),
        "{:?}",
        sent.report
    );
    let there = machine.store.run(run.as_str()).unwrap();
    assert!(there.files.is_empty());
    let dropped: Vec<_> = there
        .files_dropped
        .iter()
        .map(|f| f.path.as_str())
        .collect();
    assert_eq!(dropped, ["a\u{fffd}b", ".git/config"]);
}

fn change_note(address: SocketAddr, release: &Release, note: &Value) -> Answer {
    let path = format!("{}/note", path_of(release));
    change(address, &path, NOTE, note.to_string().as_bytes())
}

/// The stored record as it is on disk.
fn stored(store: &Store, run: &str) -> Value {
    let path = store.run_dir(&id(run)).join("run.json");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn a_note_follows_its_report_and_changes_nothing_else() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address = machine.serve(Access::logins(vec![LOGIN.into()]).unwrap());
    let send = |path: &str, content_type: &str, body: &[u8]| {
        let headers = [
            "Rampe-Request: 1",
            &format!("Tailscale-User-Login: {LOGIN}"),
            &format!("Content-Type: {content_type}"),
        ];
        post(address, path, &headers, body)
    };
    let mut run = run_json(&release);
    run["note"] = Value::Null;
    let answer = send(&path_of(&release), REPORT, &report(&run, b"file"));
    let answer: Value = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(answer, json!({"done": true, "new": true}));
    let before = stored(&machine.store, RUN);
    assert_eq!(before["received"]["note"], Value::Null);
    let dir = machine.store.run_dir(&id(RUN));
    // What a crash in the middle of an earlier note would leave.
    fs::write(dir.join("run.json.0a1b2c3d"), "{\"run\": \"2026").unwrap();

    let path = format!("{}/note", path_of(&release));
    let note = |text: &str, second: u32| {
        let written = format!("2026-12-22T11:00:{second:02}Z");
        let body = json!({"note": text, "written": written}).to_string();
        send(&path, NOTE, body.as_bytes())
    };
    let answer = note("the path reads well\n", 10);
    assert_eq!(
        (answer.status, &*answer.text()),
        (200, "{\"done\":true}"),
        "{}",
        answer.head
    );
    let first = machine.store.run(RUN).unwrap();
    assert_eq!(first.note.as_deref(), Some("the path reads well"));
    let arrived = first.received.unwrap().note.unwrap();
    assert_eq!(arrived.login.as_deref(), Some(LOGIN));
    // Only what is about the note differs.
    let mut after = stored(&machine.store, RUN);
    for field in ["note", "note_written"] {
        after[field] = before[field].clone();
    }
    after["received"]["note"] = Value::Null;
    assert_eq!(after, before);
    assert_eq!(fs::read(dir.join("output.log")).unwrap(), b"log");
    assert_eq!(fs::read(dir.join("files/saves/one.txt")).unwrap(), b"file");
    assert_eq!(count(&dir), 4);

    // The same again is no change, and an earlier one that comes late doesn't win.
    let lines = log(&machine).len();
    assert_eq!(note("the path reads well", 10).status, 200);
    let late = note("the path", 9);
    assert_eq!((late.status, late.text().contains("later")), (400, true));
    let body = json!({"note": "from before notes had times"}).to_string();
    assert_eq!(send(&path, NOTE, body.as_bytes()).status, 400);
    assert_eq!(log(&machine).len(), lines);
    let same = machine.store.run(RUN).unwrap();
    assert_eq!(same.note.as_deref(), Some("the path reads well"));
    assert_eq!(same.received.unwrap().note.unwrap(), arrived);

    // The longest there can be, then none.
    let longest = "\u{1f33f}".repeat(65_536);
    assert_eq!(note(&longest, 11).status, 200);
    assert_eq!(
        machine.store.run(RUN).unwrap().note.as_ref(),
        Some(&longest)
    );
    assert_eq!(note("", 12).status, 200);
    let removed = machine.store.run(RUN).unwrap();
    assert_eq!(removed.note, None);
    assert!(removed.received.unwrap().note.unwrap().at > arrived.at);

    // The report is what counts, also when its release is gone.
    machine.store.remove(&(&release).into()).unwrap();
    assert_eq!(note("still here", 13).status, 200);
    let entries = done(&machine);
    let notes: Vec<_> = entries.iter().filter(|e| e["change"] == "note").collect();
    assert_eq!(notes.len(), 4);
    assert_eq!(
        (&notes[0]["run"], &notes[0]["login"]),
        (&json!(RUN), &json!(LOGIN))
    );
    // The log says that there was one, not what it says.
    let log = fs::read_to_string(machine.store.root().join("changes.log")).unwrap();
    assert!(!log.contains("the path"));
}

#[test]
fn bad_notes_change_nothing() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let other = machine.publish("demo", "Second", b"more");
    machine.publish("clock", "Third", b"else");
    let address = machine.serve_openly();
    let body = report(&run_json(&release), b"file");
    let good = path_of(&release);
    assert_eq!(change(address, &good, REPORT, &body).status, 200);

    // A run of this machine.
    let local = machine.store.trusted(&id("local")).unwrap();
    let build = machine.store.prepare(&local, &release, &Target::current());
    let request = run::Request {
        note: Some("mine".into()),
        ..run::Request::default()
    };
    let running = run::start(&machine.store, build.unwrap(), request, None).unwrap();
    let own = running.wait(&AtomicBool::new(false)).unwrap().run;
    let before = [RUN, own.as_str()].map(|run| stored(&machine.store, run));
    let lines = log(&machine).len();
    let check = |what: &str, answer: Answer, status: u16, reason: &str| {
        assert_eq!(answer.status, status, "{what}: {}", answer.text());
        assert!(answer.text().contains(reason), "{what}: {}", answer.text());
        let after = [RUN, own.as_str()].map(|run| stored(&machine.store, run));
        assert_eq!(after, before, "{what}");
        assert_eq!(log(&machine).len(), lines, "{what}");
        assert_eq!(count(&machine.store.root().join("runs")), 2, "{what}");
    };

    let fine = br#"{"note":"brighter","written":"2030-01-01T00:00:00Z"}"#;
    let id_of = |r: &Release| r.record().release.to_string();
    let (this, second) = (id_of(&release), id_of(&other));
    for (path, status, reason) in [
        (
            good.replace(RUN, "20261222-101530-ffffff"),
            404,
            "no report",
        ),
        (good.replace(RUN, own.as_str()), 400, "another run"),
        (good.replace(&this, &second), 400, "another run"),
        (good.replace("demo", "clock"), 400, "another run"),
        (good.replace(&this, "r1"), 400, "another run"),
        // Nothing in a path is decoded or tidied up.
        (good.replace("demo", "%64emo"), 404, ""),
        (good.replace(RUN, "%2e%2e"), 404, ""),
        (good.replace(RUN, ".."), 404, ""),
        (good.replace(RUN, &format!("{RUN}%00")), 404, ""),
        (good.replace(RUN, &format!("x/../{RUN}")), 415, ""),
        (good.replace("/runs/", "//runs/"), 404, ""),
        (good.replace("/v1/", "/v1/../v1/"), 404, ""),
        (
            good.replace("/v1/releases/", "/v1/releases/local/"),
            404,
            "",
        ),
        (good.replace(RUN, &RUN.replace('d', "D")), 404, ""),
    ] {
        let path = format!("{path}/note");
        check(&path, change(address, &path, NOTE, fine), status, reason);
    }
    for path in [
        format!("{good}/note/"),
        format!("{good}/note/more"),
        format!("{good}/%6eote"),
        format!("{good}/notes"),
        format!("{good}/NOTE"),
    ] {
        check(&path, change(address, &path, NOTE, fine), 415, "");
        check(&path, change(address, &path, JSON, fine), 404, "");
    }

    let path = format!("{good}/note");
    let text = |text: &str| json!({"note": text}).to_string().into_bytes();
    let bodies: [(Vec<u8>, &str); 20] = [
        (text(&"n".repeat(65_537)), "longer than"),
        (text(&"\u{1f33f}".repeat(65_537)), "longer than"),
        (vec![b' '; 300_000], "bytes are more"),
        (text("\u{1b}[2J"), "control characters"),
        (text("\u{9b}2J"), "control characters"),
        (text("a\r\nb"), "control characters"),
        (b"".to_vec(), "can't read"),
        (b"brighter".to_vec(), "can't read"),
        (b"\"brighter\"".to_vec(), "can't read"),
        (b"{}".to_vec(), "can't read"),
        (br#"{"note":null}"#.to_vec(), "can't read"),
        (br#"{"note":["brighter"]}"#.to_vec(), "can't read"),
        // The right values in the right order, but no object.
        (br#"["brighter",null]"#.to_vec(), "not a JSON object"),
        (
            br#" ["brighter","2026-12-22T12:00:00Z"]"#.to_vec(),
            "not a JSON object",
        ),
        (br#"[{"note":"brighter"}]"#.to_vec(), "not a JSON object"),
        (br#"{"note":"a","note":"b"}"#.to_vec(), "can't read"),
        (br#"{"note":"a"} {"note":"b"}"#.to_vec(), "can't read"),
        (br#"{"note":"a","written":"soon"}"#.to_vec(), "can't read"),
        (
            br#"{"note":"a","outcome":{"status":"lost"}}"#.to_vec(),
            "can't read",
        ),
        (b"{\"note\":\"\xff\"}".to_vec(), "can't read"),
    ];
    for (body, reason) in &bodies {
        let what: String = String::from_utf8_lossy(body).chars().take(60).collect();
        check(&what, change(address, &path, NOTE, body), 400, reason);
    }

    // The headers are in `other_sites_cannot_change_anything` too, but there is no report there.
    let ours = "Rampe-Request: 1";
    let typed = format!("Content-Type: {NOTE}");
    let shapes: [(&[&str], u16); 8] = [
        (&[&typed], 403),
        (&["Rampe-Request: 2", &typed], 403),
        (&[ours, ours, &typed], 403),
        (&[ours], 415),
        (&[ours, "Content-Type: application/json"], 415),
        (
            &[
                ours,
                "Content-Type: application/x-rampe-note+json; charset=utf-8",
            ],
            415,
        ),
        (&[ours, &typed, "Origin: null"], 403),
        (&[ours, &typed, "Sec-Fetch-Site: none"], 403),
    ];
    for (shape, status) in shapes {
        let answer = post(address, &path, shape, fine);
        check(&format!("{shape:?}"), answer, status, "");
    }
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n{ours}\r\n{typed}\r\n"
    );
    let chunked = format!("{head}Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n");
    check("no length", raw(address, chunked.as_bytes()), 411, "");
    let huge = format!("{head}Content-Length: 99999999999\r\n\r\n");
    check(
        "a huge length",
        raw(address, huge.as_bytes()),
        400,
        "bytes are more",
    );
    let answer = send(address, "GET", &path, &[]);
    check("reading", answer, 404, "");

    assert_eq!(change(address, &path, NOTE, fine).status, 200);
}

/// Otherwise the launcher only sees a broken connection, and tries that again and again.
#[test]
fn the_reason_arrives_while_a_large_report_is_on_its_way() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let mut run = run_json(&release);
    run["note"] = json!("\u{1b}[2J");
    // More than the system holds for a connection.
    let body = report(&run, &vec![b'x'; 30_000_000]);
    let answer = change(address, &path_of(&release), REPORT, &body);
    assert_eq!(answer.status, 400);
    assert!(
        answer.text().contains("control characters"),
        "{}",
        answer.text()
    );
    assert_eq!(count(&machine.store.root().join("runs")), 0);
}

#[test]
fn a_run_may_be_called_like_a_part_of_the_path() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    for run in ["runs", "note"] {
        assert_eq!(send_report(address, &release, run, 1).status, 200, "{run}");
        let path = format!("{}/note", path_of(&release).replace(RUN, run));
        let answer = change(address, &path, NOTE, br#"{"note":"hello"}"#);
        assert_eq!(answer.status, 200, "{run}: {}", answer.text());
        let kept = machine.store.run(run).unwrap();
        assert_eq!(kept.note.as_deref(), Some("hello"));
    }
}

/// Changes a stored record by hand.
fn patch(store: &Store, run: &Id, change: impl FnOnce(&mut Value)) {
    let mut record = stored(store, run.as_str());
    change(&mut record);
    let path = store.run_dir(run).join("run.json");
    fs::write(path, record.to_string()).unwrap();
}

fn is_sent(sending: &Sending) -> bool {
    matches!(sending, Sending::Sent { .. })
}

#[test]
fn a_note_arrives_however_late_it_is_written() {
    let machine = Machine::new();
    machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let mut launcher = Launcher::new(&machine, address);
    let run = launcher.run(false).run;
    let note_there = || machine.store.run(run.as_str()).unwrap().note;

    // Written before the report went: they go together.
    let noted = launcher.store.set_note(&run, "with it").unwrap();
    assert!(noted.is_waiting());
    let sent = launcher.store.send_waiting(&lab()).unwrap().remove(0);
    assert!(is_sent(&sent.report) && is_sent(&sent.note_report));
    assert_eq!(note_there().as_deref(), Some("with it"));
    assert_eq!(done(&machine).len(), 1);
    assert!(!sent.is_waiting());

    // Later, more than once, and with the server away in between.
    launcher.store.set_note(&run, "second").unwrap();
    let sent = launcher.store.send_waiting_run(&run).unwrap();
    assert!(is_sent(&sent.note_report), "{:?}", sent.note_report);
    assert_eq!(note_there().as_deref(), Some("second"));
    let nobody = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    launcher.move_source(nobody);
    launcher.store.set_note(&run, "third").unwrap();
    let tried = launcher.store.send_waiting(&lab()).unwrap().remove(0);
    assert!(is_sent(&tried.report));
    assert!(
        matches!(tried.note_report, Sending::Failed { retry: true, .. }),
        "{:?}",
        tried.note_report
    );
    launcher.store.set_note(&run, "").unwrap();
    launcher.move_source(address);
    let sent = launcher.store.send_waiting(&lab()).unwrap().remove(0);
    assert!(is_sent(&sent.note_report));
    assert_eq!(note_there(), None);
    assert!(launcher.store.send_waiting(&lab()).unwrap().is_empty());
    let saved = launcher.store.set_note(&run, " ").unwrap();
    assert!(is_sent(&saved.note_report), "nothing has changed");

    // An attempt that looked like a failure had brought the report, with the note of that time.
    patch(&launcher.store, &run, |record| {
        let at = "2026-12-22T10:00:00Z";
        record["report"] = json!({"state": "failed", "at": at, "reason": "?", "retry": true});
    });
    launcher.store.set_note(&run, "fourth").unwrap();
    let sent = launcher.store.send_waiting(&lab()).unwrap().remove(0);
    assert!(is_sent(&sent.report) && is_sent(&sent.note_report));
    assert_eq!(note_there().as_deref(), Some("fourth"));

    // Written with an older launcher, which left it here.
    patch(&launcher.store, &run, |record| {
        record["note"] = json!("fifth");
        let fields = record.as_object_mut().unwrap();
        fields.remove("note_report");
        fields.remove("note_written");
    });
    patch(&machine.store, &run, |record| {
        record["note"] = Value::Null;
        record.as_object_mut().unwrap().remove("note_written");
        record["received"].as_object_mut().unwrap().remove("note");
    });
    let sent = launcher.store.send_waiting(&lab()).unwrap().remove(0);
    assert!(is_sent(&sent.note_report), "{:?}", sent.note_report);
    assert_eq!(note_there().as_deref(), Some("fifth"));
    assert!(launcher.store.send_waiting(&lab()).unwrap().is_empty());

    // The clock was set back.
    patch(&launcher.store, &run, |record| {
        record["note_written"] = json!("2090-01-01T00:00:00Z");
    });
    for text in ["sixth", "seventh"] {
        launcher.store.set_note(&run, text).unwrap();
        launcher.store.send_waiting_run(&run).unwrap();
        assert_eq!(note_there().as_deref(), Some(text));
    }

    // Cleaned up there: said so, and both go again when somebody asks for it.
    fs::remove_dir_all(machine.store.run_dir(&run)).unwrap();
    launcher.store.set_note(&run, "eighth").unwrap();
    let tried = launcher.store.send_waiting(&lab()).unwrap().remove(0);
    let Sending::Failed {
        retry: false,
        reason,
        ..
    } = &tried.note_report
    else {
        panic!("{:?}", tried.note_report);
    };
    assert!(reason.contains("not there any more"), "{reason}");
    assert!(launcher.store.send_waiting(&lab()).unwrap().is_empty());
    let sent = launcher.store.send_report(&run).unwrap();
    assert!(is_sent(&sent.note_report));
    assert_eq!(note_there().as_deref(), Some("eighth"));
}

#[test]
fn a_note_stays_where_the_report_stays() {
    let machine = Machine::new();
    machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let mut launcher = Launcher::new(&machine, address);
    let kept = launcher.run(true).run;
    let noted = launcher.store.set_note(&kept, "mine").unwrap();
    assert_eq!(noted.note_report, Sending::Off);
    assert!(launcher.store.send_waiting(&lab()).unwrap().is_empty());

    // Reports were switched off after this one had gone.
    let run = launcher.run(false).run;
    launcher.store.send_waiting(&lab()).unwrap();
    let path = launcher.store.root().join("sources/lab.toml");
    let config = fs::read_to_string(&path).unwrap();
    let mut noted = launcher.store.set_note(&run, "before").unwrap();
    assert_eq!(noted.note_report, Sending::Unsent);
    fs::write(&path, config.replace("reports = true", "reports = false")).unwrap();
    assert!(launcher.store.send_waiting(&lab()).unwrap().is_empty());
    launcher.store.send_waiting_run(&run).unwrap();
    noted = launcher.store.set_note(&run, "after").unwrap();
    assert_eq!(noted.note_report, Sending::Off);
    launcher.store.send_waiting_run(&run).unwrap();
    let there = machine.store.run(run.as_str()).unwrap();
    assert_eq!(there.note.as_deref(), Some("fine"));
    // Until somebody says so.
    launcher.store.send_report(&run).unwrap();
    let there = machine.store.run(run.as_str()).unwrap();
    assert_eq!(there.note.as_deref(), Some("after"));

    // Another server under the same name gets nothing.
    fs::write(&path, config).unwrap();
    launcher.store.set_note(&run, "secret").unwrap();
    let other = Machine::new();
    launcher.linked = other.linked("lab", other.serve_openly());
    launcher.move_source(
        launcher.linked.url.as_str()[7..]
            .trim_end_matches('/')
            .parse()
            .unwrap(),
    );
    let tried = launcher.store.send_waiting(&lab()).unwrap().remove(0);
    assert!(matches!(
        tried.note_report,
        Sending::Failed { retry: false, .. }
    ));
    launcher.store.remove_source(&lab()).unwrap();
    let tried = launcher.store.send_report(&run).unwrap();
    let Sending::Failed { reason, .. } = &tried.note_report else {
        panic!("{:?}", tried.note_report);
    };
    assert_eq!(reason, "the source is gone");
}

#[test]
fn nothing_says_it_will_be_sent_when_it_will_not() {
    let machine = Machine::new();
    machine.publish("demo", "First", b"data");
    let launcher = Launcher::new(&machine, machine.serve_openly());
    let run = launcher.run(false).run;
    launcher.store.send_waiting(&lab()).unwrap();
    let at = "2026-12-22T10:00:00Z";
    let states = [
        json!({"state": "unsent"}),
        json!({"state": "failed", "at": at, "reason": "?", "retry": true}),
        json!({"state": "server-too-old", "at": at, "reason": "?"}),
        // From before notes could follow.
        Value::Null,
    ];
    let path = launcher.store.root().join("sources/lab.toml");
    let config = fs::read_to_string(&path).unwrap();
    let off = config.replace("reports = true", "reports = false");
    for state in states {
        patch(&launcher.store, &run, |record| {
            record["note"] = json!("too dark");
            match state {
                Value::Null => {
                    let fields = record.as_object_mut().unwrap();
                    fields.remove("note_report");
                    fields.remove("note_written");
                }
                _ => record["note_report"] = state.clone(),
            }
        });
        let look = || launcher.store.run(run.as_str()).unwrap();
        let due = || {
            let due = launcher.store.runs_to_send(&lab(), Effort::TooOldToo);
            due.unwrap().len()
        };
        assert_ne!(look().note_report, Sending::Off, "{state}");
        assert_eq!(due(), 1, "{state}");
        for gone in [false, true] {
            match gone {
                true => fs::remove_file(&path).unwrap(),
                false => fs::write(&path, &off).unwrap(),
            }
            assert_eq!(look().note_report, Sending::Off, "{state}");
            assert!(is_sent(&look().report) && !look().is_waiting(), "{state}");
            assert_eq!(due(), 0, "{state}");
        }
        // Nothing was forgotten when it is switched on again.
        fs::write(&path, &config).unwrap();
        assert_ne!(look().note_report, Sending::Off, "{state}");
    }
    launcher.store.set_note(&run, "too bright").unwrap();
    let sent = launcher.store.send_waiting(&lab()).unwrap();
    assert!(is_sent(&sent[0].note_report), "{:?}", sent[0].note_report);

    // The same for a report that hasn't gone.
    let run = launcher.run(false).run;
    fs::write(&path, &off).unwrap();
    let look = || launcher.store.run(run.as_str()).unwrap();
    assert_eq!(look().report, Sending::Off);
    fs::write(&path, &config).unwrap();
    assert_eq!(look().report, Sending::Unsent);
}

#[test]
fn a_run_that_the_server_fails_with_does_not_stop_the_others() {
    let machine = Machine::new();
    machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let mut launcher = Launcher::new(&machine, address);
    let runs = [0; 3].map(|_| launcher.run(false).run);
    let newest = runs[2].clone();
    let fails = Arc::new(AtomicBool::new(true));
    let front = {
        let (newest, fails) = (newest.to_string(), fails.clone());
        Front::start(address, Duration::ZERO, move |line| {
            let bad = line.contains(&newest) && fails.load(Ordering::SeqCst);
            bad.then_some("500 Internal Server Error")
        })
    };
    launcher.move_source(front.address);
    let names = |tried: &[RunRecord]| -> Vec<Id> { tried.iter().map(|r| r.run.clone()).collect() };
    let tried = launcher.store.send_waiting(&lab()).unwrap();
    assert_eq!(names(&tried).len(), 3);
    assert_eq!(names(&tried)[0], newest);
    assert!(matches!(
        tried[0].report,
        Sending::Failed { retry: true, .. }
    ));
    assert!(tried[1..].iter().all(|r| is_sent(&r.report)));

    // It is not forgotten, but others go first.
    let latest = launcher.run(false).run;
    let tried = launcher.store.send_waiting(&lab()).unwrap();
    assert_eq!(names(&tried), [latest, newest.clone()]);
    fails.store(false, Ordering::SeqCst);
    let tried = launcher.store.send_waiting(&lab()).unwrap();
    assert_eq!(names(&tried), std::slice::from_ref(&newest));
    assert_eq!(machine.store.runs().unwrap().len(), 4);

    // The same for notes.
    fails.store(true, Ordering::SeqCst);
    for run in &runs {
        launcher.store.set_note(run, "too dark").unwrap();
    }
    let tried = launcher.store.send_waiting(&lab()).unwrap();
    let sent = tried.iter().filter(|r| is_sent(&r.note_report)).count();
    assert_eq!((tried.len(), sent), (3, 2));

    // But when nobody is there, one attempt is enough.
    for answer in ["502 Bad Gateway", "503 Service Unavailable"] {
        for run in &runs {
            launcher.store.set_note(run, answer).unwrap();
        }
        let away = Front::start(address, Duration::ZERO, move |_| Some(answer));
        launcher.move_source(away.address);
        assert_eq!(launcher.store.send_waiting(&lab()).unwrap().len(), 1);
        assert_eq!(away.asked("POST"), 1);
    }
}

#[test]
fn a_wrong_clock_does_not_decide_for_ever() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let mut run = run_json(&release);
    let soon = |seconds: i64| {
        let seconds = jiff::SignedDuration::from_secs(seconds);
        jiff::Timestamp::now().checked_add(seconds).unwrap()
    };
    let note = |text: &str, written: jiff::Timestamp| {
        let note = json!({"note": text, "written": written});
        change_note(address, &release, &note).status
    };
    let kept = || machine.store.run(RUN).unwrap();
    let far = "9999-12-30T00:00:00Z";
    run["note_written"] = json!(far);
    let body = report(&run, b"file");
    let path = path_of(&release);
    assert_eq!(change(address, &path, REPORT, &body).status, 200);
    // It counts as written when it arrived, so the next one is later and an old one is not.
    assert!(kept().note_written.unwrap() <= jiff::Timestamp::now());
    assert_eq!(note("from a while ago", soon(-3600)), 400);
    assert_eq!(note("from the right clock", soon(0)), 200);
    assert_eq!(note("from the wrong one", far.parse().unwrap()), 200);
    assert_eq!(kept().note.as_deref(), Some("from the wrong one"));
    assert!(kept().note_written.unwrap() <= jiff::Timestamp::now());
    assert_eq!(note("from a while ago", soon(-3600)), 400);
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(note("from the right one again", soon(0)), 200);

    // Clocks are never quite the same. A little ahead is as good as right.
    assert_eq!(note("a minute ahead", soon(60)), 200);
    assert_eq!(note("before that", soon(30)), 400);
    assert_eq!(note("after that", soon(61)), 200);
    assert_eq!(kept().note.as_deref(), Some("after that"));

    // One that was kept before this was looked at doesn't hold others up either.
    patch(&machine.store, &id(RUN), |record| {
        record["note_written"] = json!(far);
    });
    assert_eq!(note("at last", soon(0)), 200);
    assert_eq!(kept().note.as_deref(), Some("at last"));
}

#[test]
fn notes_at_the_same_moment_leave_one_of_them() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let body = report(&run_json(&release), b"file");
    let path = path_of(&release);
    assert_eq!(change(address, &path, REPORT, &body).status, 200);
    let before = stored(&machine.store, RUN);
    let now = jiff::Timestamp::now();
    for (round, step) in [(0, 0), (1, 1)] {
        let barrier = Barrier::new(4);
        let answers: Vec<_> = std::thread::scope(|scope| {
            let send = |at: u64| {
                let written = now + Duration::from_millis(round * 100 + at * step);
                let note = json!({"note": format!("{round} {at}"), "written": written});
                let (barrier, release) = (&barrier, &release);
                scope.spawn(move || {
                    barrier.wait();
                    change_note(address, release, &note)
                })
            };
            let all: Vec<_> = (0..4).map(send).collect();
            all.into_iter().map(|t| t.join().unwrap()).collect()
        });
        for answer in &answers {
            let late = answer.status == 400 && answer.text().contains("later note");
            assert!(answer.status == 200 || step == 1 && late, "{}", answer.head);
        }
        let mut after = stored(&machine.store, RUN);
        let note = after["note"].as_str().unwrap().to_owned();
        match step {
            // As good as each other, but whole and only one.
            0 => assert!((0..4).any(|at| note == format!("0 {at}")), "{note}"),
            _ => assert_eq!(note, "1 3"),
        }
        for field in ["note", "note_written"] {
            after[field] = before[field].clone();
        }
        after["received"]["note"] = before["received"]["note"].clone();
        assert_eq!(after, before);
    }
    assert_eq!(count(&machine.store.run_dir(&id(RUN))), 3);
    let begun = log(&machine)
        .iter()
        .filter(|e| e["state"] == "begun")
        .count();
    let ended = log(&machine)
        .iter()
        .filter(|e| e["state"] != "begun")
        .count();
    assert_eq!(begun, ended);
}

#[test]
fn a_new_note_is_never_half_there() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let body = report(&run_json(&release), b"file");
    let name = ReleaseRef::from(&release);
    let store = &machine.store;
    store
        .receive_report(&name, &id(RUN), None, body.len() as u64, &body[..])
        .unwrap();
    let dir = store.run_dir(&id(RUN));
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                for entry in fs::read_dir(&dir).unwrap() {
                    let name = entry.unwrap().file_name();
                    let known = ["files", "output.log", "run.json"];
                    assert!(known.iter().any(|k| name == *k), "{name:?}");
                }
                store.run(RUN).unwrap();
            }
        });
        for at in 0..100 {
            let note = NoteRequest {
                note: format!("{at}"),
                written: Some(jiff::Timestamp::now()),
            };
            store.receive_note(&name, &id(RUN), None, &note).unwrap();
        }
        done.store(true, Ordering::Relaxed);
    });
    assert_eq!(count(&store.root().join("tmp")), 0);
}

#[test]
fn a_server_that_only_fails_to_hold_a_question_is_left_alone() {
    let machine = Machine::new();
    machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let mut launcher = Launcher::new(&machine, address);
    let works = Arc::new(AtomicBool::new(false));
    let front = {
        let works = works.clone();
        Front::start(address, Duration::ZERO, move |line| {
            let fails = line.contains("?after=") && !works.load(Ordering::SeqCst);
            fails.then_some("500 Internal Server Error")
        })
    };
    launcher.move_source(front.address);
    let mut follow = sync::Follow::new(launcher.linked.clone());
    let start = Instant::now();
    let mut results = Vec::new();
    for _ in 0..7 {
        results.push(follow.next(&launcher.store).is_ok());
    }
    // That it answers the short question each time doesn't make it well.
    assert_eq!(results, [true, false, true, false, true, false, true]);
    let rests = Duration::from_secs(1 + 2 + 4);
    assert!(start.elapsed() >= rests, "{:?}", start.elapsed());
    assert_eq!(front.asked("?after="), 3);
    assert_eq!(front.asked("GET /v1/releases"), 7);

    // It holds the question now, and then something is new.
    works.store(true, Ordering::SeqCst);
    let new = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_secs(1));
            machine.publish("demo", "Second", b"more");
        });
        // The files of a release are there a moment before it is, and that is an answer too.
        let mut answers = (0..3).map(|_| follow.next(&launcher.store).unwrap().new.len());
        answers.find(|new| *new > 0)
    });
    assert_eq!(new, Some(1));
    // All is well again, so the next rest is a short one.
    works.store(false, Ordering::SeqCst);
    assert!(follow.next(&launcher.store).is_err());
    let start = Instant::now();
    assert!(follow.next(&launcher.store).is_ok());
    assert!(start.elapsed() < Duration::from_secs(3));
}

/// Answers every request like this, after reading it.
fn always(answer: &'static str) -> SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 64 * 1024]);
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    address
}

#[test]
fn a_note_goes_when_its_server_has_been_updated() {
    let machine = Machine::new();
    machine.publish("demo", "First", b"data");
    let address = machine.serve_openly();
    let mut launcher = Launcher::new(&machine, address);
    let run = launcher.run(false).run;
    launcher.store.send_waiting(&lab()).unwrap();
    // What a server from before this route says to its content type, and to a path it doesn't know.
    for answer in [
        "HTTP/1.1 415 Unsupported Media Type\r\ncontent-type: text/plain\r\ncontent-length: 43\r\nconnection: close\r\n\r\nExpected the content type application/json.",
        "HTTP/1.1 404 Not Found\r\ncontent-type: text/plain\r\ncontent-length: 23\r\nconnection: close\r\n\r\nThere is nothing here.\n",
    ] {
        launcher.move_source(always(answer));
        launcher.store.set_note(&run, &answer[9..12]).unwrap();
        let tried = launcher.store.send_waiting(&lab()).unwrap().remove(0);
        let Sending::ServerTooOld { reason, .. } = &tried.note_report else {
            panic!("{:?}", tried.note_report);
        };
        assert!(reason.contains("older"), "{reason}");
        assert!(is_sent(&tried.report));
        // Not with everything that goes on, but once with each sync.
        assert!(!tried.is_waiting());
        assert!(launcher.store.send_waiting(&lab()).unwrap().is_empty());
        let again = launcher.store.send_all(&lab(), Effort::TooOldToo).unwrap();
        assert_eq!(again.len(), 1);
        assert!(matches!(again[0].note_report, Sending::ServerTooOld { .. }));
    }
    // One that says too little about a report has it all the same.
    launcher.move_source(always(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 13\r\nconnection: close\r\n\r\n{\"done\":true}",
    ));
    let second = launcher.run(false).run;
    let sent = launcher.store.send_waiting_run(&second).unwrap();
    assert!(is_sent(&sent.report) && is_sent(&sent.note_report));

    // Updated there. One sync is enough.
    launcher.move_source(address);
    assert!(launcher.store.send_waiting(&lab()).unwrap().is_empty());
    let sent = launcher.store.send_all(&lab(), Effort::TooOldToo).unwrap();
    assert_eq!(sent.len(), 1);
    assert!(is_sent(&sent[0].note_report));
    let more = launcher.store.send_all(&lab(), Effort::TooOldToo).unwrap();
    assert!(more.is_empty());
    let there = machine.store.run(run.as_str()).unwrap();
    assert_eq!(there.note.as_deref(), Some("404"));
}

#[test]
fn waiting_ends_with_the_note() {
    let machine = Machine::new();
    let release = machine.publish("demo", "First", b"data");
    let name = ReleaseRef::from(&release);
    let mut record = run_json(&release);
    record["note"] = Value::Null;
    let body = report(&record, b"file");
    let store = &machine.store;
    store
        .receive_report(&name, &id(RUN), None, body.len() as u64, &body[..])
        .unwrap();
    let note = |text: &str| {
        let note = NoteRequest {
            note: text.into(),
            written: Some(jiff::Timestamp::now()),
        };
        store.receive_note(&name, &id(RUN), None, &note).unwrap();
    };
    let wait = |since, ms| store.wait_for_note(&id(RUN), since, Some(Duration::from_millis(ms)));
    assert_eq!(wait(None, 0).unwrap_err().kind, Kind::Timeout);
    let first = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| wait(None, 20_000));
        std::thread::sleep(Duration::from_millis(500));
        note("one");
        waiting.join().unwrap().unwrap()
    });
    assert_eq!(first.note.as_deref(), Some("one"));
    let at = |run: RunRecord| run.received.unwrap().note.unwrap().at;
    // One that is here counts, unless somebody knows it already.
    assert_eq!(wait(None, 0).unwrap().note, first.note);
    let seen = at(first);
    assert_eq!(wait(Some(seen), 0).unwrap_err().kind, Kind::Timeout);
    note("two");
    let second = wait(Some(seen), 0).unwrap();
    assert_eq!(second.note.as_deref(), Some("two"));
    let seen = at(second);
    note("");
    assert_eq!(wait(Some(seen), 0).unwrap().note, None);
    assert_eq!(wait(None, 0).unwrap_err().kind, Kind::Timeout);
}

#[test]
fn a_note_written_while_the_report_is_on_its_way_follows() {
    let machine = Machine::new();
    machine.publish("demo", "First", b"data");
    let mut launcher = Launcher::new(&machine, machine.serve_openly());
    let run = launcher.run(false).run;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    launcher.move_source(listener.local_addr().unwrap());
    let store = Store::open(launcher.store.root()).unwrap();
    let writer = run.clone();
    let server = std::thread::spawn(move || {
        let mut asked = Vec::new();
        for text in ["one", "two"] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 64 * 1024];
            let mut read = stream.read(&mut request).unwrap();
            // The body comes after this.
            stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").unwrap();
            read += stream.read(&mut request[read..]).unwrap();
            asked.push(String::from_utf8_lossy(&request[..read]).into_owned());
            if text == "one" {
                store.set_note(&writer, text).unwrap();
            }
            let body = "{\"done\":true,\"new\":true}";
            let length = body.len();
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
            );
            stream.write_all(answer.as_bytes()).unwrap();
        }
        asked
    });
    let sent = launcher.store.send_waiting_run(&run).unwrap();
    assert!(is_sent(&sent.report) && is_sent(&sent.note_report));
    let asked = server.join().unwrap();
    assert!(asked[0].contains(REPORT) && asked[0].contains("\"note\":\"fine\""));
    assert!(asked[1].contains(NOTE) && asked[1].contains("{\"note\":\"one\""));
}
