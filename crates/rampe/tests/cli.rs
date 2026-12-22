//! The real `rampe` command from `key create` to `storage clean`, with a shell script as the app.

mod common;

use std::fs;
use std::time::Instant;

use common::{Machine, check, kill, target, until};
use serde_json::Value;

#[test]
fn from_a_key_to_a_clean_store() {
    let machine = Machine::new();
    let error = machine.json(3, &["publish"]);
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("rampe key create"), "{message}");

    let key = machine.json(0, &["key", "create"]);
    assert_eq!(machine.json(0, &["key", "show"]), key);
    machine.json(2, &["key", "create"]);

    let plan = machine.json(0, &["publish", "--dry-run"]);
    assert_eq!(plan["builds"][0]["target"], target());
    assert!(!machine.path("project/out").exists());

    let args = ["publish", "--notes", "Listen closely", "--version", "one"];
    let release = machine.json(0, &args);
    assert_eq!(release["title"], "Say hello");
    assert_eq!(release["version"], "one");
    assert_eq!(release["commit"]["dirty"], false);
    assert_eq!(release["state"], "ready");
    assert_eq!(release["key"], key["id"]);
    let id = release["release"].as_str().unwrap();

    let list = machine.json(0, &["releases", "list"]);
    assert_eq!(list["releases"][0], release);
    assert_eq!(machine.json(0, &["releases", "show", id]), release);
    assert_eq!(machine.json(0, &["releases", "show", &id[..18]]), release);
    assert_eq!(
        machine.json(0, &["releases", "verify"])["releases"][0]["ok"],
        true
    );

    let args = ["run", "hello", "--variant", "loud", "--note", "nice"];
    let run = machine.json(0, &args);
    assert_eq!(run["outcome"]["status"], "exited");
    assert_eq!(run["files"][0]["path"], "argument");
    let log = fs::read_to_string(run["log"].as_str().unwrap()).unwrap();
    assert_eq!(log, "hello from hello as loud\n");
    let run_id = run["run"].as_str().unwrap();
    assert_eq!(machine.json(0, &["runs", "show", run_id]), run);
    let shown = machine.text(0, &["runs", "show", run_id]);
    assert!(shown.contains("hello from hello as loud"), "{shown}");

    let failed = machine.json(7, &["run", "hello", id, "--action", "fail"]);
    assert_eq!(failed["outcome"]["code"], 3);
    machine.json(3, &["run", "nothing"]);
    machine.json(3, &["run", "hello", "--action", "fly"]);

    let policy = "keep_newest = 0\nkeep_days = 0\n";
    fs::write(machine.path("store/policy.toml"), policy).unwrap();
    machine.text(0, &["releases", "pin", id]);
    let clean = machine.json(0, &["storage", "clean", "--dry-run"]);
    assert_eq!(clean["releases"][0]["reason"], "pinned");
    machine.json(8, &["releases", "remove", id]);
    machine.text(0, &["releases", "unpin", id]);
    let clean = machine.json(0, &["storage", "clean"]);
    assert_eq!(clean["releases"][0]["reason"], "old");
    assert_eq!(
        machine.json(5, &["run", "hello"])["error"]["kind"],
        "unavailable"
    );
    assert_eq!(
        machine.json(0, &["storage", "show"])["payloads"].as_u64(),
        Some(0)
    );
    assert_eq!(machine.json(0, &["runs", "list"])["runs"][1], run);
    machine.text(0, &["releases", "remove", id]);
    let list = machine.json(0, &["releases", "list"]);
    assert_eq!(list["releases"].as_array().unwrap().len(), 0);
    assert!(!machine.path("home").exists());
}

#[test]
fn a_dirty_tree_is_recorded() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    fs::write(machine.path("project/new.txt"), "").unwrap();
    let output = machine.command(&["publish", "--json"]).output().unwrap();
    check(0, &["publish"], &output);
    let release: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(release["commit"]["dirty"], true);
    assert!(release["version"].as_str().unwrap().ends_with("+changes"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("warning: the working tree"));
}

#[test]
fn failed_builds_and_missing_programs_publish_nothing() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    let script = machine.path("project/build.sh");
    fs::write(&script, "exit 9").unwrap();
    assert_eq!(
        machine.json(6, &["publish"])["error"]["kind"],
        "build-failed"
    );
    fs::write(&script, "mkdir -p out/bin; cp app.sh out/bin/app").unwrap();
    let error = machine.json(2, &["publish"]);
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("not executable"), "{message}");
    let list = machine.json(0, &["releases", "list"]);
    assert_eq!(list["releases"].as_array().unwrap().len(), 0);
}

#[test]
fn a_changed_release_does_not_run() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    let id = machine.publish();
    let dir = machine.path("store/releases/local/hello").join(&id);
    let path = dir.join("release.json");
    let record = fs::read_to_string(&path).unwrap();
    fs::write(&path, record.replace("bin/app", "bin/bad")).unwrap();
    assert_eq!(
        machine.json(4, &["run", "hello", &id])["error"]["kind"],
        "refused"
    );
    machine.json(3, &["run", "hello"]);
    let verified = machine.json(4, &["releases", "verify"]);
    assert_eq!(verified["releases"][0]["ok"], false);
    let list = machine.json(0, &["releases", "list"]);
    assert_eq!(list["refused"][0]["release"], id);
    let runs = machine.json(0, &["runs", "list"]);
    assert_eq!(runs["runs"].as_array().unwrap().len(), 0);
}

#[test]
fn an_interrupt_ends_the_app_and_is_recorded() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    machine.publish();
    let (mut rampe, run) = machine.start_waiting();
    kill("-INT", &rampe);
    assert_eq!(rampe.wait().unwrap().code(), Some(7));
    assert_eq!(machine.status(&run), "killed");
}

#[test]
fn a_killed_launcher_leaves_a_running_app_and_then_a_lost_run() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    let id = machine.publish();
    let policy = "keep_newest = 0\nkeep_days = 0\n";
    fs::write(machine.path("store/policy.toml"), policy).unwrap();
    let (mut rampe, run) = machine.start_waiting();
    rampe.kill().unwrap();
    rampe.wait().unwrap();

    // The app itself lives on, so its files are safe.
    assert_eq!(machine.status(&run), "running");
    let clean = machine.json(0, &["storage", "clean"]);
    assert_eq!(clean["releases"][0]["reason"], "in-use");
    machine.json(8, &["releases", "remove", &id]);

    fs::write(machine.path("gate"), "").unwrap();
    until("the run is lost", || machine.status(&run) == "lost");
    let clean = machine.json(0, &["storage", "clean"]);
    assert_eq!(clean["releases"][0]["reason"], "old");
    let settled = machine.json(0, &["runs", "show", &run]);
    assert_eq!(settled["outcome"]["status"], "lost");
    assert_eq!(settled["files"][0]["path"], "argument");
}

#[test]
fn a_publisher_killed_at_any_moment_leaves_a_sound_store() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    // Large and incompressible enough that packing takes a moment.
    let noise: String = (0..60_000u64)
        .map(|n| format!("{:x}", n.wrapping_mul(0x9e37_79b9_7f4a_7c15)))
        .collect();
    fs::create_dir(machine.path("project/out")).unwrap();
    for file in 0..2 {
        let path = machine.path("project/out").join(format!("noise-{file}"));
        fs::write(path, format!("{file}{noise}")).unwrap();
    }
    let start = Instant::now();
    machine.publish();
    let whole = start.elapsed();
    for step in 0..20 {
        let mut publisher = machine
            .command(&["publish"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(whole * step / 18);
        let _ = publisher.kill();
        publisher.wait().unwrap();
    }

    let verified = machine.json(0, &["releases", "verify"]);
    let releases = verified["releases"].as_array().unwrap();
    assert!(!releases.is_empty() && releases.len() <= 21);
    for release in releases {
        assert_eq!(release["files"][0]["state"], "ok");
    }
    machine.json(0, &["storage", "clean"]);
    assert_eq!(machine.json(0, &["storage", "show"])["temporary"], 0);
    machine.publish();
}

#[test]
fn an_app_learns_nothing_of_rampes_own_settings() {
    let machine = Machine::new();
    let script = "#!/bin/sh\nenv | grep ^RAMPE_ | cut -d= -f1 | sort\n";
    fs::write(machine.path("project/app.sh"), script).unwrap();
    machine.text(0, &["key", "create"]);
    machine.publish();
    // `RAMPE_STORE` is set for every command here.
    let mut run = machine.command(&["run", "hello", "--json"]);
    let output = run.env("RAMPE_SURPRISE", "1").output().unwrap();
    check(0, &["run"], &output);
    let run: Value = serde_json::from_slice(&output.stdout).unwrap();
    let log = fs::read_to_string(run["log"].as_str().unwrap()).unwrap();
    assert_eq!(
        log,
        "RAMPE_APP\nRAMPE_RELEASE\nRAMPE_RUN_DIR\nRAMPE_RUN_ID\n"
    );
}
