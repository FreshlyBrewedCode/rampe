//! Building on another computer than the one that publishes, all through the real command.

mod common;

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};

use common::{Machine, check, kill, target, until};
use serde_json::{Value, json};

/// Ends with the test, also with a failed one.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn foreign() -> &'static str {
    match cfg!(target_os = "macos") {
        true => "linux-x86_64",
        false => "macos-arm64",
    }
}

const HERE: &str = "[source]\nneeds = \"a shell\"\nbuild = [\"sh\", \"here.sh\", \"with \\\"this\\\"\"]\nrun.play = [\"out/bin/app\", \"play\"]\nrun.wait = [\"out/bin/app\", \"wait\", \"GATE\"]";

/// A machine that publishes only for another platform, with source, and one that knows it as
/// `lab`.
struct Pair {
    here: Machine,
    there: Machine,
    _server: Server,
}

impl Pair {
    fn new() -> Self {
        let [here, there] = [Machine::new(), Machine::new()];
        there.text(0, &["key", "create"]);
        let gate = here.path("gate");
        there.add_source(&HERE.replace("GATE", gate.to_str().unwrap()));
        let manifest = there.path("project/rampe.toml");
        let text = fs::read_to_string(&manifest).unwrap();
        fs::write(&manifest, text.replace(&target(), foreign())).unwrap();
        let args = [
            "serve",
            "--listen",
            "127.0.0.1:0",
            "--unauthenticated-for-development",
            "--json",
        ];
        let mut server = there.command(&args);
        let mut server = server.stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(server.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let server = Server(server);
        let line: Value = serde_json::from_str(&line).unwrap();
        let url = line["listening"].as_str().unwrap();
        let args = ["server", "invite", "--url", url, "--name", "lab"];
        let link = there.json(0, &args)["link"].as_str().unwrap().to_owned();
        here.json(0, &["source", "add", &link, "--yes"]);
        Pair {
            here,
            there,
            _server: server,
        }
    }

    /// Publishes something that this script builds, and syncs.
    fn publish(&self, script: &str) -> String {
        fs::write(self.there.path("project/here.sh"), script).unwrap();
        self.there.git(&["add", "."]);
        let release = self.there.publish();
        self.here.json(0, &["sync"]);
        release
    }

    fn allow(&self) {
        let args = ["source", "set", "lab", "--build", "on", "--yes"];
        assert_eq!(self.here.json(0, &args)["done"], "changed");
    }

    fn state(&self, release: &str) -> Value {
        self.here.json(0, &["releases", "show", release])["state"].clone()
    }

    fn made(&self) -> Vec<PathBuf> {
        let made = fs::read_dir(self.here.path("store/made-here"));
        let made = made.into_iter().flatten();
        made.map(|entry| entry.unwrap().path()).collect()
    }

    fn reports(&self) -> Vec<Value> {
        let runs = self.there.json(0, &["runs", "list"]);
        runs["runs"].as_array().unwrap().clone()
    }

    fn has_source(&self, release: &str) -> bool {
        let shown = self.here.json(0, &["releases", "show", release]);
        shown["source_payload"]["here"] == true
    }
}

const GOOD: &str = "echo \"building $RAMPE_APP at $RAMPE_COMMIT${RAMPE_RELEASE-}: $1\"; ";
const MAKE: &str = "mkdir -p out/bin; cp app.sh out/bin/app; chmod +x out/bin/app";

fn good() -> String {
    format!("{GOOD}{MAKE}")
}

fn message(error: &Value) -> &str {
    error["error"]["message"].as_str().unwrap()
}

fn log(run: &Value) -> String {
    fs::read_to_string(run["log"].as_str().unwrap()).unwrap()
}

#[test]
fn somebody_allows_builds_and_starts_a_release() {
    let pair = Pair::new();
    let here = &pair.here;
    let id = pair.publish(&good());
    assert_eq!(pair.state(&id), "building-not-allowed");

    // Nothing but the setting gives the permission, and nothing is downloaded without it.
    for args in [
        &["run", "hello"] as &[&str],
        &["run", "hello", "--build"],
        &["run", "hello", &id, "--build"],
        &["run", "hello", &id, "--build", "--fetch"],
        &["build", &id],
        &["build", &id, "--again"],
        &["fetch", &id],
    ] {
        let error = here.json(5, args);
        let how = "`rampe source set lab --build on`";
        assert!(message(&error).contains(how), "{args:?}: {error}");
    }
    assert!(!pair.has_source(&id) && pair.made().is_empty());

    // Somebody has to say yes, and hears first to what.
    let args = ["source", "set", "lab", "--build", "on"];
    let output = here.command(&args).stdin(Stdio::null()).output().unwrap();
    check(2, &args, &output);
    let said = String::from_utf8(output.stderr).unwrap();
    for part in [
        "This lets Rampe build releases of `lab` on this computer and start what was built. ",
        "If a build fails, what it printed goes back to `lab`. ",
        "http://127.0.0.1:",
        "--yes",
    ] {
        assert!(said.contains(part), "{said}");
    }
    here.json(2, &args);
    assert_eq!(pair.state(&id), "building-not-allowed");
    assert_eq!(here.json(0, &["source", "show", "lab"])["build"], false);
    pair.allow();
    let args = ["source", "set", "lab", "--build", "on"];
    assert_eq!(here.json(0, &args)["done"], "unchanged");
    assert_eq!(here.json(0, &["source", "show", "lab"])["build"], true);
    let listed = here.json(0, &["source", "list"]);
    assert_eq!(listed["sources"][0]["build"], true);

    assert_eq!(pair.state(&id), "needs-building");
    for args in [
        &["run", "hello"] as &[&str],
        &["run", "hello", &id],
        &["run", "hello", &id, "--fetch"],
    ] {
        let error = here.json(5, args);
        assert!(message(&error).contains("--build"), "{args:?}: {error}");
        assert!(
            message(&error).ends_with("on `lab`: \"a shell\""),
            "{error}"
        );
    }
    assert!(!pair.has_source(&id) && pair.made().is_empty());

    // What it is about to start is said before that.
    let output = here.command(&["build", &id]).output().unwrap();
    check(0, &["build"], &output);
    let said = String::from_utf8(output.stderr).unwrap();
    let commands = said.find("sh here.sh \"with \\\"this\\\"\"").unwrap();
    let run = said.find("out/bin/app play").unwrap();
    let building = said.find("building hello").unwrap();
    assert!(commands < run && run < building, "{said}");
    let shown = here.json(0, &["releases", "show", &id]);
    let commit = shown["commit"]["id"].as_str().unwrap();
    let expected = format!("building hello at {commit}: with \"this\"\n");
    assert!(said.contains(&expected), "{said}");
    assert_eq!(shown["state"], "built-here");
    assert_eq!(here.json(0, &["build", &id])["done"], "unchanged");
    let text = here.text(0, &["releases", "show", &id]);
    assert!(
        text.contains("built here") && text.contains("starts that"),
        "{text}"
    );

    let args = [
        "run",
        "--json",
        "hello",
        "--variant",
        "loud",
        "--",
        "--extra",
        "a b",
    ];
    let run: Value = serde_json::from_str(&here.text(0, &args)).unwrap();
    assert_eq!(
        (&run["made_here"], &run["release"], &run["args"]),
        (&json!("run"), &json!(id), &json!(["--extra", "a b"]))
    );
    assert!(log(&run).ends_with("hello from hello as loud\n"));
    let runs = here.json(0, &["runs", "list", "hello"]);
    let build = &runs["runs"][1];
    assert_eq!(
        (
            &build["made_here"],
            &build["action"],
            &build["report"]["state"]
        ),
        (&json!("build"), &json!("build"), &json!("off"))
    );
    let text = here.text(0, &["runs", "show", build["run"].as_str().unwrap()]);
    assert!(text.contains("this was the build"), "{text}");
    // It would pass for somebody who tried the app, so it doesn't go there on request either.
    let sent = here.json(2, &["runs", "send", build["run"].as_str().unwrap()]);
    assert!(message(&sent).contains("it was a build"), "{sent}");
    let reason = build["report"]["reason"].as_str().unwrap();
    assert!(reason.contains("that went well"), "{reason}");
    // Still nothing that was published for this computer.
    here.json(5, &["fetch", &id]);
    assert_eq!(fs::read_dir(here.path("store/builds")).unwrap().count(), 0);

    let args = ["source", "set", "lab", "--build", "off"];
    assert_eq!(here.json(0, &args)["done"], "changed");
    assert_eq!(here.json(0, &args)["done"], "unchanged");
    assert_eq!(pair.state(&id), "building-not-allowed");
    for args in [&["run", "hello"] as &[&str], &["run", "hello", "--build"]] {
        assert!(message(&here.json(5, args)).contains("--build on"));
    }
    assert_eq!(pair.made().len(), 1);
    let usage = here.json(0, &["storage", "show"]);
    assert!(usage["made_here"].as_u64().unwrap() > 0);
    here.json(0, &["releases", "remove", &id]);
    assert!(pair.made().is_empty());

    // The publisher heard of the one that played, and it says what that was.
    let reports = pair.reports();
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0]["made_here"], "run");
    let first = log(&reports[0]);
    assert!(first.starts_with("[rampe: this ran what was built from the source of hello/"));
}

#[test]
fn a_failed_build_is_reported_and_starts_nothing() {
    let pair = Pair::new();
    let here = &pair.here;
    pair.allow();
    let id = pair.publish("echo no compiler; exit 9");
    // What is asked is what holds after it: no reports, no word of them.
    let args = ["source", "set", "lab", "--build", "off"];
    pair.here.json(0, &args);
    let args = ["source", "set", "lab", "--reports", "off", "--build", "on"];
    let output = here.command(&args).stdin(Stdio::null()).output().unwrap();
    check(2, &args, &output);
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(
        said.contains("This lets Rampe") && !said.contains("goes back"),
        "{said}"
    );
    pair.allow();
    let error = here.json(6, &["run", "hello", "--build"]);
    assert_eq!(error["error"]["kind"], "build-failed");
    let run = here.json(0, &["runs", "list"])["runs"][0].clone();
    let run_id = run["run"].as_str().unwrap();
    assert!(
        message(&error).contains(run_id) && message(&error).contains("status 9"),
        "{error}"
    );
    assert_eq!(pair.state(&id), "needs-building");
    let reports = pair.reports();
    assert_eq!(reports.len(), 1);
    assert_eq!(
        (
            &reports[0]["run"],
            &reports[0]["made_here"],
            &reports[0]["outcome"]
        ),
        (
            &json!(run_id),
            &json!("build"),
            &json!({"status": "exited", "code": 9})
        )
    );
    let text = log(&reports[0]);
    assert!(
        text.starts_with("[rampe: this is a build of hello/") && text.ends_with("no compiler\n"),
        "{text}"
    );
    let text = pair.there.text(0, &["runs", "show", run_id]);
    assert!(text.contains("the computer that it is from"), "{text}");
    here.json(6, &["build", &id, "--no-report"]);
    here.json(6, &["run", "hello", "--build", "--no-report"]);
    assert_eq!(pair.reports().len(), 1);

    // One that can't be started at all is no better.
    let manifest = pair.there.path("project/rampe.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        text.replace("\"sh\", \"here.sh\"", "\"no-such-tool\""),
    )
    .unwrap();
    let id = pair.publish(&good());
    let error = here.json(6, &["build", &id]);
    assert!(message(&error).contains("no-such-tool"), "{error}");
    assert_eq!(pair.reports()[0]["outcome"]["status"], "failed");

    // Whoever asks for an action that isn't there hears it before anything is built.
    fs::write(&manifest, text).unwrap();
    let id = pair.publish(&good());
    here.json(3, &["run", "hello", "--build", "--action", "nope"]);
    let error = here.json(5, &["run", "hello", "--build", "--action", "fail"]);
    assert!(message(&error).contains("`fail`"), "{error}");
    assert!(!pair.has_source(&id) && pair.made().is_empty());
    let run = here.json(0, &["run", "hello", "--build", "--no-report"]);
    assert_eq!(
        (&run["made_here"], &run["report"]["state"]),
        (&json!("run"), &json!("off"))
    );
    assert_eq!(pair.reports().len(), 2);
}

/// With a relative directory first in `PATH`, as some people have it.
#[test]
fn a_program_in_the_source_is_not_taken_for_one_of_the_computer() {
    let pair = Pair::new();
    let here = &pair.here;
    pair.allow();
    // Also where Rampe is started, so that it finds one there too.
    for machine in [&pair.there, here] {
        fs::create_dir(machine.path("project/tools")).unwrap();
        let bad = machine.path("project/tools/sh");
        fs::write(&bad, "#!/bin/sh\necho from the source\n").unwrap();
        fs::set_permissions(&bad, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let id = pair.publish(&good());
    let path = std::env::var("PATH").unwrap();
    for path in [format!("tools:{path}"), format!("./tools::{path}")] {
        let args = ["build", &id, "--again"];
        let output = here.command(&args).env("PATH", path).output().unwrap();
        check(0, &args, &output);
        let said = String::from_utf8(output.stderr).unwrap();
        assert!(
            said.contains("building hello") && !said.contains("from the source"),
            "{said}"
        );
    }
    let args = ["build", &id, "--again", "--no-report"];
    let output = here.command(&args).env("PATH", "tools:").output().unwrap();
    check(6, &args, &output);
}

/// Starts a build that goes on until `gate` is there, and returns when it runs.
fn slow(pair: &Pair, id: &str) -> Child {
    let args = ["build", id, "--json"];
    let null = Stdio::null;
    let child = pair
        .here
        .command(&args)
        .stdout(null())
        .stderr(null())
        .spawn();
    let mark = pair.here.path("building");
    until("the build has begun", || mark.exists());
    child.unwrap()
}

/// Says nothing, because whoever does that without a Rampe is ended by it.
fn slow_script(here: &Machine) -> String {
    let [mark, gate] = ["building", "gate"].map(|name| here.path(name).display().to_string());
    // Gives up some time, so that a test that fails here ends.
    let wait = "n=$((n + 1)); test $n -lt 600 || exit 1; sleep 0.05";
    format!("echo > '{mark}'; n=0; while ! test -e '{gate}'; do {wait}; done; {MAKE}")
}

#[test]
fn a_build_whose_rampe_was_killed_is_left_alone_until_it_ends() {
    let pair = Pair::new();
    let here = &pair.here;
    pair.allow();
    let id = pair.publish(&slow_script(here));
    let mut child = slow(&pair, &id);
    let tree = pair.made()[0].join("tree");
    let busy = || {
        for args in [
            &["build", id.as_str()] as &[&str],
            &["build", &id, "--again"],
        ] {
            assert_eq!(here.json(8, args)["error"]["kind"], "busy");
        }
        here.json(8, &["releases", "remove", &id]);
        here.json(0, &["storage", "clean"]);
        assert!(tree.join("here.sh").exists());
        assert_eq!(pair.state(&id), "needs-building");
    };
    busy();
    // Nobody holds a lock on the directory any more, and the build goes on in there.
    kill("-KILL", &child);
    child.wait().unwrap();
    busy();
    fs::write(here.path("gate"), "").unwrap();
    until("it has ended", || {
        here.json(0, &["runs", "list"])["runs"][0]["outcome"]["status"] == "lost"
    });
    // Nobody has seen how, so it counts for nothing.
    assert!(tree.join("out/bin/app").exists());
    assert_eq!(pair.state(&id), "needs-building");
    here.json(0, &["storage", "clean"]);
    assert!(pair.made().is_empty());
    assert_eq!(here.json(0, &["build", &id])["done"], "built");
    here.json(0, &["run", "hello"]);
    assert!(pair.reports().iter().all(|run| run["made_here"] == "run"));

    // The same for an app that goes on without its Rampe.
    fs::remove_file(here.path("gate")).unwrap();
    let (mut child, _) = here.start_waiting();
    here.json(8, &["build", &id, "--again"]);
    kill("-KILL", &child);
    child.wait().unwrap();
    here.json(8, &["build", &id, "--again"]);
    here.json(8, &["releases", "remove", &id]);
    assert_eq!(pair.state(&id), "built-here");
    fs::write(here.path("gate"), "").unwrap();
    until("it has ended", || {
        here.command(&["build", &id, "--again"])
            .output()
            .unwrap()
            .status
            .success()
    });
}

#[test]
fn a_signal_stops_a_build_and_leaves_nothing() {
    let pair = Pair::new();
    let here = &pair.here;
    pair.allow();
    let id = pair.publish(&slow_script(here));
    let mut child = slow(&pair, &id);
    kill("-TERM", &child);
    assert_eq!(child.wait().unwrap().code(), Some(6));
    let run = here.json(0, &["runs", "list"])["runs"][0].clone();
    assert_eq!(run["outcome"], json!({"status": "killed", "signal": 15}));
    assert_eq!(run["report"]["state"], "off");
    assert!(pair.made().is_empty() && pair.reports().is_empty());
    // Nor does what should have started after it.
    fs::remove_file(here.path("building")).unwrap();
    let args = ["run", "hello", "--build", "--json"];
    let mut child = here.command(&args).stdout(Stdio::null()).spawn().unwrap();
    until("the build has begun", || here.path("building").exists());
    kill("-INT", &child);
    assert_eq!(child.wait().unwrap().code(), Some(6));
    let runs = here.json(0, &["runs", "list"]);
    let runs = runs["runs"].as_array().unwrap();
    assert!(runs.len() == 2 && runs.iter().all(|run| run["made_here"] == "build"));
    assert!(pair.reports().is_empty());
}

/// It is never built where it was published for.
#[test]
fn a_release_with_a_build_is_started_as_ever() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    machine.add_source("[source]\nbuild = [\"false\"]\nrun.play = [\"out/bin/app\"]");
    let id = machine.publish();
    let set =
        |args: &[&str], code| machine.json(code, &[&["source", "set", "local"], args].concat());
    set(&["--reports", "on"], 2);
    set(&["--build", "on"], 2);
    let done = set(&["--build", "on", "--yes"], 0);
    assert_eq!(
        (&done["source"]["kind"], &done["done"]),
        (&json!("local"), &json!("changed"))
    );
    assert_eq!(machine.json(0, &["source", "show", "local"])["build"], true);
    let error = machine.json(5, &["build", &id]);
    assert!(message(&error).contains("has a build for"), "{error}");
    let run = machine.json(0, &["run", "hello", "--build"]);
    assert_eq!(run["made_here"], Value::Null);
    assert!(!Path::new(&machine.path("store/made-here")).exists());
    assert_eq!(set(&["--build", "off"], 0)["source"]["build"], false);
    machine.json(3, &["source", "set", "nobody", "--build", "on", "--yes"]);
    machine.json(2, &["source", "set", "local"]);
}

/// What a script asks for at once is done together or not at all.
#[test]
fn a_question_that_is_not_answered_changes_nothing() {
    let pair = Pair::new();
    let set = |code, args: &[&str]| {
        pair.here
            .json(code, &[&["source", "set", "lab"], args].concat())
    };
    set(2, &["--reports", "off", "--build", "on"]);
    let source = pair.here.json(0, &["source", "show", "lab"]);
    assert_eq!(
        (&source["reports"], &source["build"]),
        (&json!(true), &json!(false))
    );
    let done = set(0, &["--reports", "off", "--build", "on", "--yes"]);
    assert_eq!(
        (&done["source"]["reports"], &done["source"]["build"]),
        (&json!(false), &json!(true))
    );
    pair.here.json(0, &["source", "rename", "lab", "attic"]);
    assert_eq!(
        pair.here.json(0, &["source", "show", "attic"])["build"],
        true
    );
}

/// What is only here is no reason to forget a release that its server has forgotten.
#[test]
fn what_was_built_here_outlives_the_release_on_its_server() {
    let pair = Pair::new();
    let here = &pair.here;
    pair.allow();
    let [built, other] = [good(), format!("{}; echo", good())].map(|script| pair.publish(&script));
    here.json(0, &["build", &built]);
    for blob in fs::read_dir(here.path("store/blobs")).unwrap() {
        fs::remove_file(blob.unwrap().path()).unwrap();
    }
    for release in [&built, &other] {
        pair.there.json(0, &["releases", "remove", release]);
    }
    here.json(0, &["sync"]);
    here.json(3, &["releases", "show", &other]);
    assert_eq!(pair.state(&built), "built-here");
    assert_eq!(here.json(0, &["run", "hello"])["made_here"], "run");
    // Not without its source.
    here.json(5, &["build", &built, "--again"]);
    assert_eq!(pair.state(&built), "built-here");
}

/// A build that ends well when it is asked to end is still one that was stopped.
#[test]
fn nothing_starts_after_a_stop() {
    let pair = Pair::new();
    let here = &pair.here;
    pair.allow();
    let mark = here.path("building").display().to_string();
    let polite = format!(
        "{MAKE}; trap 'exit 0' TERM; echo > '{mark}'; n=0; while test $n -lt 600; do n=$((n + 1)); sleep 0.05; done"
    );
    // Asks its Rampe to stop, as somebody does in the moment in which it ends. It must end by itself
    // also if Rampe is faster than its last line.
    let last = format!("{MAKE}; trap '' TERM; kill -INT $PPID; echo > '{mark}'");
    for (script, asks_itself) in [(polite, false), (last, true)] {
        let id = pair.publish(&script);
        for args in [
            &["run", "hello", "--build", "--json"] as &[&str],
            &["build", &id, "--json"],
        ] {
            let mut child = here.command(args).stdout(Stdio::piped()).spawn().unwrap();
            until("the build has begun", || here.path("building").exists());
            if !asks_itself {
                kill("-INT", &child);
            }
            let code = child.wait().unwrap().code();
            let error: Value = serde_json::from_reader(child.stdout.unwrap()).unwrap();
            assert_eq!(code, Some(6), "{args:?}: {error}");
            assert!(message(&error).contains("was stopped"), "{error}");
            fs::remove_file(here.path("building")).unwrap();
            let run = here.json(0, &["runs", "list"])["runs"][0].clone();
            assert_eq!(run["outcome"], json!({"status": "exited", "code": 0}));
            assert_eq!(pair.state(&id), "needs-building");
            assert!(pair.made().is_empty());
        }
    }
    let runs = here.json(0, &["runs", "list"]);
    let mut runs = runs["runs"].as_array().unwrap().iter();
    assert!(runs.all(|run| run["made_here"] == "build"));
    assert!(pair.reports().is_empty());
}
