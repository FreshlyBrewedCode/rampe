//! Two computers on loopback: one publishes and serves, the other syncs, fetches and runs. All
//! through the real command.

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Lines};
use std::process::{Child, ChildStdout, Stdio};
use std::time::{Duration, Instant};

use common::{Machine, check};
use serde_json::Value;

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
    let args = [
        "serve",
        "--listen",
        "127.0.0.1:0",
        "--unauthenticated-for-development",
    ];
    let mut server = Background::start(machine, &args);
    let url = server.line()["listening"].as_str().unwrap().to_owned();
    let args = ["server", "invite", "--url", &url, "--name", "lab"];
    let link = machine.json(0, &args)["link"].as_str().unwrap().to_owned();
    (server, link)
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
