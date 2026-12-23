//! Releases that travel through a repository on GitHub, all through the real command. GitHub is a
//! small one on loopback.

mod common;
#[path = "../../rampe-core/tests/common/github.rs"]
mod fake;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use common::{Machine, kill, until};
use fake::{Answer, GitHub, REPOSITORY, has_secret};
use serde_json::{Value, json};

fn message(error: &Value) -> &str {
    error["error"]["message"].as_str().unwrap()
}

/// Exports a release and publishes it as `scripts/publish-github` would.
fn give(there: &Machine, github: &GitHub, release: &str) -> Value {
    let dir = there.path(release);
    let args = ["releases", "export", release, dir.to_str().unwrap()];
    let exported = there.json(0, &args);
    github.publish_dir(exported["tag"].as_str().unwrap(), &dir);
    exported
}

/// Adds the repository as `apps` and makes it lead to the small GitHub.
fn add(here: &Machine, there: &Machine, github: &GitHub) {
    let invite = ["key", "invite", "--repository", REPOSITORY];
    let link = there.json(0, &invite)["link"].as_str().unwrap().to_owned();
    here.json(0, &["source", "add", &link, "--yes"]);
    lead(here, github);
}

fn lead(here: &Machine, github: &GitHub) {
    let file = here.path("store/github/apps.toml");
    let text = fs::read_to_string(&file).unwrap();
    let new = text.replace("https://api.github.com", &github.url());
    assert_ne!(text, new);
    fs::write(&file, new).unwrap();
}

#[test]
fn a_release_travels_through_a_repository() {
    let [here, there] = [Machine::new(), Machine::new()];
    let github = GitHub::start();
    there.text(0, &["key", "create"]);
    let release = there.publish();
    let exported = give(&there, &github, &release);
    assert_eq!(exported["tag"], format!("rampe/hello/{release}"));
    assert_eq!(exported["has_source"], false);
    let files = exported["files"].as_array().unwrap();
    assert_eq!(
        (files.len(), &files[0]["name"]),
        (3, &json!("release.json"))
    );
    let dir = there.path(&release);
    let again = ["releases", "export", &release, dir.to_str().unwrap()];
    assert!(message(&there.json(2, &again)).contains("exists already"));

    let invite = there.json(0, &["key", "invite", "--repository", REPOSITORY]);
    let link = invite["link"].as_str().unwrap();
    assert!(
        link.starts_with("rampe://source?repository=owner"),
        "{link}"
    );
    assert!(link.ends_with("&name=apps"));
    // Trusting somebody is never the default, and what it means is said.
    let asked = here.command(&["source", "add", link]).output().unwrap();
    assert_eq!(asked.status.code(), Some(2));
    let text = String::from_utf8(asked.stderr).unwrap();
    assert!(text.contains("owner/apps on GitHub") && text.contains(invite["id"].as_str().unwrap()));
    assert_eq!(here.json(0, &["source", "list"])["sources"], json!([]));
    let added = here.json(0, &["source", "add", link, "--yes"]);
    assert_eq!(
        (&added["source"]["kind"], &added["source"]["repository"]),
        (&json!("github"), &json!(REPOSITORY))
    );
    assert_eq!(added["source"]["reports"], false);
    lead(&here, &github);

    let synced = here.json(0, &["sync"]);
    assert_eq!(synced["sources"][0]["new"][0]["release"], *release);
    assert_eq!(synced["sources"][0]["unfinished"], Value::Null);
    let shown = here.json(0, &["releases", "show", &release]);
    assert_eq!(
        (&shown["repository"], &shown["state"]),
        (&json!(REPOSITORY), &json!("available"))
    );
    assert!(
        here.text(0, &["releases", "show", &release])
            .contains("owner/apps")
    );
    let run = here.json(0, &["run", "hello", "--fetch", "--note", "from GitHub"]);
    assert_eq!(run["repository"], REPOSITORY);
    for part in ["report", "note_report"] {
        assert_eq!(run[part]["state"], "off");
        assert!(
            run[part]["reason"]
                .as_str()
                .unwrap()
                .contains("nobody takes reports")
        );
    }
    let id = run["run"].as_str().unwrap();
    assert!(
        here.text(0, &["runs", "show", id])
            .contains("nobody takes reports for owner/apps")
    );
    assert!(message(&here.json(2, &["runs", "send", id])).contains("GitHub"));
    assert_eq!(here.json(0, &["runs", "send"])["runs"], json!([]));

    // What only a build server can do says so.
    let name = format!("apps/hello/{release}");
    for args in [
        &["source", "set", "apps", "--reports", "on"][..],
        &["storage", "show", "--source", "apps"],
        &["storage", "clean", "--source", "apps", "--yes"],
        &["storage", "policy", "--source", "apps"],
        &["releases", "pin", &name, "--on-server"],
        &["releases", "remove", &name, "--on-server"],
    ] {
        let error = here.json(2, args);
        assert!(
            message(&error).contains("only possible with a build server"),
            "{error}"
        );
    }
    assert_eq!(here.json(0, &["sync", "--prepare"])["prepared"], json!([]));
}

#[test]
fn a_repository_can_be_prepared_like_a_build_server() {
    let [here, there] = [Machine::new(), Machine::new()];
    let github = GitHub::start();
    there.text(0, &["key", "create"]);
    give(&there, &github, &there.publish());
    add(&here, &there, &github);
    here.json(0, &["sync"]);
    let set = |code, what: &[&str]| here.json(code, &[&["source", "set", "apps"], what].concat());
    let before = here.json(0, &["source", "show", "apps"]);
    assert_eq!(
        (&before["prepare"], &before["prepare_new_apps"]),
        (&json!({"hello": "nothing"}), &json!("nothing"))
    );
    // One part of it is refused, so nothing changes.
    let error = set(2, &["--prepare", "hello=all", "--reports", "off"]);
    assert!(message(&error).contains("only possible with a build server"));
    set(3, &["--prepare", "nobody=all"]);
    assert_eq!(here.json(0, &["source", "show", "apps"]), before);

    let changed = set(
        0,
        &["--prepare", "hello=newest", "--prepare-new-apps", "all"],
    );
    assert_eq!(changed["done"], "changed");
    assert_eq!(changed["source"]["prepare"], json!({"hello": "newest"}));
    assert_eq!(changed["source"]["prepare_new_apps"], "all");
    assert_eq!(set(0, &["--prepare", "hello=newest"])["done"], "unchanged");
    let shown = here.text(0, &["source", "show", "apps"]);
    assert!(shown.contains("prepares newest of hello"), "{shown}");
    let list = here.text(0, &["source", "list"]);
    assert!(list.contains("prepares newest of apps/hello"), "{list}");
    let prepared = &here.json(0, &["sync", "--prepare"])["prepared"];
    assert_eq!(prepared.as_array().unwrap().len(), 1, "{prepared}");
    // It starts without a question to anybody.
    github.asked();
    here.json(0, &["run", "hello"]);
    assert!(github.asked().is_empty());
}

#[test]
fn sources_of_both_kinds_are_shown_renamed_and_removed() {
    let [here, there] = [Machine::new(), Machine::new()];
    let github = GitHub::start();
    there.text(0, &["key", "create"]);
    add(&here, &there, &github);
    assert!(
        here.text(0, &["sync"])
            .contains("owner/apps has no Rampe release yet")
    );
    let key = there.json(0, &["key", "show"])["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let server = [
        "source",
        "add",
        "--url",
        "http://127.0.0.1:9",
        "--key",
        &key,
        "--yes",
        "--name",
    ];
    let taken = here.json(2, &[&server[..], &["apps"]].concat());
    assert!(message(&taken).contains("apps"), "{taken}");
    here.json(0, &[&server[..], &["lab"]].concat());
    let repository = [
        "source",
        "add",
        "--repository",
        "Owner/Other.One",
        "--key",
        &key,
        "--yes",
    ];
    let added = here.json(0, &repository);
    assert_eq!(added["source"]["name"], "other-one");
    assert_eq!(added["source"]["api"], "https://api.github.com");
    here.json(0, &["source", "remove", "other-one"]);

    let listed = here.json(0, &["source", "list"]);
    let kinds: Vec<_> = listed["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (&s["name"], &s["kind"]))
        .collect();
    assert_eq!(
        kinds,
        [
            (&json!("apps"), &json!("github")),
            (&json!("lab"), &json!("build-server"))
        ]
    );
    assert_eq!(listed["unusable"], json!([]));
    let text = here.text(0, &["source", "list"]);
    assert!(
        text.contains(&format!("owner/apps at {}", github.url())),
        "{text}"
    );
    assert!(
        here.text(0, &["source", "show", "apps"])
            .contains("stay on this computer")
    );
    assert_eq!(
        here.json(0, &["source", "show", "lab"])["url"],
        "http://127.0.0.1:9"
    );
    here.json(3, &["source", "show", "nobody"]);

    here.json(2, &["source", "rename", "apps", "lab"]);
    let renamed = here.json(0, &["source", "rename", "apps", "games"]);
    assert_eq!(
        (&renamed["source"]["name"], &renamed["before"]),
        (&json!("games"), &json!("apps"))
    );
    here.json(0, &["sync", "games"]);
    here.json(3, &["sync", "apps"]);

    // One that can't be read is said and stops nothing else, and can go.
    fs::write(here.path("store/github/broken.toml"), "?").unwrap();
    let listed = here.json(0, &["source", "list"]);
    assert_eq!(listed["sources"].as_array().unwrap().len(), 2);
    assert_eq!(listed["unusable"][0]["name"], "broken");
    let output = here.command(&["source", "list"]).output().unwrap();
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("`broken` is left out")
    );
    here.json(2, &["source", "show", "broken"]);
    here.json(0, &["source", "remove", "broken"]);
    here.json(0, &["source", "remove", "games"]);
    let listed = here.json(0, &["source", "list"]);
    assert_eq!(
        (
            listed["sources"].as_array().unwrap().len(),
            &listed["unusable"]
        ),
        (1, &json!([]))
    );
}

#[test]
fn a_build_server_that_took_the_name_goes_first() {
    let [here, there] = [Machine::new(), Machine::new()];
    let github = GitHub::start();
    there.text(0, &["key", "create"]);
    let release = there.publish();
    give(&there, &github, &release);
    add(&here, &there, &github);
    // As an older Rampe would do it.
    let other = Machine::new();
    other.text(0, &["key", "create"]);
    let key = other.json(0, &["key", "show"])["key"]
        .as_str()
        .unwrap()
        .to_owned();
    fs::create_dir_all(here.path("store/sources")).unwrap();
    let server = format!("url = \"http://127.0.0.1:9\"\nkeys = [\"{key}\"]\nreports = true\n");
    fs::write(here.path("store/sources/apps.toml"), server).unwrap();
    let listed = here.json(0, &["source", "list"]);
    assert_eq!(listed["sources"][0]["kind"], "build-server");
    let problem = listed["unusable"][0]["problem"].as_str().unwrap();
    assert!(
        problem.contains("rampe source rename apps NEW_NAME"),
        "{problem}"
    );
    here.json(9, &["sync"]);

    let removed = here
        .command(&["source", "remove", "apps"])
        .output()
        .unwrap();
    let text = String::from_utf8(removed.stderr).unwrap();
    assert!(text.contains("again"), "{text}");
    assert_eq!(
        here.json(0, &["sync"])["sources"][0]["new"][0]["release"],
        *release
    );
}

#[test]
fn asking_too_often_is_said_and_fails_nothing() {
    let [here, there] = [Machine::new(), Machine::new()];
    let github = GitHub::start();
    there.text(0, &["key", "create"]);
    add(&here, &there, &github);
    let limited = Answer::new(403).header("x-ratelimit-remaining", 0);
    github.lie(move |_| Some(limited.clone()));
    let synced = here.json(0, &["sync"]);
    let unfinished = &synced["sources"][0]["unfinished"];
    assert_eq!(
        (&unfinished["why"], &synced["sources"][0]["error"]),
        (&json!("asked-too-often"), &Value::Null)
    );
    assert!(unfinished["until"].is_string() && unfinished["message"].is_string());
    assert!(here.text(0, &["sync"]).contains("asked too often"));

    github.lie(|_| Some(Answer::new(404)));
    let failed = here.json(9, &["sync"]);
    let error = failed["sources"][0]["error"]["message"].as_str().unwrap();
    assert!(
        error.contains("not found, or private") && error.contains("rampe source token apps"),
        "{error}"
    );
}

#[test]
fn links_and_arguments_that_say_two_things_are_refused() {
    let here = Machine::new();
    here.text(0, &["key", "create"]);
    let key = here.json(0, &["key", "show"])["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let link = format!("rampe://source?repository=owner/apps&key={key}&name=apps");
    for more in [
        "&url=https://build.example.com",
        "&repository=a/b",
        "&token=x",
    ] {
        here.json(2, &["source", "add", &format!("{link}{more}"), "--yes"]);
    }
    let url = ["--url", "https://build.example.com"];
    for args in [
        &["--repository", "owner/apps", "--key", &key, url[0], url[1]][..],
        &["--repository", "owner/apps"],
        &["--key", &key],
        &[&link, "--repository", "owner/apps", "--key", &key],
        &["--repository", "owner", "--key", &key],
        &[],
    ] {
        let args = [&["source", "add", "--yes"], args].concat();
        assert_eq!(
            here.command(&args).output().unwrap().status.code(),
            Some(2),
            "{args:?}"
        );
    }
    assert!(!here.path("store/github").exists());
}

#[test]
fn a_new_release_is_watched() {
    let [here, there] = [Machine::new(), Machine::new()];
    let github = GitHub::start();
    there.text(0, &["key", "create"]);
    let release = there.publish();
    give(&there, &github, &release);
    add(&here, &there, &github);
    let mut child = here
        .command(&["watch", "--json"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let line: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(line["release"], *release);
    // It ends with the last source.
    here.json(0, &["source", "remove", "apps"]);
    until("it ends", || child.try_wait().unwrap().is_some());
}

#[test]
fn a_repository_whose_file_is_beyond_reading_can_go() {
    let here = Machine::new();
    let file = here.path("store/github/broken.toml");
    here.text(0, &["source", "list"]);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    // Too large, no text, and not for this user. Root may read the last one.
    let bad: [(Vec<u8>, u32); 3] = [
        (b"x".repeat(2_000_000), 0o600),
        (vec![0xff, 0xfe], 0o600),
        (b"?".to_vec(), 0),
    ];
    for (bytes, mode) in bad {
        fs::write(&file, bytes).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        fs::set_permissions(&file, mode).unwrap();
        let removed = here.json(0, &["source", "remove", "broken"]);
        assert_eq!(removed["source"]["name"], "broken", "{removed}");
        assert!(!file.exists());
    }
    here.json(3, &["source", "remove", "broken"]);
}

/// GitHub lists it and doesn't have its files yet.
#[test]
fn a_release_that_is_not_there_yet_is_said() {
    let [here, there] = [Machine::new(), Machine::new()];
    let github = GitHub::start();
    there.text(0, &["key", "create"]);
    let release = there.publish();
    give(&there, &github, &release);
    add(&here, &there, &github);
    github.lie(|asked| asked.path.contains("/assets/").then(|| Answer::new(404)));
    let synced = here.json(0, &["sync"]);
    assert_eq!(synced["sources"][0]["unfinished"]["why"], "missing");
    let text = here.text(0, &["sync"]);
    assert!(text.contains("doesn't find its files"), "{text}");
    assert!(!text.contains("no Rampe release yet"), "{text}");
}

#[test]
fn source_travels_through_a_repository_when_asked_for() {
    let [here, there] = [Machine::new(), Machine::new()];
    let github = GitHub::start();
    there.text(0, &["key", "create"]);
    there.add_source("[source]");
    let release = there.publish();
    let dir = there.path("looked-at");
    let export = ["releases", "export", &release, dir.to_str().unwrap()];
    let output = there.command(&export).output().unwrap();
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(
        said.contains("Everybody who can read the repository can read it"),
        "{said}"
    );
    let exported = give(&there, &github, &release);
    assert_eq!(exported["has_source"], true);
    let record: Value = serde_json::from_slice(&fs::read(there.record(&release)).unwrap()).unwrap();
    let payloads = record["payloads"].as_array().unwrap();
    let source = payloads.iter().find(|p| p["kind"] == "source").unwrap();
    let names = exported["files"].as_array().unwrap().iter();
    assert!(names.map(|f| &f["name"]).any(|n| *n == source["sha256"]));

    add(&here, &there, &github);
    here.json(0, &["sync"]);
    here.json(0, &["fetch", &release]);
    let error = here.json(5, &["releases", "unpack", &release, "../copy"]);
    assert!(message(&error).contains("--source"), "{error}");
    let fetched = here.json(0, &["fetch", &release, "--source"]);
    assert_eq!(
        (&fetched["repository"], &fetched["source_payload"]["here"]),
        (&json!(REPOSITORY), &json!(true))
    );
    here.json(0, &["releases", "unpack", &release, "../copy"]);
    let build = |machine: &Machine, dir| fs::read(machine.path(dir).join("build.sh")).unwrap();
    assert_eq!(build(&here, "copy"), build(&there, "project"));
    let text = here.text(0, &["releases", "show", &release]);
    assert!(
        text.contains(REPOSITORY) && text.contains("releases unpack"),
        "{text}"
    );
}

#[test]
fn what_a_release_says_about_its_source_travels_and_is_checked() {
    let there = Machine::new();
    let github = GitHub::start();
    there.text(0, &["key", "create"]);
    there.add_source(
        "[source]\nexclude = [\"art\"]\nneeds = \"a shell\"\nbuild = [\"sh\", \"build.sh\"]\nrun.play = [\"out/bin/app\"]",
    );
    fs::create_dir(there.path("project/art")).unwrap();
    fs::write(there.path("project/art/raw"), "").unwrap();
    // It has no build for this platform.
    let manifest = there.path("project/rampe.toml");
    let foreign = match cfg!(target_os = "macos") {
        true => "linux-x86_64",
        false => "macos-arm64",
    };
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace(&common::target(), foreign)).unwrap();
    let [bad, good] = [there.publish(), there.publish()];
    give(&there, &github, &bad);
    give(&there, &github, &good);

    let here = Machine::new();
    add(&here, &there, &github);
    here.json(0, &["sync"]);
    let shown = here.json(0, &["releases", "show", &good]);
    let says = json!({
        "left_out": ["art"], "needs": "a shell",
        "build": ["sh", "build.sh"], "run": {"play": ["out/bin/app"]},
    });
    assert_eq!(
        (&shown["format"], &shown["source_build"]),
        (&json!(3), &says)
    );
    assert_eq!(
        (&shown["source"], &shown["repository"], &shown["state"]),
        (
            &json!("apps"),
            &json!(REPOSITORY),
            &json!("building-not-allowed")
        )
    );
    let error = here.json(5, &["run", "hello", &good, "--fetch"]);
    assert!(
        message(&error).ends_with("on `apps`: \"a shell\""),
        "{error}"
    );
    here.json(0, &["fetch", &good, "--source"]);
    here.json(0, &["releases", "unpack", &good, "../copy"]);
    assert!(here.path("copy/build.sh").exists() && !here.path("copy/art").exists());

    // It is built like one of a build server, and nobody hears of it.
    let set = ["source", "set", "apps", "--build", "on", "--yes"];
    let done = here.json(0, &set);
    assert_eq!(
        (
            &done["source"]["kind"],
            &done["source"]["build"],
            &done["done"]
        ),
        (&json!("github"), &json!(true), &json!("changed"))
    );
    here.json(2, &["source", "set", "apps", "--reports", "on"]);
    here.json(
        2,
        &["source", "set", "apps", "--reports", "on", "--build", "off"],
    );
    assert_eq!(here.json(0, &["source", "show", "apps"])["build"], true);
    let run = here.json(0, &["run", "hello", &good, "--build"]);
    assert_eq!(
        (
            &run["made_here"],
            &run["repository"],
            &run["report"]["state"]
        ),
        (&json!("run"), &json!(REPOSITORY), &json!("off"))
    );
    here.json(0, &["source", "set", "apps", "--build", "off"]);

    // A repository without the source has nothing left to build from.
    let source = shown["payloads"][1]["sha256"].as_str().unwrap();
    let there_still = there.path("store/blobs").join(source);
    let bytes = fs::read(&there_still).unwrap();
    github.change(|releases| {
        for release in releases {
            release.assets.retain(|asset| asset.name != source);
        }
    });
    let third = Machine::new();
    add(&third, &there, &github);
    third.json(0, &["sync"]);
    let state = |machine: &Machine| machine.json(0, &["releases", "show", &good])["state"].clone();
    assert_eq!(state(&third), "expired");
    let error = third.json(5, &["run", "hello", &good, "--fetch"]);
    assert!(message(&error).ends_with("that is gone too"), "{error}");
    here.json(0, &["sync"]);
    assert_eq!(state(&here), "building-not-allowed", "it is here");
    assert_eq!(fs::read(&there_still).unwrap(), bytes);

    type Change = fn(&mut Value);
    let cases: [(Change, &str); 5] = [
        (|r| r["format"] = json!(2), "came with format 3"),
        (|r| r["source"]["dir"] = json!("../x"), "relative path"),
        (
            |r| r["source"]["left_out"] = json!(["b", "a"]),
            "not in order",
        ),
        (|r| r["source"]["run"] = json!({}), "without [source.run]"),
        (|r| r["source"]["surprise"] = json!(1), "unknown field"),
    ];
    let record = there.record(&bad);
    let files = [record.clone(), record.with_file_name("release.sig")];
    let honest = files.clone().map(|path| fs::read(path).unwrap());
    for (change, reason) in cases {
        there.sign_changed(&bad, change);
        // It can't be exported any more, so somebody puts it there by hand.
        let error = there.json(4, &["releases", "export", &bad, "../export"]);
        assert!(message(&error).contains(reason), "{reason}: {error}");
        assert!(!there.path("export").exists());
        github.change(|releases| {
            let mut releases = releases.iter_mut();
            let release = releases.find(|r| r.tag.ends_with(&bad)).unwrap();
            for path in &files {
                let name = path.file_name().unwrap().to_str().unwrap();
                let asset = release.asset(name);
                asset.bytes = fs::read(path).unwrap();
                asset.size = asset.bytes.len() as u64;
            }
        });
        let here = Machine::new();
        add(&here, &there, &github);
        let synced = here.json(0, &["sync"]);
        let synced = &synced["sources"][0];
        let refused = &synced["refused"][0];
        assert_eq!(refused["release"], *bad);
        let why = refused["reason"].as_str().unwrap();
        assert!(why.contains(reason), "{reason}: {why}");
        assert_eq!(synced["new"][0]["release"], *good);
        assert!(!here.path("store/releases/apps/hello").join(&bad).exists());
        for (path, bytes) in files.iter().zip(&honest) {
            fs::write(path, bytes).unwrap();
        }
    }
}

// Private repositories

const TOKEN: &str = "github_pat_TEST_b51c7e0d";

/// Runs a command with this on its standard input. Returns its code and all that it printed.
fn with_input(machine: &Machine, args: &[&str], input: &str) -> (i32, String) {
    let mut command = machine.command(args);
    let pipes = command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = pipes.stderr(Stdio::piped()).spawn().unwrap();
    // It may have ended without reading.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let output = child.wait_with_output().unwrap();
    let said = [output.stdout, output.stderr].concat();
    let said = String::from_utf8(said).unwrap();
    (output.status.code().unwrap(), said)
}

#[test]
fn a_token_is_given_seen_and_taken_away() {
    let [here, there] = [Machine::new(), Machine::new()];
    let github = GitHub::start();
    github.hide(TOKEN);
    there.text(0, &["key", "create"]);
    let release = there.publish();
    give(&there, &github, &release);
    add(&here, &there, &github);
    assert_eq!(
        here.json(0, &["source", "show", "apps"])["token"],
        Value::Null
    );
    assert!(
        here.text(0, &["source", "show", "apps"])
            .contains("has to be public")
    );
    // What is in the environment is nobody's word that Rampe may have it.
    let mut sync = here.command(&["sync"]);
    for name in ["GITHUB_TOKEN", "GH_TOKEN", "RAMPE_TOKEN"] {
        sync.env(name, TOKEN);
    }
    assert_eq!(sync.output().unwrap().status.code(), Some(9));
    assert_eq!(github.check_token(TOKEN), 0);

    let set = ["source", "token", "apps"];
    let (code, said) = with_input(&here, &set, &format!("{TOKEN}\n"));
    assert_eq!(code, 0, "{said}");
    let file = here.path("store/tokens/apps");
    for words in [
        "Contents: read-only",
        "fine-grained",
        "this one repository",
        "Every program that you start can",
        "rampe sync apps",
        file.to_str().unwrap(),
    ] {
        assert!(said.contains(words), "{words}: {said}");
    }
    assert!(!said.contains("warning") && !said.contains(TOKEN), "{said}");
    let sources = here.json(0, &["source", "list"])["sources"].clone();
    let shown = here.json(0, &["source", "show", "apps"]);
    assert_eq!(sources[0], shown);
    assert!(shown["token"]["set"].as_str().unwrap().ends_with('Z'));
    assert_eq!(shown["token"]["problem"], Value::Null);
    assert_eq!(shown["token"].as_object().unwrap().len(), 2);
    for args in [&["source", "list"][..], &["source", "show", "apps"]] {
        let text = here.text(0, args);
        assert!(text.contains("is read with a token, set 20"), "{text}");
    }
    let synced = here.json(0, &["sync"]);
    assert_eq!(synced["sources"][0]["new"][0]["release"], *release);

    // A wrong one is said, and how to set another.
    let (code, _) = with_input(&here, &set, "github_pat_wrong");
    assert_eq!(code, 0);
    let error = here.json(9, &["sync"])["sources"][0]["error"].clone();
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("doesn't accept the token"), "{message}");
    assert!(message.contains("rampe source token apps"), "{message}");

    // What isn't sent is said where the source is shown.
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o644);
    fs::set_permissions(&file, mode).unwrap();
    let problem = here.json(0, &["source", "show", "apps"])["token"]["problem"].clone();
    assert!(problem.as_str().unwrap().contains("chmod 600"));
    assert!(here.text(0, &["source", "list"]).contains("can't be used"));

    let removed = here.json(0, &["source", "token", "apps", "--remove"]);
    assert_eq!(
        (&removed["done"], &removed["source"]["token"]),
        (&json!("removed"), &Value::Null)
    );
    assert!(!file.exists());
    let again = here.json(0, &["source", "token", "apps", "--remove"]);
    assert_eq!(again["done"], "unchanged");
}

#[test]
fn a_token_that_can_do_more_is_warned_about() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    add(&here, &there, &GitHub::start());
    let set = ["source", "token", "apps", "--json"];
    for (token, words) in [
        ("ghp_abcdef", "classic token"),
        ("gho_abcdef", "an app that you logged in with"),
        ("ghs_abcdef", "doesn't begin like"),
        ("abcdef", "doesn't begin like"),
    ] {
        let (code, said) = with_input(&here, &set, token);
        assert_eq!(code, 0, "{said}");
        assert!(said.contains("warning: ") && said.contains(words), "{said}");
        assert!(!said.contains(token) && said.contains("\"done\": \"set\""));
    }
}

#[test]
fn a_token_that_is_given_in_another_way_is_not_taken_or_repeated() {
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    add(&here, &there, &GitHub::start());
    let key = there.json(0, &["key", "show"])["key"].clone();
    let server = ["source", "add", "--url", "http://127.0.0.1:9", "--name"];
    let key = ["lab", "--yes", "--key", key.as_str().unwrap()];
    here.json(0, &[&server[..], &key].concat());
    let flag = format!("--token={TOKEN}");
    let cases = [
        (&["apps", TOKEN][..], 2, "is never an argument"),
        (&["apps", "--remove", TOKEN], 2, "is never an argument"),
        (&["apps", &flag], 2, "--token"),
        (&["apps", "--token", TOKEN], 2, "--token"),
        (&["lab"], 2, "is a build server"),
        (&["lab", "--remove"], 0, "had no token"),
        (&["nobody"], 3, "is never an argument"),
        (&["nobody", "--remove"], 3, "is never an argument"),
        (&["local"], 3, "no source with that name"),
        // In place of the name, or together with it.
        (&[TOKEN], 2, "is never an argument"),
        (&[TOKEN, "--remove"], 2, "take it back on GitHub"),
        (&[&format!("apps={TOKEN}")], 2, "is never an argument"),
        (&[&format!("apps:{TOKEN}")], 2, "is never an argument"),
        (&[&format!("apps {TOKEN}")], 2, "is never an argument"),
        (&[TOKEN, "apps"], 2, "is never an argument"),
    ];
    for (args, code, words) in cases {
        let args = [&["source", "token"], args].concat();
        let (ended, said) = with_input(&here, &args, TOKEN);
        assert_eq!(ended, code, "{args:?}: {said}");
        assert!(said.contains(words) && !said.contains(TOKEN), "{said}");
    }
    for bad in ["", "\n", &format!("{TOKEN} {TOKEN}"), &TOKEN.repeat(500)] {
        let (code, said) = with_input(&here, &["source", "token", "apps"], bad);
        assert_eq!(code, 2, "{said}");
        assert!(said.contains("no token") && !said.contains(TOKEN));
    }
    // An old one could be the name of a source.
    let old = "0123456789abcdef0123456789abcdef01234567";
    for args in [&[old][..], &[old, "--remove"], &[old, "--json"]] {
        let args = [&["source", "token"], args].concat();
        let (code, said) = with_input(&here, &args, "");
        assert_eq!(code, 3, "{said}");
        assert!(said.contains("take it back on GitHub") && !said.contains(old));
    }
    // Where git keeps one.
    let address = format!("https://x:{TOKEN}@github.com/o/r");
    let encoded = address.replace('@', "%40");
    let link = format!("rampe://source?repository={encoded}&key=a&name=b");
    for args in [
        &["source", "add", "--repository", &address, "--key", "a"][..],
        &["source", "add", "--url", &address, "--key", "a"],
        &["source", "add", "--repository", &encoded, "--key", "a"],
        &["source", "add", &address],
        &["source", "add", &link],
        &["source", "add", &link, &address],
        &["key", "invite", "--repository", &address],
        &["server", "invite", "--url", &address],
    ] {
        let (code, said) = with_input(&here, args, "");
        assert_eq!(code, 2, "{args:?}: {said}");
        assert!(!said.contains(TOKEN), "{args:?}: {said}");
    }
    let tokens = here.path("store/tokens");
    assert!(!tokens.exists() || fs::read_dir(tokens).unwrap().count() == 0);
}

/// A terminal, and Rampe that asks for a token there. Returns when it does.
fn ask_on_terminal(here: &Machine) -> (fs::File, fs::File, std::process::Child, Vec<u8>) {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let person = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&person).unwrap();
    unlockpt(&person).unwrap();
    let name = ptsname(&person, Vec::new()).unwrap();
    let mut open = fs::OpenOptions::new();
    let open = open.read(true).write(true);
    let terminal = open.open(name.to_str().unwrap()).unwrap();
    let end = |file: &fs::File| Stdio::from(file.try_clone().unwrap());
    let child = here
        .command(&["source", "token", "apps"])
        .stdin(end(&terminal))
        .stdout(end(&terminal))
        .stderr(end(&terminal))
        .spawn()
        .unwrap();
    let mut person = fs::File::from(person);
    let mut said = Vec::new();
    let mut byte = [0];
    while !said.ends_with(b"paste it: ") {
        person.read_exact(&mut byte).unwrap();
        said.push(byte[0]);
    }
    (person, terminal, child, said)
}

/// Whatever ends Rampe while it asks, except for `kill -9`, leaves a terminal that shows what
/// somebody types.
#[test]
fn a_signal_leaves_the_terminal_as_it_was() {
    use rustix::termios::{LocalModes, tcgetattr};
    use std::os::unix::process::ExitStatusExt;
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    add(&here, &there, &GitHub::start());
    for (name, number) in [("-HUP", 1), ("-INT", 2), ("-QUIT", 3), ("-TERM", 15)] {
        let (_person, terminal, mut child, _) = ask_on_terminal(&here);
        let modes = || tcgetattr(&terminal).unwrap().local_modes;
        let shown = LocalModes::ECHO | LocalModes::ICANON | LocalModes::ISIG;
        assert!(!modes().intersects(shown), "{name}");
        kill(name, &child);
        until("it ends", || child.try_wait().unwrap().is_some());
        // As if nobody had listened for it.
        assert_eq!(child.wait().unwrap().signal(), Some(number), "{name}");
        assert!(modes().contains(shown), "{name}");
    }
    assert!(!here.path("store/tokens/apps").exists());
}

/// What `rampe watch` says about a token is what somebody has to know to help it, whatever it said
/// before.
#[test]
fn whoever_watches_hears_what_is_wrong_with_the_token() {
    let [here, there] = [Machine::new(), Machine::new()];
    let github = GitHub::start();
    github.hide(TOKEN);
    there.text(0, &["key", "create"]);
    let release = there.publish();
    give(&there, &github, &release);
    add(&here, &there, &github);
    let set = |token: &str| {
        let (code, said) = with_input(&here, &["source", "token", "apps"], token);
        assert_eq!(code, 0, "{said}");
    };
    set(TOKEN);
    let is_down = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let down = is_down.clone();
    github.lie(move |_| {
        let is_down = down.load(std::sync::atomic::Ordering::Relaxed);
        Some(Answer::new(if is_down { 500 } else { 401 }))
    });
    let mut child = here
        .command(&["watch"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // It says nothing if this waits in vain, so somebody ends it.
    let (lines, heard) = std::sync::mpsc::channel();
    let errors = BufReader::new(child.stderr.take().unwrap()).lines();
    std::thread::spawn(move || {
        for line in errors.map_while(std::io::Result::ok) {
            let _ = lines.send(line);
        }
    });
    let next = || heard.recv_timeout(std::time::Duration::from_secs(60));
    let mut hears = |words: &[&str]| {
        let line = next().unwrap_or_else(|_| {
            let _ = child.kill();
            panic!("it never said {words:?}")
        });
        for word in words {
            assert!(line.contains(word), "{word}: {line}");
        }
        assert!(!line.contains("github_pat_"), "{line}");
    };
    let refused = ["doesn't accept the token", "once an hour"];
    hears(&["answered 500", "Trying again until it works"]);
    is_down.store(false, std::sync::atomic::Ordering::Relaxed);
    hears(&refused);
    // Another one that is as bad.
    set("github_pat_TEST_wrong");
    hears(&refused);
    // One that isn't sent.
    let file = here.path("store/tokens/apps");
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o644);
    fs::set_permissions(&file, mode).unwrap();
    hears(&["chmod 600", "once an hour"]);
    // The other way around too.
    is_down.store(true, std::sync::atomic::Ordering::Relaxed);
    set(TOKEN);
    hears(&["answered 500", "Trying again until it works"]);
    github.be_honest();
    set(TOKEN);
    hears(&["is back"]);
    here.json(0, &["source", "remove", "apps"]);
    hears(&["was removed"]);
    until("it ends", || child.try_wait().unwrap().is_some());
}

/// On a terminal it is asked for, and what is typed isn't shown. The terminal is as before then.
#[test]
fn a_token_that_is_typed_is_not_shown() {
    use rustix::termios::{LocalModes, tcgetattr};
    let [here, there] = [Machine::new(), Machine::new()];
    there.text(0, &["key", "create"]);
    add(&here, &there, &GitHub::start());
    let file = here.path("store/tokens/apps");
    for (typed, code, words) in [
        // The end of the line is for whoever doesn't stop at Ctrl-C.
        (format!("{TOKEN}\x03\r"), 2, "stopped, nothing was changed"),
        ("\r".to_owned(), 2, "there is nothing in it"),
        (format!("{TOKEN}\r"), 0, "is set"),
    ] {
        let (mut person, terminal, mut child, mut said) = ask_on_terminal(&here);
        let mut byte = [0];
        person.write_all(typed.as_bytes()).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(code));
        let shown = LocalModes::ECHO | LocalModes::ICANON | LocalModes::ISIG;
        let modes = tcgetattr(&terminal).unwrap().local_modes;
        assert!(modes.contains(shown | LocalModes::IEXTEN));
        // Its end, so that all of the rest can be read.
        (&terminal).write_all(b"\x07").unwrap();
        while byte != *b"\x07" {
            person.read_exact(&mut byte).unwrap();
            said.push(byte[0]);
        }
        let said = String::from_utf8(said).unwrap();
        assert!(said.contains("Contents: read-only"), "{said}");
        assert!(said.contains(words), "{said}");
        assert!(!said.contains(TOKEN) && !said.contains("^C"), "{said}");
        assert_eq!(file.exists(), code == 0, "{said}");
    }
    let text = fs::read_to_string(file).unwrap();
    assert!(text.ends_with(&format!("\n{TOKEN}\n")));
}

/// Everything under this directory, but not where links lead.
fn all_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        match entry.file_type().unwrap() {
            kind if kind.is_dir() => all_files(&entry.path(), found),
            kind if kind.is_file() => found.push(entry.path()),
            _ => {}
        }
    }
}

/// Everything that somebody does with a private repository. After that the token is in one file,
/// and went to one address.
#[test]
fn a_token_is_in_its_file_and_nowhere_else() {
    let [here, there] = [Machine::new(), Machine::new()];
    let github = GitHub::start();
    github.hide(TOKEN);
    there.text(0, &["key", "create"]);
    // The app and the build say all that they were given.
    let tells = "#!/bin/sh\necho \"$0 $*\"; env; cat; env > \"${RAMPE_RUN_DIR-.}/environment\"\n";
    fs::write(there.path("project/app.sh"), tells).unwrap();
    let ready = there.publish();
    give(&there, &github, &ready);
    let manifest = there.path("project/rampe.toml");
    let foreign = match cfg!(target_os = "macos") {
        true => "linux-x86_64",
        false => "macos-arm64",
    };
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace(&common::target(), foreign)).unwrap();
    let build = fs::read_to_string(there.path("project/build.sh")).unwrap();
    fs::write(there.path("project/build.sh"), format!("env; cat; {build}")).unwrap();
    there.add_source("[source]\nbuild = [\"sh\", \"build.sh\"]\nrun.play = [\"out/bin/app\"]");
    let source = there.publish();
    give(&there, &github, &source);
    add(&here, &there, &github);

    let mut all = String::new();
    let mut run = |code: i32, args: &[&str]| {
        for json in [&["--json"][..], &[]] {
            // The app's arguments are the last ones.
            let (ended, said) = with_input(&here, &[json, args].concat(), "");
            assert_eq!(ended, code, "{args:?}: {said}");
            all += &said;
        }
    };
    run(9, &["sync"]);
    let (_, said) = with_input(&here, &["source", "token", "apps"], TOKEN);
    run(0, &["sync"]);
    run(0, &["releases", "show", &ready]);
    for status in [401, 403, 404, 429, 500] {
        github.lie(move |_| Some(Answer::new(status).body(TOKEN)));
        run(if status == 429 { 0 } else { 9 }, &["sync", "--prepare"]);
        run(9, &["fetch", &ready]);
    }
    github.be_honest();
    run(0, &["fetch", &ready]);
    run(0, &["run", "hello", &ready, "--note", "fine"]);
    run(0, &["run", "hello", &ready, "--no-report"]);
    run(0, &["source", "set", "apps", "--build", "on", "--yes"]);
    run(0, &["run", "hello", &source, "--build"]);
    run(0, &["build", &source, "--again"]);
    run(0, &["source", "list"]);
    run(0, &["source", "show", "apps"]);
    run(0, &["runs", "list"]);
    run(0, &["runs", "send"]);
    run(0, &["storage", "show"]);
    run(0, &["storage", "clean"]);
    let rename = ["source", "rename", "apps", "games"];
    let (_, renamed) = with_input(&here, &rename, "");
    all += &(said + &renamed);
    assert!(all.contains("RAMPE_RUN_ID=") && all.contains("RAMPE_APP="));
    assert!(!has_secret(all.as_bytes(), TOKEN));
    assert!(github.check_token(TOKEN) > 5);

    // The store, the home and the project of whoever did it, and of whoever published.
    let mut files = Vec::new();
    all_files(here.dir.path(), &mut files);
    all_files(there.dir.path(), &mut files);
    for place in ["store/tokens/games", "project/rampe.toml"] {
        assert!(files.contains(&here.path(place)), "{place}");
    }
    assert!(files.iter().any(|path| path.ends_with("environment")));
    let has_it = |path: &&PathBuf| has_secret(&fs::read(path).unwrap(), TOKEN);
    let with_it: Vec<_> = files.iter().filter(has_it).collect();
    assert_eq!(with_it, [&here.path("store/tokens/games")]);
    here.json(0, &["source", "remove", "games"]);
    let mut files = Vec::new();
    all_files(here.dir.path(), &mut files);
    assert!(!files.iter().any(|path| has_it(&path)));
}
