//! What may be changed over the network, by whom, and what a report can't do.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use common::{Answer, LOGIN, Machine, id, raw, send};
use rampe_core::Kind;
use rampe_core::linked::Linked;
use rampe_core::model::{Id, Target};
use rampe_core::release::Release;
use rampe_core::report::{Sending, Wanted};
use rampe_core::run::{self, RunRecord};
use rampe_core::store::{ReleaseRef, Store};
use rampe_core::sync;
use rampe_server::{Access, Limits};
use serde_json::{Value, json};

const REPORT: &str = "application/x-rampe-report";
const JSON: &str = "application/json";

/// A request in the shape that launchers use.
fn change(address: SocketAddr, path: &str, content_type: &str, body: &[u8]) -> Answer {
    let headers = ["Rampe-Request: 1", &format!("Content-Type: {content_type}")];
    post(address, path, &headers, body)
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
    assert_eq!(changes, ["report", "clean", "pin"]);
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
    run["report"] = json!({"state": "unsent"});
    run["args"] = json!(["--seed=7", "", "a\u{1b}b"]);
    // From a launcher that knows more than this server: the rest is kept.
    run["surprise"] = json!(1);
    assert_eq!(send(&report(&run, b"file")).status, 200);

    let kept = machine.store.run(RUN).unwrap();
    assert_eq!(kept.release, ReleaseRef::from(&release));
    assert_eq!(kept.note.as_deref(), Some("too dark"));
    assert_eq!(kept.args, ["--seed=7", "", "a\u{1b}b"]);
    assert_eq!(kept.report, Sending::Off);
    let received = kept.received.clone().unwrap();
    assert_eq!(received.login.as_deref(), Some(LOGIN));
    assert!(received.at > "2026-01-01T00:00:00Z".parse().unwrap());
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
