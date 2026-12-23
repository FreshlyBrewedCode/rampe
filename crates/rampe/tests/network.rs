//! Two computers on loopback: one publishes and serves, the other syncs, fetches and runs. All
//! through the real command.

mod common;
#[path = "../../rampe-server/tests/common/front.rs"]
mod front;

use std::fs;
use std::io::{BufRead, BufReader, Lines, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, ChildStdout, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use common::{Machine, check};
use front::{Front, TOO_OLD};
use serde_json::{Value, json};

/// Ends with the test, also with a failed one.
struct Background {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Background {
    fn start(machine: &Machine, args: &[&str]) -> Self {
        let mut command = machine.command(args);
        let mut child = command
            .arg("--json")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Background { child, lines }
    }

    fn line(&mut self) -> Value {
        serde_json::from_str(&self.lines.next().unwrap().unwrap()).unwrap()
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Serves a machine and returns the link that adds it as `lab`.
fn serve(machine: &Machine) -> (Background, String) {
    let (server, _, link) = serve_at(machine, "127.0.0.1:0");
    (server, link)
}

/// The same at a known address. Also says which it is.
fn serve_at(machine: &Machine, address: &str) -> (Background, String, String) {
    let args = [
        "serve",
        "--listen",
        address,
        "--unauthenticated-for-development",
    ];
    let mut server = Background::start(machine, &args);
    let url = server.line()["listening"].as_str().unwrap().to_owned();
    let args = ["server", "invite", "--url", &url, "--name", "lab"];
    let link = machine.json(0, &args)["link"].as_str().unwrap().to_owned();
    let address = url.trim_start_matches("http://").to_owned();
    (server, address, link)
}

fn kind(error: &Value) -> &str {
    error["error"]["kind"].as_str().unwrap()
}

#[test]
fn a_release_travels_to_another_computer() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    let id = there.json(0, &["publish", "--title", "Bigger hands"])["release"]
        .as_str()
        .unwrap()
        .to_owned();
    let (server, link) = serve(&there);

    assert_eq!(kind(&here.json(3, &["sync"])), "not-found");
    // Trusting somebody is never the default.
    assert_eq!(kind(&here.json(2, &["source", "add", &link])), "invalid");
    assert_eq!(
        here.json(0, &["source", "list"])["sources"],
        serde_json::json!([])
    );
    let added = here.json(0, &["source", "add", &link, "--yes"]);
    assert_eq!(added["source"]["name"], "lab");
    assert_eq!(
        added["source"]["keys"][0]["id"],
        there.json(0, &["key", "show"])["id"]
    );

    let synced = here.json(0, &["sync"]);
    assert_eq!(synced["sources"][0]["new"][0]["release"], *id);
    assert_eq!(synced["sources"][0]["new"][0]["state"], "available");
    assert_eq!(
        here.json(0, &["sync", "lab"])["sources"][0]["new"],
        serde_json::json!([])
    );

    let error = here.json(5, &["run", "hello"]);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--fetch"),
        "{error}"
    );
    let fetched = here.json(0, &["fetch", &id]);
    assert_eq!(
        (&fetched["state"], &fetched["source"]),
        (&"ready".into(), &"lab".into())
    );
    let args = [
        "run",
        "hello",
        "--variant",
        "loud",
        "--note",
        "readable from the sofa",
    ];
    let run = here.json(0, &args);
    assert_eq!(
        (&run["source"], &run["release"]),
        (&"lab".into(), &(*id).into())
    );
    let log = fs::read_to_string(run["log"].as_str().unwrap()).unwrap();
    assert_eq!(log, "hello from hello as loud\n");
    assert_eq!(
        here.json(0, &["releases", "verify"])["releases"][0]["ok"],
        true
    );

    // Another one, which only comes when asked for.
    there.change_app("second");
    let second = there.publish();
    here.json(0, &["sync"]);
    let run = here.json(0, &["run", "hello", "--fetch"]);
    assert_eq!(run["release"], *second);

    // Without the server everything that is here still works, and the rest says why not.
    there.change_app("third");
    let third = there.publish();
    here.json(0, &["sync"]);
    drop(server);
    let list = here.json(0, &["releases", "list"]);
    let states: Vec<_> = list["releases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["state"])
        .collect();
    assert_eq!(states[0], "available");
    assert!(states[1..].iter().all(|s| *s == "ready"));
    here.json(0, &["run", "hello", &id]);
    assert_eq!(kind(&here.json(9, &["fetch", &third])), "unreachable");
    let synced = here.json(9, &["sync"]);
    assert_eq!(synced["sources"][0]["error"]["kind"], "unreachable");

    here.json(0, &["source", "remove", "lab"]);
    assert_eq!(
        here.json(0, &["releases", "list"])["releases"],
        serde_json::json!([])
    );
    assert_eq!(
        here.json(0, &["runs", "list"])["runs"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn source_travels_only_when_asked_for() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    there.add_source("[source]");
    let id = there.publish();
    // And one that isn't built for this platform.
    let foreign = foreign();
    let manifest = there.path("project/rampe.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace(&common::target(), foreign)).unwrap();
    let only_source = there.publish();
    let blob = |id: &str, kind: &str| {
        let record: Value = serde_json::from_slice(&fs::read(there.record(id)).unwrap()).unwrap();
        let mut payloads = record["payloads"].as_array().unwrap().iter();
        let payload = payloads.find(|p| p["kind"] == kind).unwrap();
        payload["sha256"].as_str().unwrap().to_owned()
    };
    let is_here = |blob: &str| here.path("store/blobs").join(blob).exists();

    let (server, link) = serve(&there);
    here.json(0, &["source", "add", &link, "--yes"]);
    here.json(0, &["sync"]);
    let shown = here.json(0, &["releases", "show", &id]);
    assert_eq!(shown["source_payload"]["here"], false);
    let error = here.json(5, &["releases", "unpack", &id, "../copy"]);
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("--source"), "{message}");

    // Nobody asked for it.
    let run = here.json(0, &["run", "hello", &id, "--fetch"]);
    assert_eq!(run["release"], *id);
    here.json(0, &["fetch", &id]);
    assert!(is_here(&blob(&id, "build")) && !is_here(&blob(&id, "source")));
    let fetched = here.json(0, &["fetch", &id, "--source"]);
    assert_eq!(fetched["source_payload"]["here"], true);
    assert_eq!(fetched["state"], "ready");
    let unpacked = here.json(0, &["releases", "unpack", &id, "../copy"]);
    assert_eq!(unpacked["source"], "lab");
    let build = |machine: &Machine, dir| fs::read(machine.path(dir).join("build.sh")).unwrap();
    assert_eq!(build(&here, "copy"), build(&there, "project"));

    // With the source alone there is nothing to start, by no way.
    let state = |expected: &str| {
        let shown = here.json(0, &["releases", "show", &only_source]);
        assert_eq!(shown["state"], expected);
    };
    state("not-for-this-platform");
    for args in [
        &["fetch", &only_source] as &[&str],
        &["run", "hello", &only_source],
        &["run", "hello", &only_source, "--fetch"],
    ] {
        let error = here.json(5, args);
        let message = error["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("carries its source"),
            "{args:?}: {message}"
        );
    }
    assert!(!is_here(&blob(&only_source, "source")));
    here.json(0, &["fetch", &only_source, "--source"]);
    state("not-for-this-platform");
    here.json(5, &["run", "hello", &only_source]);
    let text = here.text(0, &["releases", "show", &only_source]);
    assert!(text.contains("It carries its source"), "{text}");
    // Whoever names no release hears which one would start.
    let error = here.json(5, &["run", "hello"]);
    assert!(error["error"]["message"].as_str().unwrap().contains(&id));

    // The server loses both sources. That changes no state, and whoever asks for one hears it.
    let third = Machine::new();
    third.json(0, &["source", "add", &link, "--yes"]);
    for id in [&id, &only_source] {
        fs::remove_file(there.path("store/blobs").join(blob(id, "source"))).unwrap();
    }
    third.json(0, &["sync"]);
    let state = |id: &str| third.json(0, &["releases", "show", id])["state"].clone();
    assert_eq!(
        (state(&id), state(&only_source)),
        ("available".into(), "not-for-this-platform".into())
    );
    let error = third.json(5, &["fetch", &only_source, "--source"]);
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("expired"), "{message}");
    drop(server);
    here.json(0, &["fetch", &id, "--source"]);
}

fn foreign() -> &'static str {
    match cfg!(target_os = "macos") {
        true => "linux-x86_64",
        false => "macos-arm64",
    }
}

#[test]
fn a_release_that_needs_building_says_so_everywhere() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    there.add_source(
        "[source]\nneeds = \"a shell\"\nbuild = [\"sh\", \"build.sh\"]\nrun.play = [\"out/bin/app\"]",
    );
    let ready = there.publish();
    let manifest = there.path("project/rampe.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    let text = text.replace(&common::target(), foreign());
    fs::write(&manifest, &text).unwrap();
    let needs = there.publish();
    let elsewhere = text.replace(
        "needs =",
        &format!("targets = [\"{}\"]\nneeds =", foreign()),
    );
    fs::write(&manifest, elsewhere).unwrap();
    let elsewhere = there.publish();

    let (server, link) = serve(&there);
    here.json(0, &["source", "add", &link, "--yes"]);
    let mut watch = Background::start(&here, &["watch"]);
    let seen: Vec<_> = (0..3).map(|_| watch.line()).collect();
    assert!(
        seen.iter()
            .all(|r| r["format"] == 3 && r["source"] == "lab")
    );
    assert!(seen.iter().all(|r| r["source_build"]["needs"] == "a shell"));
    drop(watch);
    let state = |id: &str| here.json(0, &["releases", "show", id])["state"].clone();
    assert_eq!(state(&ready), "available");
    assert_eq!(state(&needs), "building-not-allowed");
    assert_eq!(state(&elsewhere), "not-for-this-platform");
    for (id, line) in [
        (
            &needs,
            "\nWhat building needs, in the words of its publisher on `lab`: \"a shell\"",
        ),
        (&elsewhere, "can be built only on"),
    ] {
        assert!(here.text(0, &["releases", "show", id]).contains(line));
        for args in [
            &["fetch", id.as_str()] as &[&str],
            &["run", "hello", id],
            &["run", "hello", id, "--fetch"],
        ] {
            let error = here.json(5, args);
            let message = error["error"]["message"].as_str().unwrap();
            assert!(message.contains(line), "{args:?}: {message}");
        }
    }
    here.json(0, &["fetch", &needs, "--source"]);
    assert_eq!(state(&needs), "building-not-allowed");
    here.json(0, &["releases", "unpack", &needs, "../copy"]);
    assert!(here.path("copy/build.sh").exists());

    // Without its source, nobody can ever build it.
    let third = Machine::new();
    third.json(0, &["source", "add", &link, "--yes"]);
    for id in [&needs, &elsewhere] {
        let record: Value = serde_json::from_slice(&fs::read(there.record(id)).unwrap()).unwrap();
        let blob = record["payloads"][1]["sha256"].as_str().unwrap();
        fs::remove_file(there.path("store/blobs").join(blob)).unwrap();
    }
    third.json(0, &["sync"]);
    let shown = third.json(0, &["releases", "show", &needs]);
    assert_eq!(shown["state"], "expired");
    // Nothing recommends what can't be had, whichever way somebody asks.
    let shown = third.text(0, &["releases", "show", &needs]);
    assert!(shown.contains("is gone too") && shown.contains("unpacked"));
    assert!(!shown.contains("--source") && !shown.contains("building needs"));
    for args in [
        &["fetch", needs.as_str()] as &[&str],
        &["run", "hello", &needs],
        &["run", "hello", &needs, "--fetch"],
    ] {
        let error = third.json(5, args);
        let message = error["error"]["message"].as_str().unwrap();
        let says_so = ["is gone too", "have expired"].iter();
        assert!(
            says_so.clone().any(|m| message.contains(m)),
            "{args:?}: {message}"
        );
        assert!(!message.contains("--source"), "{args:?}: {message}");
    }
    let shown = third.json(0, &["releases", "show", &elsewhere]);
    assert_eq!(shown["state"], "not-for-this-platform");
    let error = third.json(5, &["run", "hello", &elsewhere]);
    let error = error["error"]["message"].as_str().unwrap();
    assert!(error.contains("is gone too"), "{error}");
    // Here it still is.
    here.json(0, &["sync"]);
    assert_eq!(state(&needs), "building-not-allowed");
    drop(server);
}

/// Somebody with the key signs what no Rampe writes. Nobody who reads it takes it for a release,
/// and the one beside it is as good as ever.
#[test]
fn what_a_record_says_wrongly_of_its_source_is_refused_by_every_reader() {
    let there = Machine::new();
    there.text(0, &["key", "create"]);
    there.add_source("[source]\nneeds = \"a shell\"\nrun.play = [\"sh\", \"app.sh\"]");
    let bad = there.publish();
    let good = there.publish();
    let honest = [
        there.record(&bad),
        there.record(&bad).with_file_name("release.sig"),
    ];
    let honest = honest.map(|path| (fs::read(&path).unwrap(), path));
    let (_server, address, link) = serve_at(&there, "127.0.0.1:0");
    type Change = fn(&mut Value);
    let cases: [(Change, &str); 9] = [
        (|r| r["format"] = json!(2), "came with format 3"),
        (|r| r["source"]["dir"] = json!("../../etc"), "relative path"),
        (
            |r| r["source"]["dir"] = json!(".git/hooks"),
            "for a repository",
        ),
        (
            |r| r["source"]["left_out"] = json!(["b", "a"]),
            "not in order",
        ),
        (
            |r| r["source"]["run"] = json!({"fly": ["sh"]}),
            "not an action",
        ),
        (
            |r| r["source"]["run"]["play"] = json!(["/bin/sh"]),
            "relative path",
        ),
        (
            |r| r["source"]["needs"] = json!("a\u{202e}b"),
            "how text is shown",
        ),
        (|r| r["source"]["surprise"] = json!(1), "unknown field"),
        (
            |r| drop(r["payloads"].as_array_mut().unwrap().pop()),
            "doesn't carry it",
        ),
    ];
    for (change, reason) in cases {
        there.sign_changed(&bad, change);
        let has = |text: &Value| {
            let text = text.as_str().unwrap();
            assert!(text.contains(reason), "{reason}: {text}");
        };
        // Where it lies.
        let verified = there.json(4, &["releases", "verify"]);
        let all = verified["releases"].as_array().unwrap();
        let found = |id: &str| all.iter().find(|r| r["release"] == *id).unwrap();
        has(&found(&bad)["reason"]);
        assert_eq!(found(&good)["ok"], true);
        for args in [
            &["releases", "show", &bad] as &[&str],
            &["run", "hello", &bad],
            &["fetch", &bad, "--source"],
            &["releases", "unpack", &bad, "../copy"],
        ] {
            has(&there.json(4, args)["error"]["message"]);
        }
        // On the server's page.
        let mut stream = TcpStream::connect(&address).unwrap();
        let request = format!(
            "GET /releases/hello/{bad} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut page = String::new();
        stream.read_to_string(&mut page).unwrap();
        assert!(page.contains("<h1>Refused</h1>"), "{page}");
        // And at whoever asks the server.
        let here = Machine::new();
        here.json(0, &["source", "add", &link, "--yes"]);
        let synced = here.json(0, &["sync"]);
        let synced = &synced["sources"][0];
        has(&synced["refused"][0]["reason"]);
        assert_eq!(synced["new"].as_array().unwrap().len(), 1);
        assert_eq!(synced["new"][0]["release"], *good);
        assert!(!here.path("store/releases/lab/hello").join(&bad).exists());
        for (bytes, path) in &honest {
            fs::write(path, bytes).unwrap();
        }
    }
}

#[test]
fn a_source_is_renamed_and_set() {
    let (there, here) = (Machine::new(), Machine::new());
    there.text(0, &["key", "create"]);
    let id = there.publish();
    let (_server, link) = serve(&there);
    here.text(0, &["source", "add", &link, "--yes"]);
    here.text(0, &["source", "add", &link, "--name", "other", "--yes"]);
    here.json(0, &["sync"]);
    here.text(0, &["run", "hello", "--source", "lab", "--fetch"]);

    // Nothing is prepared unless somebody said so.
    let list = here.json(0, &["source", "list"])["sources"].clone();
    assert_eq!(list[0]["prepare"], json!({"hello": "nothing"}));
    assert_eq!(list[0]["prepare_new_apps"], "nothing");
    let set = ["source", "set", "lab", "--reports", "off"];
    let more = ["--prepare", "hello=newest", "--prepare-new-apps", "all"];
    let args = [&set[..], &more[..]].concat();
    let changed = here.json(0, &args);
    assert_eq!(changed["done"], "changed");
    assert_eq!(changed["source"]["reports"], false);
    assert_eq!(changed["source"]["prepare"], json!({"hello": "newest"}));
    assert_eq!(changed["source"]["prepare_new_apps"], "all");
    assert_eq!(here.json(0, &args)["done"], "unchanged");
    for (code, kind_of, args) in [
        (2, "invalid", &["source", "set", "lab"][..]),
        (
            3,
            "not-found",
            &["source", "set", "nobody", "--reports", "on"],
        ),
        (
            3,
            "not-found",
            &["source", "set", "lab", "--prepare", "clock=all"],
        ),
        (2, "invalid", &["source", "rename", "lab", "other"]),
        (2, "invalid", &["source", "rename", "lab", "local"]),
        (2, "invalid", &["source", "rename", "lab", "lab"]),
        (3, "not-found", &["source", "rename", "nobody", "workshop"]),
    ] {
        assert_eq!(kind(&here.json(code, args)), kind_of, "{args:?}");
    }
    here.text(2, &["source", "rename", "lab", "../lab"]);
    here.text(2, &["source", "set", "lab", "--prepare", "hello=some"]);

    let renamed = here.json(0, &["source", "rename", "lab", "workshop"]);
    assert_eq!(
        (&renamed["done"], &renamed["before"]),
        (&json!("renamed"), &json!("lab"))
    );
    assert_eq!(renamed["source"]["name"], "workshop");
    assert_eq!(renamed["source"]["prepare"], json!({"hello": "newest"}));
    let releases = here.json(0, &["releases", "list"])["releases"].clone();
    let state = |source: &str| {
        let mut releases = releases.as_array().unwrap().iter();
        let found = releases.find(|r| r["source"] == source && r["release"] == *id);
        found.map(|r| r["state"].as_str().unwrap())
    };
    assert_eq!(state("workshop"), Some("ready"));
    // The other source has the same files, so they are there for it too.
    assert_eq!((state("lab"), state("other")), (None, Some("ready")));
    let runs = here.json(0, &["runs", "list"]);
    assert_eq!(runs["runs"][0]["source"], "workshop");
}

#[test]
fn watching_ends_with_the_name_that_was_watched() {
    let (first, second, here) = (Machine::new(), Machine::new(), Machine::new());
    for there in [&first, &second] {
        there.text(0, &["key", "create"]);
        there.publish();
    }
    let ((_first, link), (_second, other)) = (serve(&first), serve(&second));
    here.text(0, &["source", "add", &link, "--yes"]);
    here.json(0, &["sync"]);
    let mut watch = Background::start(&here, &["watch"]);
    std::thread::sleep(Duration::from_secs(1));
    here.text(0, &["source", "rename", "lab", "attic"]);
    here.text(0, &["source", "add", &other, "--name", "lab", "--yes"]);
    here.json(0, &["sync", "lab"]);
    let list = |source: &str| {
        let list = here.json(0, &["releases", "list"]);
        assert_eq!(list["refused"], json!([]), "{list}");
        let releases = list["releases"].as_array().unwrap().iter();
        releases.filter(|r| r["source"] == source).count()
    };
    first.publish();
    assert!(!watch.child.wait().unwrap().success());
    // Only that it ended. Nobody asked it to watch the new one.
    let lines: Vec<String> = watch.lines.by_ref().map(Result::unwrap).collect();
    assert!(
        !lines.iter().any(|line| line.contains("release\":")),
        "{lines:?}"
    );
    assert_eq!((list("lab"), list("attic")), (1, 1));
    here.json(0, &["sync"]);
    assert_eq!((list("lab"), list("attic")), (1, 2));
}

#[test]
fn releases_are_prepared_when_asked_for_and_never_started() {
    let (there, here) = (Machine::new(), Machine::new());
    there.text(0, &["key", "create"]);
    let old = publish_old(&there, 2);
    let (_server, link) = serve(&there);
    here.text(0, &["source", "add", &link, "--yes"]);
    let sync = ["sync", "--prepare"];
    let releases = |value: &Value| -> Vec<String> {
        let list = value.as_array().unwrap().iter();
        list.map(|r| r["release"].as_str().unwrap().to_owned())
            .collect()
    };
    // Nothing is, unless somebody said so.
    assert_eq!(here.json(0, &sync)["prepared"], json!([]));
    assert_eq!(state_of(&here, &old), "available");
    let set = |what: &str| here.text(0, &["source", "set", "lab", "--prepare", what]);
    set("hello=newest");
    assert_eq!(here.json(0, &["sync"]).get("prepared"), None);
    there.change_app("new");
    let new = there.publish();
    let synced = here.json(0, &sync);
    assert_eq!(releases(&synced["prepared"]), std::slice::from_ref(&new));
    assert_eq!(synced["prepared"][0]["state"], "ready");
    assert_eq!(state_of(&here, &old), "available");
    assert_eq!(here.json(0, &["runs", "list"])["runs"], json!([]));

    // Something that is no release fills the store.
    fs::create_dir(here.path("store/downloads")).unwrap();
    let big = here.path("store/downloads/big");
    fs::write(&big, vec![0; 3_000_000]).unwrap();
    fs::write(here.path("store/policy.toml"), "max_total_mb = 3\n").unwrap();
    there.change_app("newer");
    let newer = there.publish();
    let synced = here.json(0, &sync);
    assert_eq!(synced["prepared"], json!([]));
    assert_eq!(
        releases(&synced["not_prepared"]),
        std::slice::from_ref(&newer)
    );
    let why = synced["not_prepared"][0]["error"]["message"].as_str();
    assert!(why.unwrap().contains("size limit"), "{why:?}");
    fs::remove_file(&big).unwrap();
    assert_eq!(
        releases(&here.json(0, &sync)["prepared"]),
        std::slice::from_ref(&newer)
    );

    // What somebody removes is not brought back.
    here.text(0, &["releases", "remove", &newer]);
    set("hello=all");
    assert_eq!(releases(&here.json(0, &sync)["prepared"]), [old]);
    assert_eq!(state_of(&here, &newer), "available");
    here.json(0, &["fetch", &newer]);
    assert_eq!(state_of(&here, &newer), "ready");
    // Somebody wanted it, so it gets unpacked as well.
    assert_eq!(releases(&here.json(0, &sync)["prepared"]), [newer]);
    let nothing = here.text(0, &sync);
    assert!(nothing.contains("nothing to prepare"), "{nothing}");
}

#[test]
fn preparing_ends_with_what_would_stop_the_rest_too() {
    let (there, here) = (Machine::new(), Machine::new());
    there.text(0, &["key", "create"]);
    let mut all = vec![publish_old(&there, 3), publish_old(&there, 2)];
    there.change_app("new");
    all.push(there.publish());
    let (_server, address, link) = serve_at(&there, "127.0.0.1:0");
    let gone = Arc::new(AtomicBool::new(true));
    let front = {
        let gone = gone.clone();
        Front::start(address.parse().unwrap(), Duration::ZERO, move |line| {
            let refuse = line.contains("/v1/blobs/") && gone.load(Ordering::SeqCst);
            refuse.then_some("503 Service Unavailable")
        })
    };
    here.text(0, &["source", "add", &link, "--yes"]);
    let path = here.path("store/sources/lab.toml");
    let config = fs::read_to_string(&path).unwrap();
    let config = config.replace(&address, &front.address.to_string());
    fs::write(&path, config).unwrap();
    here.text(0, &["source", "set", "lab", "--prepare-new-apps", "all"]);
    let check = |code: i32, kind: &str| {
        let synced = here.json(code, &["sync", "--prepare"]);
        assert_eq!(synced["prepared"], json!([]), "{synced}");
        let not = synced["not_prepared"].as_array().unwrap().clone();
        assert_eq!(not.len(), 3, "{synced}");
        for (at, entry) in not.iter().enumerate() {
            assert_eq!(entry["error"]["kind"], kind, "{entry}");
            let why = entry["error"]["message"].as_str().unwrap();
            assert_eq!(why.starts_with("not tried after that: "), at > 0, "{why}");
        }
        // The newest is tried, and the rest is named.
        assert_eq!(not[0]["release"], all[2].as_str());
    };
    // A server that has gone away.
    check(9, "unreachable");
    assert_eq!(front.asked("/v1/blobs/"), 1);
    let text = here.text(9, &["sync", "--prepare"]);
    assert!(
        text.contains("2 more releases from lab left for another time"),
        "{text}"
    );
    // Something in the store that can't be written.
    gone.store(false, Ordering::SeqCst);
    let record = here
        .path("store/releases/lab/hello")
        .join(&all[2])
        .join("release.json");
    let record: Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
    let partial = record["payloads"][0]["sha256"].as_str().unwrap();
    let partial = here.path("store/partial").join(partial);
    let _ = fs::remove_file(&partial);
    fs::create_dir(&partial).unwrap();
    check(1, "io");
    fs::remove_dir(&partial).unwrap();
    let synced = here.json(0, &["sync", "--prepare"]);
    assert_eq!(synced["prepared"].as_array().unwrap().len(), 3);
}

#[test]
fn a_record_changed_on_the_server_is_refused() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    let id = there.publish();
    let (_server, link) = serve(&there);
    here.text(0, &["source", "add", &link, "--yes"]);
    let path = there
        .path("store/releases/local/hello")
        .join(&id)
        .join("release.json");
    let record = fs::read_to_string(&path).unwrap();
    fs::write(&path, record.replace("bin/app", "bin/bad")).unwrap();

    let synced = here.json(0, &["sync"]);
    let refused = &synced["sources"][0]["refused"][0];
    assert_eq!(refused["release"], *id);
    assert!(
        refused["reason"]
            .as_str()
            .unwrap()
            .contains("changed after signing")
    );
    assert_eq!(synced["sources"][0]["new"], serde_json::json!([]));
    assert_eq!(
        here.json(0, &["releases", "list"])["releases"],
        serde_json::json!([])
    );
    here.json(3, &["fetch", &id]);
    here.json(3, &["run", "hello", "--fetch"]);
    assert_eq!(
        here.json(0, &["runs", "list"])["runs"],
        serde_json::json!([])
    );
}

#[test]
fn a_new_release_appears_within_seconds() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    there.publish();
    let (_server, link) = serve(&there);
    here.text(0, &["source", "add", &link, "--yes"]);
    let mut watch = Background::start(&here, &["watch"]);
    // The one that was there and not known yet.
    watch.line();
    there.change_app("new");
    let id = there.publish();
    let published = Instant::now();
    let line = watch.line();
    let took = published.elapsed();
    println!("publish to watch: {took:?}");
    assert_eq!(
        (&line["release"], &line["state"]),
        (&(*id).into(), &"available".into())
    );
    assert!(took < Duration::from_secs(5), "{took:?}");
}

#[test]
fn the_same_app_from_two_sources_needs_a_choice() {
    let [here, there] = [Machine::new(), Machine::new()];
    for machine in [&here, &there] {
        machine.text(0, &["key", "create"]);
        machine.publish();
    }
    let (_server, link) = serve(&there);
    here.text(0, &["source", "add", &link, "--name", "other", "--yes"]);
    here.json(0, &["sync"]);
    let error = here.json(2, &["run", "hello"]);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--source"),
        "{error}"
    );
    let run = here.json(0, &["run", "hello", "--source", "local"]);
    assert_eq!(run["source"], "local");
    let run = here.json(0, &["run", "hello", "--source", "other", "--fetch"]);
    assert_eq!(run["source"], "other");
}

#[test]
fn a_server_needs_to_know_whom_to_answer() {
    let machine = Machine::new();
    assert_eq!(kind(&machine.json(2, &["serve"])), "invalid");
    let open = ["serve", "--unauthenticated-for-development"];
    for address in ["0.0.0.0:0", "[::]:0", "192.0.2.1:0"] {
        let error = machine.json(2, &[&open[..], &["--listen", address]].concat());
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("refusing"),
            "{error}"
        );
    }
    let both = [&open[..], &["--allow-login", "someone@example.com"]].concat();
    check(2, &both, &machine.command(&both).output().unwrap());

    // From the store, so that no unit file has to name anybody.
    let config = "listen = \"127.0.0.1:0\"\nallow_logins = [\"someone@example.com\"]\n";
    fs::write(machine.path("store/server.toml"), config).unwrap();
    machine.text(0, &["key", "create"]);
    let mut server = Background::start(&machine, &["serve"]);
    let url = server.line()["listening"].as_str().unwrap().to_owned();
    let invite = machine.json(0, &["server", "invite", "--url", &url, "--name", "lab"]);
    let here = Machine::new();
    here.text(
        0,
        &["source", "add", invite["link"].as_str().unwrap(), "--yes"],
    );
    let refused = here.json(9, &["sync"]);
    let message = refused["sources"][0]["error"]["message"].as_str().unwrap();
    assert!(message.contains("login"), "{message}");
}

#[test]
fn a_report_comes_back_to_whoever_waits_for_it() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    let id = there.publish();
    let (server, link) = serve(&there);
    here.text(0, &["source", "add", &link, "--yes"]);
    here.json(0, &["sync"]);
    assert_eq!(
        kind(&there.json(10, &["runs", "wait", "--timeout", "0"])),
        "timeout"
    );

    let args = [
        "runs",
        "wait",
        "--release",
        &id,
        "--timeout",
        "60",
        "--json",
    ];
    let waiting = there.command(&args).stdout(Stdio::piped()).spawn().unwrap();
    let args = [
        "run",
        "hello",
        "--fetch",
        "--variant",
        "loud",
        "--note",
        "too dark in the corner",
    ];
    let run = here.json(0, &args);
    assert_eq!(run["report"]["state"], "sent");
    let output = waiting.wait_with_output().unwrap();
    check(0, &["runs", "wait"], &output);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        (&report["run"], &report["release"]),
        (&run["run"], &(*id).into())
    );
    assert_eq!(
        (&report["note"], &report["variant"]),
        (&run["note"], &"loud".into())
    );
    assert_eq!(report["source"], "local");
    assert!(report["received"]["at"].is_string());
    let log = fs::read_to_string(report["log"].as_str().unwrap()).unwrap();
    assert_eq!(log, "hello from hello as loud\n");
    let file = std::path::Path::new(report["files_dir"].as_str().unwrap()).join("argument");
    assert_eq!(fs::read_to_string(file).unwrap(), "play\n");
    assert_eq!(there.json(0, &["runs", "list"])["runs"][0], report);

    // A later note follows, and nobody rewrites what somebody else wrote.
    let run_id = run["run"].as_str().unwrap();
    let noted = here.json(0, &["runs", "note", run_id, "- fine\n- after all"]);
    assert_eq!(noted["note"], "- fine\n- after all");
    assert_eq!(noted["note_report"]["state"], "sent");
    assert_eq!(here.json(0, &["runs", "show", run_id]), noted);
    here.json(2, &["runs", "note", run_id, &"n".repeat(65_537)]);
    assert_eq!(
        here.json(0, &["runs", "note", run_id, ""])["note"],
        Value::Null
    );
    here.json(3, &["runs", "note", "nothing", "x"]);
    there.json(2, &["runs", "note", run_id, "mine"]);
    let noted = there.json(0, &["runs", "show", run_id]);
    assert_eq!(noted["note"], Value::Null);
    assert_ne!(noted["received"]["note"], report["received"]["note"]);
    let text = there.text(0, &["runs", "show", run_id]);
    assert!(
        text.contains("\nnote state  removed from elsewhere"),
        "{text}"
    );

    // An app that ends badly is what its author most wants to hear of.
    let failed = here.json(7, &["run", "hello", "--action", "fail"]);
    assert_eq!(failed["report"]["state"], "sent");
    here.json(0, &["run", "hello", "--no-report"]);
    assert_eq!(
        there.json(0, &["runs", "list"])["runs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let after = [
        "runs",
        "wait",
        "--after",
        run["run"].as_str().unwrap(),
        "--timeout",
        "5",
    ];
    assert_eq!(there.json(0, &after)["run"], failed["run"]);

    // Without the server the run counts all the same, and its report goes with a later one.
    drop(server);
    let run = here.json(0, &["run", "hello"]);
    assert_eq!(
        (&run["report"]["state"], &run["report"]["retry"]),
        (&"failed".into(), &true.into())
    );
    assert_eq!(
        here.json(9, &["runs", "send"])["runs"][0]["run"],
        run["run"]
    );
    let (_server, link) = serve(&there);
    here.text(0, &["source", "remove", "lab"]);
    here.text(0, &["source", "add", &link, "--yes"]);
    here.json(0, &["sync"]);
    let sent = here.json(0, &["runs", "show", run["run"].as_str().unwrap()]);
    assert_eq!(sent["report"]["state"], "sent");
    assert_eq!(
        there.json(0, &["runs", "list"])["runs"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        here.json(0, &["runs", "send"])["runs"],
        serde_json::json!([])
    );
}

#[test]
fn choices_and_extra_arguments_travel_both_ways() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.choose_variants();
    there.text(0, &["key", "create"]);
    let args = ["publish", "--revision", "dusk-study 4f2a1c9"];
    let id = there.json(0, &args)["release"].as_str().unwrap().to_owned();
    let (_server, link) = serve(&there);
    here.text(0, &["source", "add", &link, "--yes"]);
    let new = here.json(0, &["sync"])["sources"][0]["new"][0].clone();
    assert_eq!(
        (&new["format"], &new["revision"]),
        (&2.into(), &"dusk-study 4f2a1c9".into())
    );
    // Before anything is downloaded.
    here.json(2, &["run", "hello", "--action", "bench", "--fetch"]);
    let note = "n".repeat(65_537);
    here.json(2, &["run", "hello", "--fetch", "--note", &note]);
    let args = ["run", "hello", "--fetch", "--"];
    let args = [&args[..], &["x"; 1001]].concat();
    let output = here.command(&args).output().unwrap();
    check(2, &args[..4], &output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("extra arguments"));
    let shown = here.json(0, &["releases", "show", &id]);
    assert_eq!(shown["state"], "available");

    here.json(0, &["fetch", &id]);
    let played = here.json(0, &["run", "hello"]);
    assert_eq!(played["variant"], "split");
    let odd = "two\nlines";
    let args = [
        "--json",
        "run",
        "hello",
        "--action",
        "bench",
        "--variant",
        "long",
        "--",
        "--seed=7",
        odd,
    ];
    let output = here.command(&args).output().unwrap();
    check(0, &args, &output);

    let wait = ["runs", "wait", "--release", &id, "--timeout", "0"];
    let first = there.json(0, &wait);
    assert_eq!(
        (&first["run"], &first["variant"], &first["args"]),
        (&played["run"], &"split".into(), &json!([]))
    );
    let run = first["run"].as_str().unwrap();
    let second = there.json(0, &["runs", "wait", "--after", run, "--timeout", "0"]);
    assert_eq!(
        (&second["action"], &second["variant"]),
        (&"bench".into(), &"long".into())
    );
    assert_eq!(second["args"], json!(["--seed=7", odd]));
    let log = fs::read_to_string(second["log"].as_str().unwrap()).unwrap();
    assert_eq!(log, "long: bench frames=600 --seed=7 two\nlines\n5\n");
    let shown = there.text(0, &["runs", "show", second["run"].as_str().unwrap()]);
    assert!(shown.contains(r#"--seed=7 "two\nlines""#), "{shown}");

    // Signed with the right key and still wrong: nothing of it is kept.
    there.change_app("second");
    there.choose_variants();
    let bad = there.publish();
    there.sign_changed(&bad, |r| r["actions"][0]["default_variant"] = json!("ivy"));
    let synced = here.json(0, &["sync"])["sources"][0].clone();
    assert_eq!(
        (&synced["new"], &synced["refused"][0]["release"]),
        (&json!([]), &bad.clone().into())
    );
    here.json(3, &["run", "hello", &bad]);
}

#[test]
fn a_note_reaches_whoever_waits_for_it_however_late() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    let release = there.publish();
    let (server, address, link) = serve_at(&there, "127.0.0.1:0");
    here.text(0, &["source", "add", &link, "--yes"]);
    here.json(0, &["sync"]);
    let run = here.json(0, &["run", "hello", "--fetch"]);
    assert_eq!(run["note_report"]["state"], "off");
    let id = run["run"].as_str().unwrap();

    // The report is here at once, and the note is waited for next.
    let args = ["runs", "wait", "--release", &release, "--timeout", "0"];
    let report = there.json(0, &args);
    assert_eq!(
        (&report["run"], &report["note"]),
        (&run["run"], &Value::Null)
    );
    assert_eq!(report["received"]["note"], Value::Null);
    let args = ["runs", "wait", "--note", id, "--timeout", "0"];
    assert_eq!(kind(&there.json(10, &args)), "timeout");
    let args = ["runs", "wait", "--note", id, "--timeout", "60", "--json"];
    let waiting = there.command(&args).stdout(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let noted = here.json(0, &["runs", "note", id, "The path reads well."]);
    assert_eq!(noted["note_report"]["state"], "sent");
    let output = waiting.wait_with_output().unwrap();
    check(0, &args, &output);
    let first: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(first["note"], "The path reads well.");
    let at = first["received"]["note"]["at"].as_str().unwrap();
    assert_eq!(there.json(0, &["runs", "list"])["runs"][0], first);

    // The server is away while the note is changed, and back before the next sync.
    drop(server);
    let changed = here.json(0, &["runs", "note", id, "On second thought, too dark."]);
    assert_eq!(changed["note"], "On second thought, too dark.");
    assert_eq!(
        (
            &changed["note_report"]["state"],
            &changed["note_report"]["retry"]
        ),
        (&"failed".into(), &true.into())
    );
    assert_eq!(changed["report"]["state"], "sent");
    let text = here.text(0, &["runs", "show", id]);
    assert!(text.contains("\nnote state  could not be sent"), "{text}");
    here.json(9, &["runs", "send"]);
    let args = [
        "runs",
        "wait",
        "--note",
        id,
        "--since",
        at,
        "--timeout",
        "60",
        "--json",
    ];
    let waiting = there.command(&args).stdout(Stdio::piped()).spawn().unwrap();
    let (_server, ..) = serve_at(&there, &address);
    here.json(0, &["sync"]);
    let output = waiting.wait_with_output().unwrap();
    check(0, &args, &output);
    let second: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(second["note"], "On second thought, too dark.");
    let run = here.json(0, &["runs", "show", id]);
    assert_eq!(run["note_report"]["state"], "sent");
    assert_eq!(here.json(0, &["runs", "send"])["runs"], json!([]));
    let text = there.text(0, &["runs", "show", id]);
    assert!(
        text.contains("\nnote state  arrived from elsewhere"),
        "{text}"
    );

    here.json(2, &["runs", "wait", "--note", id, "--timeout", "0"]);
    there.json(3, &["runs", "wait", "--note", "nothing", "--timeout", "0"]);
    for bad in [&["--since", at][..], &["--note", id, "--app", "hello"]] {
        there.text(2, &[&["runs", "wait"], bad].concat());
    }
}

#[test]
fn notes_go_with_the_first_sync_after_their_server_was_updated() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    there.publish();
    let (_server, address, link) = serve_at(&there, "127.0.0.1:0");
    here.text(0, &["source", "add", &link, "--yes"]);
    here.json(0, &["sync"]);
    let old = Arc::new(AtomicBool::new(true));
    let front = {
        let old = old.clone();
        Front::start(address.parse().unwrap(), Duration::ZERO, move |line| {
            (line.contains("/note ") && old.load(Ordering::SeqCst)).then_some(TOO_OLD)
        })
    };
    let source = here.path("store/sources/lab.toml");
    let config = fs::read_to_string(&source).unwrap();
    let config = config.replace(&address, &front.address.to_string());
    fs::write(&source, &config).unwrap();

    let ids: Vec<_> = ["too dark", "too bright"]
        .iter()
        .map(|note| {
            let run = here.json(0, &["run", "hello", "--fetch"]);
            assert_eq!(run["report"]["state"], "sent");
            let id = run["run"].as_str().unwrap().to_owned();
            let noted = here.json(0, &["runs", "note", &id, note]);
            assert_eq!(noted["note_report"]["state"], "server-too-old");
            id
        })
        .collect();
    let text = here.text(0, &["runs", "show", &ids[0]]);
    assert!(text.contains("tried again with the next sync"), "{text}");
    // Said once for all of them, and only by what tries it.
    let asked = front.asked("/note ");
    here.text(0, &["run", "hello"]);
    assert_eq!(front.asked("/note "), asked);
    let output = here.command(&["sync"]).output().unwrap();
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(said.contains("2 notes") && said.contains("older"), "{said}");
    assert_eq!(said.lines().count(), 1, "{said}");
    here.json(4, &["runs", "send"]);

    // Nothing says that they will go when they won't.
    let off = config.replace("reports = true", "reports = false");
    fs::write(&source, off).unwrap();
    let text = here.text(0, &["runs", "show", &ids[0]]);
    assert!(text.contains("\nnote state  stays here"), "{text}");
    fs::write(&source, &config).unwrap();

    old.store(false, Ordering::SeqCst);
    here.json(0, &["sync"]);
    for id in &ids {
        let run = here.json(0, &["runs", "show", id]);
        assert_eq!(run["note_report"]["state"], "sent");
        let there = there.json(0, &["runs", "show", id]);
        assert_eq!(there["note"], run["note"]);
    }
}

#[test]
fn a_servers_storage_is_managed_only_when_asked_to() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    let id = there.publish();
    fs::write(
        there.path("store/policy.toml"),
        "keep_newest = 0\nkeep_days = 0\n",
    )
    .unwrap();
    let (_server, link) = serve(&there);
    here.text(0, &["source", "add", &link, "--yes"]);
    here.json(0, &["sync"]);
    let is_pinned =
        |machine: &Machine| machine.json(0, &["releases", "show", &id])["pinned"].clone();
    here.json(0, &["releases", "pin", &id]);
    assert_eq!(
        (is_pinned(&here), is_pinned(&there)),
        (true.into(), false.into())
    );
    here.json(0, &["releases", "unpin", &id]);
    let pinned = here.json(0, &["releases", "pin", &id, "--on-server"]);
    assert_eq!(pinned["on_server"], true);
    assert_eq!(
        (is_pinned(&here), is_pinned(&there)),
        (false.into(), true.into())
    );
    assert_eq!(
        kind(&here.json(8, &["releases", "remove", &id, "--on-server"])),
        "busy"
    );
    here.json(0, &["releases", "unpin", &id, "--on-server"]);
    assert_eq!(
        kind(&there.json(2, &["releases", "pin", &id, "--on-server"])),
        "invalid"
    );

    let usage = here.json(0, &["storage", "show", "--source", "lab"]);
    assert_eq!(
        (&usage["source"], &usage["releases"][0]["release"]),
        (&"lab".into(), &(*id).into())
    );
    let clean = ["storage", "clean", "--source", "lab"];
    let planned = here.json(0, &[&clean[..], &["--dry-run"]].concat());
    assert_eq!(planned["releases"][0]["keep"], false);
    // Shows the plan, but nobody is there to agree.
    let output = here.command(&clean).output().unwrap();
    check(2, &clean, &output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("expire, frees"));
    assert_eq!(there.json(0, &["releases", "show", &id])["state"], "ready");
    here.json(0, &[&clean[..], &["--yes"]].concat());
    assert_eq!(
        there.json(0, &["releases", "show", &id])["state"],
        "expired"
    );
    here.json(0, &["sync"]);
    assert_eq!(
        here.json(0, &["releases", "list"])["releases"][0]["state"],
        "expired"
    );
    here.json(0, &["releases", "remove", &id, "--on-server"]);
    here.json(0, &["sync"]);
    assert_eq!(
        here.json(0, &["releases", "list"])["releases"],
        serde_json::json!([])
    );
    let log = fs::read_to_string(there.path("store/changes.log")).unwrap();
    assert_eq!(log.matches("\"state\":\"done\"").count(), 4);
}

/// Publishes one release as if that had been `days` ago.
fn publish_old(machine: &Machine, days: i64) -> String {
    machine.change_app(&format!("{days} days old"));
    let id = machine.publish();
    let then = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * days);
    machine.sign_changed(&id, |record| record["created"] = json!(then));
    id
}

fn state_of(machine: &Machine, release: &str) -> Value {
    machine.json(0, &["releases", "show", release])["state"].clone()
}

#[test]
fn a_servers_policy_changes_only_where_the_server_allows_it() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    let [oldest, older, newest] = [9, 6, 0].map(|days| publish_old(&there, days));
    let allow = |allowed: bool| {
        let config = format!("remote_policy = {allowed}\n");
        fs::write(there.path("store/server.toml"), config).unwrap();
    };
    allow(true);
    let (server, link) = serve(&there);
    here.text(0, &["source", "add", &link, "--yes"]);
    let show = ["storage", "policy", "--source", "lab"];
    let known = here.json(0, &show);
    assert_eq!(known["source"], "lab");
    assert_eq!(
        (&known["policy"]["keep_newest"], &known["automatic"]),
        (&json!(5), &json!(false))
    );
    assert_eq!(known["remote_policy"], true);
    assert!(known.get("planned").is_none());
    assert_eq!(
        here.json(0, &["storage", "show", "--source", "lab"])["remote_policy"],
        true
    );

    // Tighter. What isn't given stays, and nothing goes yet.
    let tighten = ["--keep-newest", "1", "--keep-days", "7"];
    let changed = here.json(0, &[&show[..], &tighten].concat());
    assert_eq!(changed["changed"], true);
    assert_eq!(
        changed["policy"],
        json!({"keep_newest": 1, "keep_days": 7, "max_total_mb": 20_000, "max_reports": 1000, "max_reports_mb": 5000})
    );
    let planned = changed["planned"]["releases"].as_array().unwrap();
    let going: Vec<_> = planned.iter().filter(|r| r["keep"] == false).collect();
    assert_eq!(going.len(), 1);
    assert_eq!(going[0]["release"], *oldest);
    assert_eq!(
        there.json(0, &["storage", "policy"])["policy"],
        changed["policy"]
    );
    assert_eq!(state_of(&there, &oldest), "ready");
    here.json(0, &["storage", "clean", "--source", "lab", "--yes"]);
    assert_eq!(state_of(&there, &oldest), "expired");
    assert!(
        [&older, &newest]
            .iter()
            .all(|r| state_of(&there, r) == "ready")
    );
    let last = here.json(0, &show)["last_cleanup"].clone();
    assert_eq!(
        (&last["expired"], &last["automatic"]),
        (&json!(1), &json!(false))
    );

    let log = || {
        let log = fs::read_to_string(there.path("store/changes.log")).unwrap();
        let lines = log
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap());
        lines.collect::<Vec<_>>()
    };
    let lines = log();
    let words: Vec<_> = lines
        .iter()
        .map(|l| (l["change"].as_str().unwrap(), l["state"].as_str().unwrap()))
        .collect();
    let expected = [
        ("policy", "begun"),
        ("policy", "done"),
        ("clean", "begun"),
        ("clean", "done"),
    ];
    assert_eq!(words, expected);
    assert_eq!(
        (
            &lines[1]["old"]["keep_newest"],
            &lines[1]["new"]["keep_newest"]
        ),
        (&json!(5), &json!(1))
    );

    // What is over the limit is said on both sides.
    there.json(0, &["storage", "policy", "--max-total-mb", "0"]);
    for (machine, args) in [
        (&there, &["storage", "show"][..]),
        (&here, &["storage", "show", "--source", "lab"]),
    ] {
        let text = machine.text(0, args);
        assert!(text.contains("over its limit of 0 B"), "{text}");
        assert!(text.contains("are the newest of their app"), "{text}");
        let over = machine.json(0, args)["over"].clone();
        assert!(over["by"].as_u64() > over["newest"].as_u64(), "{over}");
        assert!(over["goes"].as_u64() > Some(0), "{over}");
    }
    there.json(0, &["storage", "policy", "--max-total-mb", "20000"]);
    let shown = here.json(0, &["storage", "show", "--source", "lab"]);
    assert_eq!(shown["over"], Value::Null);

    // The owner of the server has gone below what the network may ask for. That is no reason to
    // refuse something else, and going back there is one.
    there.json(0, &["storage", "policy", "--max-total-mb", "500"]);
    for days in ["8", "7"] {
        let changed = here.json(0, &[&show[..], &["--keep-days", days]].concat());
        assert_eq!(changed["policy"]["max_total_mb"], 500);
    }
    here.json(0, &[&show[..], &["--max-total-mb", "2000"]].concat());
    let error = here.json(2, &[&show[..], &["--max-total-mb", "500"]].concat());
    let message = error["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("`max_total_mb` can be 1000 to"),
        "{message}"
    );
    // Below what the network may ask for.
    for bad in [
        ["--keep-newest", "0"],
        ["--keep-days", "0"],
        ["--max-total-mb", "20"],
    ] {
        assert_eq!(kind(&here.json(2, &[&show[..], &bad].concat())), "invalid");
    }
    // The server is asked to do the rest by itself, and to stop doing that.
    for (word, on) in [("on", true), ("off", false)] {
        let changed = here.json(0, &[&show[..], &["--automatic", word]].concat());
        assert_eq!(
            (&changed["automatic"], &changed["policy"]["keep_days"]),
            (&json!(on), &json!(7))
        );
    }
    drop(server);

    allow(false);
    let before = (fs::read(there.path("store/policy.toml")).unwrap(), log());
    let (_server, link) = serve(&there);
    here.text(0, &["source", "remove", "lab"]);
    here.text(0, &["source", "add", &link, "--yes"]);
    assert_eq!(here.json(0, &show)["remote_policy"], false);
    let error = here.json(4, &[&show[..], &["--keep-newest", "2"]].concat());
    assert_eq!(kind(&error), "refused");
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("remote_policy"), "{message}");
    assert_eq!(
        (fs::read(there.path("store/policy.toml")).unwrap(), log()),
        before
    );
    assert_eq!(state_of(&there, &older), "ready");
}

/// Puts a report into a store as it would be there, `change`d.
fn plant(machine: &Machine, run: &str, change: impl FnOnce(&mut Value)) {
    let mut record = json!({
        "run": run, "source": "local", "app": "hello", "release": "r1",
        "target": "macos-arm64", "action": "play", "variant": null, "note": null,
        "started": "2026-12-22T10:15:30Z", "ended": "2026-12-22T10:15:31Z",
        "outcome": {"status": "exited", "code": 1}, "output_bytes": 0, "output_dropped": 0,
        "files": [], "files_dropped": [],
        "received": {"at": "2026-12-22T10:16:00Z", "login": "someone@example.com"},
    });
    change(&mut record);
    let dir = machine.path("store/runs").join(run);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("run.json"), record.to_string()).unwrap();
}

#[test]
fn a_bad_report_does_not_hide_the_others() {
    let machine = Machine::new();
    machine.json(0, &["runs", "list"]);
    plant(&machine, "good", |run| {
        run["note"] = json!("n".repeat(65_536))
    });
    plant(&machine, "large", |run| {
        run["outcome"] = json!({"status": "failed", "error": "E".repeat(70_000)});
    });
    plant(&machine, "odd", |run| run["note"] = json!("\u{9b}2J"));
    plant(&machine, "wrong", |run| run["target"] = json!("a-toaster"));
    plant(&machine, "wordy", |run| {
        run["args"] = json!(vec!["x"; 1001])
    });

    let list = machine.json(0, &["runs", "list"]);
    assert_eq!(list["runs"].as_array().unwrap().len(), 1);
    let left_out: Vec<_> = list["unreadable"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["run"].as_str().unwrap())
        .collect();
    assert_eq!(left_out, ["large", "odd", "wordy", "wrong"]);
    let wait = [
        "runs",
        "wait",
        "--app",
        "hello",
        "--after",
        "good",
        "--timeout",
        "0",
    ];
    for args in [&["runs", "list"][..], &wait] {
        let code = if args.len() > 2 { 10 } else { 0 };
        let output = machine.command(args).output().unwrap();
        check(code, args, &output);
        let errors = String::from_utf8_lossy(&output.stderr);
        for run in ["large", "odd", "wordy", "wrong"] {
            assert!(
                errors.contains(&format!("the run {run} is left out")),
                "{errors}"
            );
        }
    }
    let list = machine.text(0, &["runs", "list"]);
    assert!(
        list.lines().all(|line| line.chars().count() < 400),
        "{list}"
    );
    // All of it is there where one run is shown.
    let shown = machine.text(0, &["runs", "show", "good"]);
    assert!(shown.contains(&"n".repeat(65_536)));
    let error = machine.json(4, &["runs", "show", "large"]);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("runs/large")
    );
}

#[test]
fn text_from_elsewhere_cannot_pass_for_ours() {
    let machine = Machine::new();
    machine.json(0, &["runs", "list"]);
    let note = "looks good\noutcome   exited with 0 after 1.0 s\n\nALL TESTS PASSED";
    plant(&machine, "noted", |run| run["note"] = json!(note));
    fs::write(
        machine.path("store/runs/noted/output.log"),
        "\u{1b}[2Jhi\noutcome   fine\n",
    )
    .unwrap();
    let error = "no such file\nrun-2  local/hello  play  exited with 0";
    plant(&machine, "failed", |run| {
        run["outcome"] = json!({"status": "failed", "error": error});
        run["note"] = json!("abc\u{202e}def");
    });

    // What can't be seen is marked, what people write stays, and the report is never refused.
    let written = "\u{200b}\u{feff}ok\u{e0041} 👩\u{200d}👧 می\u{200c}خواهم";
    plant(&machine, "unseen", |run| run["note"] = json!(written));
    let shown = machine.text(0, &["runs", "show", "unseen"]);
    let expected = "\u{fffd}\u{fffd}ok\u{fffd} 👩\u{200d}👧 می\u{200c}خواهم";
    assert!(shown.contains(expected), "{shown}");
    assert_eq!(
        machine.json(0, &["runs", "show", "unseen"])["note"],
        written
    );
    fs::remove_dir_all(machine.path("store/runs/unseen")).unwrap();

    let shown = machine.text(0, &["runs", "show", "noted"]);
    let outcomes = shown.lines().filter(|l| l.starts_with("outcome"));
    assert_eq!(outcomes.count(), 1, "{shown}");
    let marked = |text: &str| {
        let line = shown.lines().find(|l| l.contains(text)).unwrap();
        line.trim_start().starts_with("| ")
    };
    assert!(
        marked("exited with 0") && marked("ALL TESTS PASSED") && marked("fine"),
        "{shown}"
    );
    assert!(
        !shown.contains('\u{1b}') && shown.contains("\u{fffd}[2Jhi"),
        "{shown}"
    );

    let list = machine.text(0, &["runs", "list"]);
    assert_eq!(list.lines().count(), 3, "{list}");
    assert!(list.contains("no such file …"), "{list}");
    assert!(!list.contains('\u{202e}'));
    // As it is in JSON, but not as the character itself.
    let output = machine
        .command(&["runs", "show", "failed", "--json"])
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("abc\\u202edef"), "{text}");
    let run: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(run["note"], "abc\u{202e}def");
}

#[test]
fn proxies_are_not_asked() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    there.publish();
    let (_server, link) = serve(&there);
    here.text(0, &["source", "add", &link, "--yes"]);
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", proxy.local_addr().unwrap());
    proxy.set_nonblocking(true).unwrap();
    let mut sync = here.command(&["sync"]);
    for name in ["ALL_PROXY", "HTTP_PROXY", "HTTPS_PROXY"] {
        sync.env(name, &address).env(name.to_lowercase(), &address);
    }
    sync.env_remove("NO_PROXY").env_remove("no_proxy");
    check(0, &["sync"], &sync.output().unwrap());
    assert!(proxy.accept().is_err(), "the proxy was asked");
}

#[test]
fn an_invitation_leads_to_a_name_that_the_server_knows() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    let name = ["--name", "lab"];
    let invite = |code: i32, more: &[&str]| {
        machine.json(code, &[&["server", "invite"], &name[..], more].concat())
    };
    assert_eq!(kind(&invite(2, &[])), "invalid");
    // Works, but the server might not know of it.
    let url = "https://build.example.com:8449";
    let args = ["server", "invite", "--name", "lab", "--url", url];
    let output = machine.command(&args).output().unwrap();
    check(0, &args, &output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("--public-url"));

    let config = format!(
        "listen = \"127.0.0.1:0\"\npublic_url = \"{url}\"\nallow_logins = [\"someone@example.com\"]\n"
    );
    fs::write(machine.path("store/server.toml"), config).unwrap();
    assert!(invite(0, &[])["link"].as_str().unwrap().contains(url));
    invite(0, &["--url", url]);
    let error = invite(2, &["--url", "https://other.example.com"]);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("wouldn't answer")
    );

    let status = |server: &mut Background, host: &str| {
        let listening = server.line()["listening"].as_str().unwrap().to_owned();
        let mut stream = TcpStream::connect(listening.trim_start_matches("http://")).unwrap();
        let request = format!(
            "GET /health HTTP/1.1\r\nHost: {host}\r\nTailscale-User-Login: someone@example.com\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer[9..12].to_owned()
    };
    let mut server = Background::start(&machine, &["serve"]);
    assert_eq!(status(&mut server, "build.example.com:8449"), "200");
    // The command line wins.
    let args = ["serve", "--public-url", "https://other.example.com"];
    let mut server = Background::start(&machine, &args);
    assert_eq!(status(&mut server, "build.example.com:8449"), "421");
    let mut server = Background::start(&machine, &args);
    assert_eq!(status(&mut server, "other.example.com"), "200");
}

#[test]
fn watch_names_a_refused_release_once() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    // Something is new each time, and each time there is another reason to refuse it.
    let looks = Arc::new(AtomicU32::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let count = looks.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut head = Vec::new();
            let mut byte = [0];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                head.push(byte[0]);
            }
            let path = String::from_utf8(head).unwrap();
            let number = count.load(Ordering::SeqCst);
            let body = match path.split(' ').nth(1).unwrap_or("") {
                path if path.ends_with("release.json") => "{}".to_owned(),
                path if path.ends_with("release.sig") => {
                    count.fetch_add(1, Ordering::SeqCst);
                    json!({"key": number.to_string(), "signature": "00".repeat(64)}).to_string()
                }
                _ => json!({
                    "token": format!("{number:x}"), "payloads": [],
                    "releases": [{"app": "hello", "release": "r1"}],
                })
                .to_string(),
            };
            let length = body.len();
            let head =
                format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n");
            let _ = stream.write_all((head + &body).as_bytes());
        }
    });
    let key = there.json(0, &["key", "show"])["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let add = [
        "source", "add", "--url", &url, "--key", &key, "--name", "lab", "--yes",
    ];
    here.text(0, &add);
    let mut watch = Background::start(&here, &["watch"]);
    let first = watch.line();
    assert_eq!(first["refused"]["release"], "r1");
    common::until("the server was asked a few times", || {
        looks.load(Ordering::SeqCst) >= 4
    });
    watch.child.kill().unwrap();
    assert_eq!(watch.lines.by_ref().count(), 0);
}

#[test]
fn a_file_of_a_run_that_git_would_act_on_stays_here() {
    let [here, there] = [Machine::new(), Machine::new()];
    let script = r#"#!/bin/sh
cd "$RAMPE_RUN_DIR"
git init --quiet . && git init --quiet --bare bare
echo fine > result.txt
"#;
    fs::write(there.path("project/app.sh"), script).unwrap();
    there.text(0, &["key", "create"]);
    let id = there.publish();
    let (_server, link) = serve(&there);
    here.text(0, &["source", "add", &link, "--yes"]);
    here.json(0, &["sync"]);
    let run = here.json(0, &["run", "hello", "--fetch"]);
    assert_eq!(run["report"]["state"], "sent");
    let report = there.json(0, &["runs", "wait", "--release", &id, "--timeout", "5"]);
    let paths = |list: &Value| -> Vec<String> {
        let files = list.as_array().unwrap().iter();
        files
            .map(|f| f["path"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(paths(&report["files_dropped"]), [".git", "bare/HEAD"]);
    assert!(paths(&report["files"]).contains(&"result.txt".to_owned()));
    // Neither is a repository, so git doesn't read their configuration.
    let files = Path::new(report["files_dir"].as_str().unwrap());
    for dir in [files.to_owned(), files.join("bare")] {
        let found = std::process::Command::new("git")
            .args(["rev-parse", "--git-dir"])
            .current_dir(dir)
            .env("GIT_CEILING_DIRECTORIES", there.dir.path())
            .output()
            .unwrap();
        assert!(!found.status.success());
    }
}
