//! The real `rampe` command from `key create` to `storage clean`, with a shell script as the app.

mod common;

use std::fs;
use std::time::Instant;

use common::{Machine, check, kill, target, until};
use serde_json::{Value, json};

#[test]
fn says_what_it_was_built_from() {
    let revision = option_env!("RAMPE_REVISION").filter(|r| !r.is_empty());
    let revision = revision.unwrap_or("unknown revision");
    let number = env!("CARGO_PKG_VERSION");
    let text = Machine::new().text(0, &["--version"]);
    assert_eq!(text, format!("rampe {number} ({revision})\n"));
}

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
    // It ran just now.
    let clean = machine.json(0, &["storage", "clean", "--dry-run"]);
    assert_eq!(clean["releases"][0]["detail"], "used-lately");
    let explanation = clean["releases"][0]["explanation"].as_str().unwrap();
    assert!(explanation.contains("24 hours"), "{explanation}");
    machine.forget_use();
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
    machine.forget_use();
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
fn an_unpacking_killed_at_any_moment_leaves_no_half_directory() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    machine.add_source("[source]");
    for file in 0..300 {
        fs::write(machine.path("project").join(format!("f{file}")), "text").unwrap();
    }
    machine.git(&["add", "."]);
    let id = machine.publish();
    let whole = |dir: &std::path::Path| fs::read_dir(dir).unwrap().count() == 304;
    let start = Instant::now();
    let run =
        |to: &std::path::Path| machine.command(&["releases", "unpack", &id, to.to_str().unwrap()]);
    let to = machine.path("first");
    assert!(run(&to).output().unwrap().status.success());
    assert!(whole(&to));
    let time = start.elapsed();
    let mut broken_off = 0;
    for step in 0..20 {
        let to = machine.path(&format!("copy-{step}"));
        let null = std::process::Stdio::null;
        let mut command = run(&to);
        let mut unpacking = command.stdout(null()).stderr(null()).spawn().unwrap();
        std::thread::sleep(time * step / 18);
        let _ = unpacking.kill();
        unpacking.wait().unwrap();
        match to.exists() {
            true => assert!(whole(&to), "step {step}"),
            false => broken_off += 1,
        }
    }
    assert!(broken_off > 0);
}

/// A `git` that comes before the real one in `PATH`. `script` runs first, with the real one as
/// `$GIT` and the number of this call as `$n`.
fn wrap_git(machine: &Machine, script: &str) -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap();
    let mut dirs: Vec<_> = std::env::split_paths(&path).collect();
    let real = dirs.iter().map(|dir| dir.join("git")).find(|p| p.is_file());
    let bin = machine.path("bin");
    fs::create_dir_all(&bin).unwrap();
    let (real, count) = (real.unwrap(), machine.path("count"));
    let text = format!(
        "#!/bin/sh\nGIT='{}'\nn=$(($(cat '{count}' 2>/dev/null || echo 0) + 1))\necho $n > '{count}'\n{script}\nexec \"$GIT\" \"$@\"\n",
        real.display(),
        count = count.display()
    );
    fs::write(bin.join("git"), text).unwrap();
    make_executable(&bin.join("git"));
    dirs.insert(0, bin);
    std::env::join_paths(dirs).unwrap()
}

fn make_executable(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Agents share checkouts, so another one can commit at any moment. Whenever that is, a release
/// that calls itself clean has exactly the files of the commit that it names.
#[test]
fn a_commit_while_publishing_never_makes_a_release_lie() {
    // It adds a file, or commits what was changed before anybody published.
    for (before, during) in [("", "echo new > new.rs"), ("changed", "true")] {
        let (mut refused, mut clean) = (0, 0);
        for moment in 1.. {
            match publish_with_commit_at(moment, before, during) {
                None => break,
                Some(Outcome::Refused) => refused += 1,
                Some(Outcome::Clean) => clean += 1,
                Some(Outcome::Dirty) => {}
            }
        }
        assert!(refused > 0 && clean > 0, "{refused} and {clean}");
    }
}

enum Outcome {
    Refused,
    Clean,
    Dirty,
}

/// Somebody commits right before `rampe publish` calls git for the `moment`th time. Nothing if it
/// doesn't call it that often.
fn publish_with_commit_at(moment: i32, before: &str, during: &str) -> Option<Outcome> {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    machine.add_source("[source]");
    machine.git(&["commit", "--quiet", "-am", "Add source"]);
    if !before.is_empty() {
        machine.change_app(before);
    }
    let project = machine.path("project");
    let script = format!(
        "if [ $n = {moment} ]; then (cd '{}' && {during} && $GIT add . && \
         $GIT -c user.name=Test -c user.email=test@example.com -c commit.gpgsign=false \
         commit --quiet -m Meanwhile) >&2 || exit 9; fi",
        project.display()
    );
    let path = wrap_git(&machine, &script);
    let mut command = machine.command(&["publish", "--json"]);
    let output = command.env("PATH", path).output().unwrap();
    let calls = fs::read_to_string(machine.path("count")).unwrap();
    if calls.trim().parse::<i32>().unwrap() < moment {
        return None;
    }
    let release: Value = serde_json::from_slice(&output.stdout).unwrap();
    if !output.status.success() {
        assert!(message(&release).contains("Publish again"), "{release}");
        return Some(Outcome::Refused);
    }
    if release["commit"]["dirty"] == true {
        return Some(Outcome::Dirty);
    }
    let id = release["release"].as_str().unwrap();
    machine.json(0, &["releases", "unpack", id, "../copy"]);
    let git = |args: &[&str]| {
        let mut git = std::process::Command::new("git");
        let output = git.args(args).current_dir(&project).output().unwrap();
        assert!(output.status.success(), "{args:?}");
        output.stdout
    };
    let commit = release["commit"]["id"].as_str().unwrap();
    let names = String::from_utf8(git(&["ls-tree", "-r", "--name-only", commit])).unwrap();
    let copy = machine.path("copy");
    assert_eq!(names.lines().count(), fs::read_dir(&copy).unwrap().count());
    for name in names.lines() {
        let there = git(&["show", &format!("{commit}:{name}")]);
        assert!(
            there == fs::read(copy.join(name)).unwrap(),
            "{moment}: {name}"
        );
    }
    Some(Outcome::Clean)
}

#[test]
fn a_filter_of_the_repository_never_runs_and_that_of_the_person_does() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    machine.add_source("[source]");
    fs::write(machine.path("project/.gitattributes"), "app.sh filter=f\n").unwrap();
    machine.git(&["add", "."]);
    machine.git(&["commit", "--quiet", "-m", "Filter"]);
    let log = machine.path("log");
    let filter = |name: &str| {
        let path = machine.path(name);
        let script = format!("#!/bin/sh\necho {name} >> '{}'\ncat\n", log.display());
        fs::write(&path, script).unwrap();
        make_executable(&path);
        path.to_str().unwrap().to_owned()
    };
    machine.git(&["config", "filter.f.clean", &filter("theirs")]);
    let publish = |environment: &[(&str, &std::path::Path)]| {
        let _ = fs::remove_file(&log);
        // So that git has to look at the content.
        let app = machine.path("project/app.sh");
        let app = fs::File::options().write(true).open(app).unwrap();
        let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        app.set_modified(hour_ago).unwrap();
        let mut command = machine.command(&["publish", "--dry-run", "--json"]);
        command.envs(environment.iter().copied());
        let output = command.output().unwrap();
        check(0, &["publish"], &output);
        let planned: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(planned["commit"]["dirty"], false);
        fs::read_to_string(&log).unwrap_or_default()
    };
    assert_eq!(publish(&[]), "");
    // `git config` would look for filters there, and `git status` not.
    assert_eq!(
        publish(&[("GIT_CONFIG", std::path::Path::new("/dev/null"))]),
        ""
    );

    let own = machine.path("gitconfig");
    let text = format!("[filter \"f\"]\n\tclean = {}\n", filter("mine"));
    fs::write(&own, text).unwrap();
    assert_eq!(publish(&[("GIT_CONFIG_GLOBAL", &own)]).trim(), "mine");
}

#[test]
fn a_directory_can_have_any_name() {
    use std::os::unix::ffi::OsStringExt;
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    machine.add_source("[source]");
    let id = machine.publish();
    let to = machine
        .path("")
        .join(std::ffi::OsString::from_vec(b"caf\xe9".to_vec()));
    if fs::create_dir(&to).is_err() {
        // Not every file system takes it.
        return;
    }
    fs::remove_dir(&to).unwrap();
    for json in [&["--json"] as &[&str], &[]] {
        let mut command = machine.command(&["releases", "unpack", &id]);
        let output = command.arg(&to).args(json).output().unwrap();
        check(0, &["releases", "unpack"], &output);
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("caf\u{fffd}")
        );
        assert!(to.join("app.sh").exists());
        fs::remove_dir_all(&to).unwrap();
    }
}

#[test]
fn an_interrupted_unpacking_leaves_nothing() {
    use std::os::unix::process::ExitStatusExt;
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    machine.add_source("[source]");
    for file in 0..2000 {
        fs::write(machine.path("project").join(format!("f{file}")), "text").unwrap();
    }
    machine.git(&["add", "."]);
    let id = machine.publish();
    let base = machine.path("base");
    fs::create_dir(&base).unwrap();
    let names = || fs::read_dir(&base).unwrap().count();
    let to = base.join("copy");
    for (signal, number) in [("-INT", 2), ("-TERM", 15), ("-HUP", 1)] {
        let mut attempts = 0;
        loop {
            attempts += 1;
            assert!(attempts < 20, "it was never in the middle");
            let mut unpacking = machine
                .command(&["releases", "unpack", &id, to.to_str().unwrap()])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            until("it has begun", || names() > 0);
            kill(signal, &unpacking);
            let status = unpacking.wait().unwrap();
            if status.success() {
                fs::remove_dir_all(&to).unwrap();
                continue;
            }
            assert_eq!(status.signal(), Some(number));
            assert_eq!(names(), 0);
            break;
        }
    }
}

#[test]
fn source_goes_with_a_release_unless_told_otherwise() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    machine.add_source("[source]");
    let dry = machine.json(0, &["publish", "--dry-run"]);
    let files = [".gitignore", "app.sh", "build.sh", "rampe.toml"];
    assert_eq!(dry["source_payload"]["files"], files.len());
    // What a hook of another repository sets, says nothing about this one.
    let mut hooked = machine.command(&["publish", "--dry-run", "--json"]);
    for name in ["GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"] {
        hooked.env(name, "/nonexistent");
    }
    let hooked = hooked.output().unwrap();
    check(0, &["publish", "in a hook"], &hooked);
    let hooked: Value = serde_json::from_slice(&hooked.stdout).unwrap();
    assert_eq!(hooked, dry);
    assert_eq!(dry["source_payload"]["unpublished"], json!([]));
    assert_eq!(dry["source_build"], Value::Null);
    let output = machine.command(&["publish"]).output().unwrap();
    check(0, &["publish"], &output);
    let warning = String::from_utf8(output.stderr).unwrap();
    assert!(!warning.contains("[source]"), "{warning}");
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("of it source")
    );

    let list = machine.json(0, &["releases", "list"]);
    let id = list["releases"][0]["release"].as_str().unwrap();
    let shown = machine.json(0, &["releases", "show", id]);
    assert_eq!(shown["source"], "local", "where it is from, as ever");
    assert_eq!(shown["source_payload"]["here"], true);
    assert_eq!(
        (&shown["format"], &shown["source_build"]),
        (&json!(1), &Value::Null)
    );
    let id = shown["release"].as_str().unwrap();
    let text = machine.text(0, &["releases", "show", id]);
    assert!(
        text.contains(&format!("`rampe releases unpack hello/{id} DIR`")),
        "{text}"
    );
    let verified = machine.json(0, &["releases", "verify"]);
    let kinds = verified["releases"][0]["files"].as_array().unwrap();
    assert_eq!(
        (&kinds[0]["kind"], &kinds[1]["kind"]),
        (&json!("build"), &json!("source"))
    );

    let unpacked = machine.json(0, &["releases", "unpack", id, "../copy"]);
    assert_eq!(unpacked["done"], "unpacked");
    let dir = fs::canonicalize(machine.path("copy")).unwrap();
    assert_eq!(unpacked["dir"], dir.to_str().unwrap());
    assert!(dir.join("build.sh").exists() && !dir.join("out").exists());
    let again = machine.json(2, &["releases", "unpack", id, "../copy"]);
    assert!(message(&again).contains("exists already"), "{again}");
    let inside = machine.json(2, &["releases", "unpack", id, "../store/copy"]);
    assert!(message(&inside).contains("inside of the store"), "{inside}");

    fs::write(machine.path("project/forgotten"), "").unwrap();
    let refused = machine.json(2, &["publish"]);
    assert!(message(&refused).contains("forgotten"), "{refused}");
    machine.json(2, &["publish", "--dry-run"]);
    let without = machine.json(0, &["publish", "--no-source"]);
    assert_eq!(without["source_payload"], Value::Null);
    let id = without["release"].as_str().unwrap();
    let error = machine.json(5, &["releases", "unpack", id, "../none"]);
    assert!(message(&error).contains("doesn't carry"), "{error}");
}

#[test]
fn a_release_shows_how_its_source_is_built() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    machine.add_source(
        "[source]\nexclude = [\"two words\", \"art\"]\ntargets = [\"linux-arm64\", \"macos-arm64\"]\n\
         needs = \"a shell\"\nbuild = [\"sh\", \"build.sh\"]\nrun.play = [\"out/bin/app\", \"a b\"]",
    );
    fs::write(machine.path("project/two words"), "").unwrap();
    fs::create_dir(machine.path("project/art")).unwrap();
    fs::write(machine.path("project/art/raw"), "").unwrap();
    let says = json!({
        "left_out": ["art", "two words"], "targets": ["linux-arm64", "macos-arm64"],
        "needs": "a shell", "build": ["sh", "build.sh"], "run": {"play": ["out/bin/app", "a b"]},
    });
    let lines = [
        ["left out", "art, \"two words\""],
        ["built on", "linux-arm64, macos-arm64"],
        ["needs", "\"a shell\""],
        ["build", "sh build.sh"],
        ["run play", "out/bin/app \"a b\""],
    ];
    let is_shown = |text: &str| {
        for [name, value] in lines {
            let has = |line: &str| line.trim().starts_with(name) && line.ends_with(value);
            assert!(text.lines().any(has), "{name}: {text}");
        }
    };
    let dry = machine.json(0, &["publish", "--dry-run"]);
    assert_eq!(dry["source_build"], says);
    is_shown(&machine.text(0, &["publish", "--dry-run"]));
    let published = machine.json(0, &["publish"]);
    assert_eq!(published["format"], 3);
    // `source` is where it is from, as ever.
    assert_eq!(
        (&published["source"], &published["source_build"]),
        (&json!("local"), &says)
    );
    let id = published["release"].as_str().unwrap();
    is_shown(&machine.text(0, &["releases", "show", id]));
    let listed = machine.json(0, &["releases", "list"]);
    assert_eq!(listed["releases"][0]["source_build"], says);
    // The build for this platform is as good as any.
    assert_eq!(published["state"], "ready");
    machine.json(0, &["run", "hello", id]);
    machine.json(0, &["releases", "verify", id]);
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

/// The message of an error.
fn message(error: &Value) -> &str {
    error["error"]["message"].as_str().unwrap()
}

#[test]
fn a_choice_that_was_not_made_is_made_or_asked_for() {
    let machine = Machine::new();
    machine.choose_variants();
    machine.text(0, &["key", "create"]);
    let args = ["publish", "--revision", "dusk-study 4f2a1c9"];
    let plan = machine.json(0, &[&args[..], &["--dry-run"]].concat());
    assert_eq!(plan["revision"], "dusk-study 4f2a1c9");
    let release = machine.json(0, &args);
    assert_eq!(release["format"], 2);
    assert_eq!(release["revision"], "dusk-study 4f2a1c9");
    let id = release["release"].as_str().unwrap();
    let shown = machine.text(0, &["releases", "show", id]);
    for part in [
        "revision   dusk-study 4f2a1c9",
        "as split by default",
        "needs a variant, hidden",
        "only for bench",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }

    let run = machine.json(0, &["run", "hello"]);
    assert_eq!(
        (&run["action"], &run["variant"]),
        (&"play".into(), &"split".into())
    );
    assert_eq!(run["args"], json!([]));
    let stored = run["log"]
        .as_str()
        .unwrap()
        .replace("output.log", "run.json");
    let stored: Value = serde_json::from_slice(&fs::read(stored).unwrap()).unwrap();
    assert_eq!(stored.get("args"), None, "nothing new without a need");

    let error = machine.json(2, &["run", "hello", "--action", "bench"]);
    assert!(message(&error).contains("needs a variant"), "{error}");
    assert!(message(&error).ends_with("--variant: long"), "{error}");
    let error = machine.json(2, &["run", "hello", "--variant", "long"]);
    assert!(
        message(&error).contains("`long` is not for the action `play`"),
        "{error}"
    );
    machine.json(3, &["run", "hello", "--variant", "wide"]);
    // None of these became a run.
    let runs = machine.json(0, &["runs", "list"]);
    assert_eq!(runs["runs"].as_array().unwrap().len(), 1);
    for bad in [
        "",
        " ",
        "one\ntwo",
        "a\u{1b}[2J",
        "a\u{202e}b",
        "a\u{200f}b",
        "\u{200b}",
        &"r".repeat(101),
    ] {
        machine.json(2, &["publish", "--dry-run", "--revision", bad]);
    }
}

#[test]
fn extra_arguments_are_recorded_and_change_nothing_else() {
    let machine = Machine::new();
    machine.choose_variants();
    machine.text(0, &["key", "create"]);
    machine.publish();
    let odd = "x\u{1b}[2J\noutcome    exited with 0";
    let extra = ["--json", "RAMPE_STORE=/tmp/x", "", "a b", odd];
    let args = ["--json", "run", "hello", "--"];
    let args = [&args[..], &extra].concat();
    let output = machine.command(&args).output().unwrap();
    check(0, &args, &output);
    let run: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(run["args"], json!(extra));
    let log = fs::read_to_string(run["log"].as_str().unwrap()).unwrap();
    // The five variables that Rampe sets itself.
    assert_eq!(
        log,
        format!("split: play look=split {}\n5\n", extra.join(" "))
    );

    let shown = machine.text(0, &["runs", "show", run["run"].as_str().unwrap()]);
    let line = shown.lines().find(|l| l.starts_with("arguments")).unwrap();
    assert!(
        line.ends_with(
            r#"--json RAMPE_STORE=/tmp/x "" "a b" "x\u{1b}[2J\noutcome    exited with 0""#
        ),
        "{line}"
    );
    let mut outcomes = shown.lines().filter(|l| l.starts_with("outcome"));
    assert!(
        outcomes.next().is_some() && outcomes.next().is_none(),
        "{shown}"
    );
    // Without the two dashes they are arguments of Rampe, which doesn't know them.
    let args = ["run", "hello", "newest", "--seed=7"];
    check(2, &args, &machine.command(&args).output().unwrap());
}

#[test]
fn a_hidden_action_is_never_started_by_itself() {
    let machine = Machine::new();
    machine.choose_variants();
    let path = machine.path("project/rampe.toml");
    let manifest = fs::read_to_string(&path).unwrap();
    // The hidden one comes first, and would start without a choice.
    let start = manifest.find("[[action]]").unwrap();
    let second = manifest.rfind("[[action]]").unwrap();
    let end = manifest.find("[[variant]]").unwrap();
    let bench = manifest[second..end].replace("requires_variant = true\n", "");
    let parts = [
        &manifest[..start],
        &bench,
        &manifest[start..second],
        &manifest[end..],
    ];
    fs::write(&path, parts.concat()).unwrap();
    machine.text(0, &["key", "create"]);
    let release = machine.json(0, &["publish"]);
    assert_eq!(release["actions"][0]["id"], "bench");
    assert_eq!(machine.json(0, &["run", "hello"])["action"], "play");
    let args = ["run", "hello", "--action", "bench"];
    assert_eq!(machine.json(0, &args)["action"], "bench");
}

/// What doesn't fit together is refused by whoever publishes it, and by whoever reads a record in
/// which another program signed it all the same.
#[test]
fn what_does_not_fit_is_neither_published_nor_run() {
    let machine = Machine::new();
    machine.choose_variants();
    machine.text(0, &["key", "create"]);
    let id = machine.publish();
    let path = machine.path("project/rampe.toml");
    let manifest = fs::read_to_string(&path).unwrap();
    let signature = machine.record(&id).with_file_name("release.sig");
    let good = [
        fs::read(machine.record(&id)).unwrap(),
        fs::read(&signature).unwrap(),
    ];
    type Change = fn(&mut Value);
    let cases: [(&str, &str, Change, &str); 8] = [
        (
            "default_variant = \"split\"",
            "default_variant = \"ivy\"",
            |r| r["actions"][0]["default_variant"] = json!("ivy"),
            "doesn't exist",
        ),
        (
            "default_variant = \"split\"",
            "default_variant = \"long\"",
            |r| r["actions"][0]["default_variant"] = json!("long"),
            "not for that action",
        ),
        (
            "actions = [\"play\"]",
            "actions = [\"fly\"]",
            |r| r["variants"][0]["actions"] = json!(["fly"]),
            "not an action",
        ),
        (
            "actions = [\"bench\"]",
            "actions = []",
            |r| r["variants"][1]["actions"] = json!([]),
            "for no action",
        ),
        (
            "actions = [\"bench\"]",
            "actions = [\"play\"]",
            |r| r["variants"][1]["actions"] = json!(["play"]),
            "requires a variant",
        ),
        (
            "label = \"Play\"",
            "label = \"Play\"\nhidden = true",
            |r| r["actions"][0]["hidden"] = json!(true),
            "are hidden",
        ),
        (
            "label = \"Play\"",
            "label = \"Play\"\nsecret = true",
            |r| r["actions"][0]["secret"] = json!(true),
            "unknown field",
        ),
        (
            "actions = [\"play\"]",
            "action = \"play\"",
            |r| r["variants"][0]["action"] = json!("play"),
            "unknown field",
        ),
    ];
    for (from, to, change, reason) in cases {
        assert!(manifest.contains(from), "{from}");
        fs::write(&path, manifest.replacen(from, to, 1)).unwrap();
        let error = machine.json(2, &["publish"]);
        assert!(message(&error).contains(reason), "{reason}: {error}");
        refused(&machine, &id, change, reason);
        fs::write(machine.record(&id), &good[0]).unwrap();
        fs::write(&signature, &good[1]).unwrap();
    }
    // What only a record can get wrong.
    let cases: [(Change, &str); 4] = [
        (
            |r| r["revision"] = json!("a\u{1b}[2J"),
            "control characters",
        ),
        (
            |r| r["revision"] = json!("r".repeat(101)),
            "longer than 100",
        ),
        (|r| r["format"] = json!(1), "came with format 2"),
        (|r| r["format"] = json!(4), "update Rampe"),
    ];
    for (change, reason) in cases {
        refused(&machine, &id, change, reason);
        fs::write(machine.record(&id), &good[0]).unwrap();
        fs::write(&signature, &good[1]).unwrap();
    }
    machine.sign_changed(&id, |_| {});
    machine.json(0, &["run", "hello", &id]);
}

#[track_caller]
fn refused(machine: &Machine, id: &str, change: fn(&mut Value), reason: &str) {
    machine.sign_changed(id, change);
    let error = machine.json(4, &["run", "hello", id]);
    assert!(message(&error).contains(reason), "{reason}: {error}");
    let list = machine.json(0, &["releases", "list"]);
    assert_eq!(list["releases"], json!([]));
    let listed = list["refused"][0]["reason"].as_str().unwrap();
    assert!(listed.contains(reason), "{listed}");
}

#[test]
fn the_cleanup_policy_is_shown_and_changed() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    let old = machine.publish();
    machine.change_app("new");
    machine.publish();
    let policy = |args: &[&str]| machine.json(0, &[&["storage", "policy"], args].concat());
    let known = policy(&[]);
    assert_eq!(known["policy"]["keep_newest"], 5);
    assert_eq!(known["automatic"], false);
    assert_eq!(known["last_cleanup"], Value::Null);
    assert!(known.get("remote_policy").is_none() && known.get("changed").is_none());
    assert!(!machine.path("store/policy.toml").exists());

    // On this machine nothing keeps anybody from being strict.
    let changed = policy(&[
        "--keep-newest",
        "1",
        "--keep-days",
        "0",
        "--automatic",
        "on",
    ]);
    assert_eq!(
        (&changed["changed"], &changed["automatic"]),
        (&true.into(), &true.into())
    );
    assert_eq!(changed["planned"]["releases"][1]["release"], *old);
    assert_eq!(changed["planned"]["releases"][1]["keep"], false);
    let text = fs::read_to_string(machine.path("store/policy.toml")).unwrap();
    assert_eq!(text, "keep_newest = 1\nkeep_days = 0\nautomatic = true\n");
    assert_eq!(policy(&["--automatic", "on"])["changed"], false);
    let text = machine.text(0, &["storage", "policy", "--automatic", "off"]);
    assert!(
        text.contains("Nothing was removed yet") && text.contains("only when asked"),
        "{text}"
    );

    machine.json(0, &["storage", "clean"]);
    let last = machine.json(0, &["storage", "show"])["last_cleanup"].clone();
    assert_eq!(
        (&last["expired"], &last["automatic"]),
        (&1.into(), &false.into())
    );
    assert!(last["freed"].as_u64().unwrap() > 0);
    let text = machine.text(0, &["storage", "show"]);
    assert!(text.contains("releases expired: 1"), "{text}");

    for bad in [
        &["--keep-newest", "-1"][..],
        &["--keep-days", "1.5"],
        &["--max-total-mb", "all"],
        &["--automatic", "maybe"],
        &["--automatic"],
    ] {
        machine.text(2, &[&["storage", "policy"], bad].concat());
    }
}

#[test]
fn a_record_that_cannot_be_read_is_named_where_it_blocks_cleanup() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    let old = machine.publish();
    machine.change_app("newer");
    let bad = machine.publish();
    machine.change_app("newest");
    machine.publish();
    let policy = "keep_newest = 0\nkeep_days = 0\n";
    fs::write(machine.path("store/policy.toml"), policy).unwrap();
    fs::write(machine.record(&bad), "{\"format\": 99}").unwrap();

    for args in [&["storage", "clean"][..], &["storage", "show"]] {
        let text = machine.text(0, args);
        assert!(text.contains("no release loses its files"), "{text}");
        let remove = format!("rampe releases remove hello/{bad}");
        assert!(text.contains(&remove), "{text}");
        assert_eq!(machine.json(0, args)["blocked_by"][0]["release"], *bad);
    }
    // And doing that helps.
    machine.text(0, &["releases", "remove", &bad]);
    let clean = machine.json(0, &["storage", "clean"]);
    assert_eq!(clean["blocked_by"], serde_json::json!([]));
    let shown = machine.json(0, &["releases", "show", &old]);
    assert_eq!(shown["state"], "expired");
}
