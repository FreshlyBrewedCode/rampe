//! `rampe server offer`, `offers` and `withdraw` through the real command.

mod common;

use std::fs;

use common::Machine;
use serde_json::json;

const APP: &str = "Rampe-macos-arm64.tar.gz";
const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

#[test]
fn a_file_is_offered_listed_and_withdrawn() {
    let machine = Machine::new();
    let none = machine.json(0, &["server", "offers"]);
    assert_eq!(none, json!({"downloads": []}));
    fs::write(machine.path("project").join(APP), "abc").unwrap();
    let offered = machine.json(0, &["server", "offer", APP]);
    assert_eq!(offered["name"], APP);
    assert_eq!(offered["path"], format!("/downloads/{APP}"));
    assert_eq!(
        (&offered["size"], &offered["sha256"]),
        (&json!(3), &json!(ABC))
    );
    let text = machine.text(0, &["server", "offer", APP]);
    let line = format!("/downloads/{APP} | tar -xz -C /Applications\n");
    assert!(text.contains(&line) && text.contains(ABC), "{text}");
    assert!(text.contains("https://BUILD-SERVER/"), "{text}");
    let config = "public_url = \"https://build.example.com:8449\"\n";
    fs::write(machine.path("store/server.toml"), config).unwrap();
    let text = machine.text(0, &["server", "offer", APP]);
    let line = format!("curl -fsSL https://build.example.com:8449{line}");
    assert!(text.contains(&line), "{text}");
    let text = machine.text(0, &["server", "offer", APP, "--name", "other"]);
    assert!(!text.contains("curl"), "{text}");

    let listed = machine.json(0, &["server", "offers"]);
    assert_eq!(listed["downloads"].as_array().unwrap().len(), 2);
    assert_eq!(listed["downloads"][0]["sha256"], ABC);
    assert!(machine.text(0, &["server", "offers"]).contains(ABC));
    assert_eq!(machine.json(0, &["storage", "show"])["downloads"], 6);
    let text = machine.text(0, &["storage", "show"]);
    assert!(text.contains("\n  downloads 6 B\n"), "{text}");
    machine.json(0, &["storage", "clean"]);

    let gone = machine.json(0, &["server", "withdraw", "other"]);
    assert_eq!(gone, json!({"name": "other", "done": "withdrawn"}));
    let error = machine.json(3, &["server", "withdraw", "other"]);
    assert_eq!(error["error"]["kind"], "not-found");
    let listed = machine.json(0, &["server", "offers"]);
    assert_eq!(listed["downloads"].as_array().unwrap().len(), 1);
}

#[test]
fn odd_names_are_not_offered() {
    let machine = Machine::new();
    let project = machine.path("project");
    fs::write(project.join("two words"), "x").unwrap();
    fs::write(project.join("good"), "x").unwrap();
    let error = machine.json(2, &["server", "offer", "two words"]);
    assert_eq!(error["error"]["kind"], "invalid");
    let long = "a".repeat(129);
    for name in [
        "",
        ".hidden",
        "..",
        "../escaped",
        "a/b",
        "a b",
        "a%2e",
        &long,
    ] {
        machine.text(2, &["server", "offer", "good", "--name", name]);
        machine.text(2, &["server", "withdraw", name]);
    }
    machine.json(2, &["server", "offer", "."]);
    machine.json(1, &["server", "offer", "missing"]);
    let listed = machine.json(0, &["server", "offers"]);
    assert_eq!(listed, json!({"downloads": []}));
}
