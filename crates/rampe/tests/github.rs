//! Releases that travel through a repository on GitHub, all through the real command. GitHub is a
//! small one on loopback.

mod common;
#[path = "../../rampe-core/tests/common/github.rs"]
mod fake;

use std::fs;
use std::io::{BufRead, BufReader};
use std::process::Stdio;

use common::{Machine, until};
use fake::{Answer, GitHub, REPOSITORY};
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
        error.contains("not found, or private: tokens come with the next version"),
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
