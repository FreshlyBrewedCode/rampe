//! Signing and verifying releases.
//!
//! A release travels as two files: the record, a JSON document, and a detached signature over
//! its exact bytes. The record names each payload by hash and size, so the signature covers them.

use serde::{Deserialize, Serialize};

use crate::error::{Error, Kind, Result};
use crate::github::Repository;
use crate::keys::{PublicKey, SecretKey};
use crate::model::{Id, ReleaseRecord};

/// Signed in front of the record, so that a signature made for anything else can't pass as one
/// for a release.
const CONTEXT: &[u8] = b"rampe release v1\0";

/// The largest record worth reading from a source.
pub(crate) const RECORD_LIMIT: u64 = 1024 * 1024;
pub(crate) const SIGNATURE_LIMIT: u64 = 4096;

/// A record and its signature as they came from somewhere. Nothing about them is checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unverified {
    pub record: Vec<u8>,
    pub signature: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignatureFile {
    /// Which key signed. Only a hint for finding it among the trusted ones.
    key: String,
    signature: String,
}

/// A release whose signature was checked against a key pinned for its source.
///
/// There is no other way to get one than from a [`TrustedSource`](crate::source::TrustedSource).
#[derive(Clone, Debug)]
pub struct Release {
    source: Id,
    key: PublicKey,
    record: ReleaseRecord,
    signed: Unverified,
    repository: Option<Repository>,
}

impl Release {
    pub fn source(&self) -> &Id {
        &self.source
    }

    /// The key that signed it.
    pub fn key(&self) -> &PublicKey {
        &self.key
    }

    pub fn record(&self) -> &ReleaseRecord {
        &self.record
    }

    /// The GitHub repository that it is from, if it isn't from a build server or this computer.
    /// Whoever runs it has nobody there who takes a report.
    pub fn repository(&self) -> Option<&Repository> {
        self.repository.as_ref()
    }

    pub(crate) fn in_repository(self, repository: Option<Repository>) -> Self {
        Release { repository, ..self }
    }

    pub(crate) fn signed(&self) -> &Unverified {
        &self.signed
    }
}

pub(crate) fn sign(record: &ReleaseRecord, key: &SecretKey) -> Result<Unverified> {
    record.check()?;
    let json = |e: serde_json::Error| Error::invalid(format!("can't write the record: {e}"));
    let mut bytes = serde_json::to_vec_pretty(record).map_err(json)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > RECORD_LIMIT {
        return Err(Error::invalid("the release record is larger than 1 MiB"));
    }
    let signature = SignatureFile {
        key: key.public().id(),
        signature: hex::encode(key.sign(&[CONTEXT, &bytes].concat())),
    };
    Ok(Unverified {
        record: bytes,
        signature: serde_json::to_vec(&signature).map_err(json)?,
    })
}

impl Unverified {
    /// Checks the signature against the keys pinned for `source`, and that this is the release
    /// that was asked for. The record is parsed only after its signature held.
    pub(crate) fn verify(
        self,
        source: &Id,
        keys: &[PublicKey],
        app: &Id,
        release: &Id,
    ) -> Result<Release> {
        if keys.is_empty() {
            return Err(Error::refused(format!(
                "no key is trusted for the source `{source}`"
            )));
        }
        let file: SignatureFile = serde_json::from_slice(&self.signature)
            .map_err(|_| Error::refused("the signature can't be read"))?;
        let signature: [u8; 64] = hex::decode(&file.signature)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| Error::refused("the signature can't be read"))?;
        let Some(key) = keys.iter().find(|key| key.id() == file.key) else {
            // Whoever answers can put anything there, also what it was sent.
            let is_one = file.key.len() == 32 && file.key.bytes().all(|b| b.is_ascii_hexdigit());
            return Err(Error::refused(match is_one {
                true => format!(
                    "it is signed with the key {}, which is not trusted for the source `{source}`",
                    file.key
                ),
                false => "its signature names no key".into(),
            }));
        };
        if !key.verifies(&[CONTEXT, &self.record].concat(), &signature) {
            return Err(Error::refused(
                "the signature doesn't match, the record was changed after signing",
            ));
        }
        let record =
            ReleaseRecord::parse(&self.record).map_err(|e| Error::new(Kind::Refused, e.message))?;
        if record.app.id != *app || record.release != *release {
            return Err(Error::refused(format!(
                "the source offers it as {app}/{release}, but it was signed as {}/{}",
                record.app.id, record.release
            )));
        }
        Ok(Release {
            source: source.clone(),
            key: key.clone(),
            record,
            signed: self,
            repository: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn record() -> ReleaseRecord {
        let json = r#"{
            "format": 1,
            "app": {"id": "demo", "name": "Demo"},
            "release": "r1", "version": "1", "title": "First", "notes": "",
            "created": "2026-01-01T00:00:00Z", "commit": null,
            "actions": [{"id": "play", "label": "Play",
                "run": {"linux-x86_64": {"command": ["run.sh"]}}}],
            "variants": [],
            "payloads": [{"kind": "build", "target": "linux-x86_64",
                "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
                "size": 1, "unpacked_size": 1}]
        }"#;
        ReleaseRecord::parse(json.as_bytes()).unwrap()
    }

    fn id(text: &str) -> Id {
        text.parse().unwrap()
    }

    fn verify(signed: Unverified, keys: &[PublicKey]) -> Result<Release> {
        signed.verify(&id("lab"), keys, &id("demo"), &id("r1"))
    }

    #[track_caller]
    fn refused(result: Result<Release>, expected: &str) {
        let error = result.unwrap_err();
        assert_eq!(error.kind, Kind::Refused);
        assert!(error.message.contains(expected), "{error}");
    }

    #[test]
    fn accepts_the_trusted_key() {
        let key = SecretKey::generate().unwrap();
        let other = SecretKey::generate().unwrap().public();
        let signed = sign(&record(), &key).unwrap();
        let release = verify(signed, &[other, key.public()]).unwrap();
        assert_eq!(*release.record(), record());
        assert_eq!(*release.key(), key.public());
    }

    #[test]
    fn refuses_changed_bytes_anywhere() {
        let key = SecretKey::generate().unwrap();
        let signed = sign(&record(), &key).unwrap();
        // Even whitespace counts: the signature is over bytes, not over meaning.
        for position in 0..signed.record.len() {
            let mut changed = signed.clone();
            changed.record[position] ^= 1;
            refused(verify(changed, &[key.public()]), "changed after signing");
        }
        let mut longer = signed;
        longer.record.push(b'\n');
        refused(verify(longer, &[key.public()]), "changed after signing");
    }

    #[test]
    fn refuses_other_keys() {
        let key = SecretKey::generate().unwrap();
        let other = SecretKey::generate().unwrap();
        let signed = sign(&record(), &key).unwrap();
        refused(verify(signed.clone(), &[other.public()]), "not trusted");
        refused(verify(signed.clone(), &[]), "no key is trusted");

        // Claiming a trusted key doesn't help.
        let mut lying: SignatureFile = serde_json::from_slice(&signed.signature).unwrap();
        lying.key = other.public().id();
        let signature = serde_json::to_vec(&lying).unwrap();
        let lying = Unverified {
            signature,
            ..signed
        };
        refused(verify(lying, &[other.public()]), "changed after signing");
    }

    #[test]
    fn refuses_a_signature_without_the_context() {
        let key = SecretKey::generate().unwrap();
        let mut signed = sign(&record(), &key).unwrap();
        signed.signature = serde_json::to_vec(&SignatureFile {
            key: key.public().id(),
            signature: hex::encode(key.sign(&signed.record)),
        })
        .unwrap();
        refused(verify(signed, &[key.public()]), "changed after signing");
    }

    #[test]
    fn refuses_a_broken_signature_file() {
        let key = SecretKey::generate().unwrap();
        let signed = sign(&record(), &key).unwrap();
        for signature in ["", "{}", r#"{"key":"a","signature":"00"}"#] {
            let broken = Unverified {
                signature: signature.into(),
                ..signed.clone()
            };
            refused(verify(broken, &[key.public()]), "can't be read");
        }
    }

    #[test]
    fn refuses_a_genuine_record_in_another_place() {
        let key = SecretKey::generate().unwrap();
        let keys = [key.public()];
        let signed = sign(&record(), &key).unwrap();
        let moved = signed
            .clone()
            .verify(&id("lab"), &keys, &id("demo"), &id("r2"));
        refused(moved, "signed as demo/r1");
        let renamed = signed.verify(&id("lab"), &keys, &id("other"), &id("r1"));
        refused(renamed, "signed as demo/r1");
    }

    /// Signs whatever it gets, as a publisher could that has the key and another program.
    fn sign_anything(key: &SecretKey, record: &impl Serialize) -> Unverified {
        sign_text(key, &serde_json::to_string(record).unwrap())
    }

    fn sign_text(key: &SecretKey, record: &str) -> Unverified {
        let bytes = record.as_bytes().to_vec();
        let signature = SignatureFile {
            key: key.public().id(),
            signature: hex::encode(key.sign(&[CONTEXT, &bytes].concat())),
        };
        Unverified {
            signature: serde_json::to_vec(&signature).unwrap(),
            record: bytes,
        }
    }

    /// A record that uses everything of format 2.
    fn newer_record() -> Value {
        let mut json = serde_json::to_value(record()).unwrap();
        let run = json["actions"][0]["run"].clone();
        json["format"] = json!(2);
        json["revision"] = json!("dusk-study 4f2a1c9");
        json["actions"][0]["default_variant"] = json!("split");
        json["actions"][0]["requires_variant"] = json!(true);
        json["actions"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": "bench", "label": "Benchmark", "hidden": true, "run": run}));
        json["variants"] = json!([
            {"id": "split", "label": "Split"},
            {"id": "long", "label": "Long", "actions": ["bench"]},
        ]);
        json
    }

    #[test]
    fn format_2_is_read_and_checked() {
        let key = SecretKey::generate().unwrap();
        let good = newer_record();
        let release = verify(sign_anything(&key, &good), &[key.public()]).unwrap();
        assert_eq!(release.record().lowest_format(), 2);
        // What `sign` writes is the same.
        let again = sign(release.record(), &key).unwrap();
        verify(again, &[key.public()]).unwrap();
        // Format 2 without anything new in it is unusual and harmless.
        let mut plain = serde_json::to_value(record()).unwrap();
        plain["format"] = json!(2);
        verify(sign_anything(&key, &plain), &[key.public()]).unwrap();

        let long = "r".repeat(101);
        for (pointer, value, reason) in [
            ("/actions/0/default_variant", json!("ivy"), "doesn't exist"),
            (
                "/actions/0/default_variant",
                json!("long"),
                "not for that action",
            ),
            (
                "/actions/0/default_variant",
                json!("../x"),
                "not a valid id",
            ),
            ("/actions/0/requires_variant", json!(1), "can't be read"),
            ("/actions/0/hidden", json!(true), "are hidden"),
            ("/actions/0/secret", json!(true), "unknown field"),
            ("/variants/1/actions", json!([]), "for no action"),
            ("/variants/1/actions", json!(["tour"]), "not an action"),
            ("/variants/1/actions", json!(["bench", "bench"]), "twice"),
            ("/variants/1/action", json!("bench"), "unknown field"),
            ("/revision", json!(""), "is empty"),
            ("/revision", json!(long), "longer than 100"),
            ("/revision", json!("one\ntwo"), "single line"),
            ("/revision", json!("a\u{1b}[2J"), "control characters"),
            ("/revision", json!("a\tb"), "how text is shown"),
            ("/revision", json!("a\u{202e}b"), "how text is shown"),
            ("/revision", json!("\u{200b}"), "can't be seen"),
            ("/revision", json!("\u{2800}"), "can't be seen"),
            ("/revision", json!("a\u{200d}b"), "can't be seen"),
            ("/revision", json!("a\u{200f}b"), "can't be seen"),
            ("/revision", json!("a\u{61c}b"), "can't be seen"),
            ("/revision", json!("a\u{feff}b"), "can't be seen"),
            ("/revision", json!("a\u{ad}b"), "can't be seen"),
            ("/revision", json!("a\u{e0041}b"), "can't be seen"),
            ("/surprise", json!(1), "unknown field"),
            ("/format", json!(1), "came with format 2"),
            ("/format", json!(5), "update Rampe"),
        ] {
            let mut bad = good.clone();
            let (parent, name) = pointer.rsplit_once('/').unwrap();
            bad.pointer_mut(parent).unwrap()[name] = value;
            refused(verify(sign_anything(&key, &bad), &[key.public()]), reason);
        }
        // Nothing is left for the action that needs one.
        let mut bad = good.clone();
        let play = bad["actions"][0].as_object_mut().unwrap();
        play.remove("default_variant");
        bad["variants"].as_array_mut().unwrap().remove(0);
        refused(
            verify(sign_anything(&key, &bad), &[key.public()]),
            "requires a variant",
        );
    }

    /// The same as Rampe writes it, with what may be missing in formats 1 and 2.
    fn as_written(record: Value) -> Value {
        let record = ReleaseRecord::parse(record.to_string().as_bytes()).unwrap();
        serde_json::to_value(record).unwrap()
    }

    /// A record that uses everything of format 3, and needs nothing of format 2.
    fn record_with_source() -> Value {
        let mut json = serde_json::to_value(record()).unwrap();
        json["format"] = json!(3);
        let mut source = json["payloads"][0].clone();
        source["kind"] = json!("source");
        source.as_object_mut().unwrap().remove("target");
        json["payloads"].as_array_mut().unwrap().push(source);
        json["source"] = json!({
            "dir": "games/sunward", "left_out": ["art", "art-x/raw", "b"],
            "targets": ["linux-x86_64"], "needs": "Godot 4.5 and Rust",
            "build": ["tools/islands", "build"], "run": {"play": ["tools/islands", "solo"]},
        });
        json
    }

    #[test]
    fn format_3_is_read_and_checked() {
        let key = SecretKey::generate().unwrap();
        let check = |record: &Value| verify(sign_anything(&key, record), &[key.public()]);
        let good = record_with_source();
        let release = check(&good).unwrap();
        assert_eq!(release.record().lowest_format(), 3);
        let again = sign(release.record(), &key).unwrap();
        let written: Value = serde_json::from_slice(&again.record).unwrap();
        assert_eq!(written["source"], good["source"]);
        verify(again, &[key.public()]).unwrap();
        // With everything of format 2 too.
        let mut both = as_written(newer_record());
        both["format"] = json!(3);
        refused(check(&both), "as it needs only 2");
        both["payloads"] = good["payloads"].clone();
        both["source"] = good["source"].clone();
        check(&both).unwrap();
        // Each of these is something to say alone.
        for (name, value) in [
            ("dir", json!("a")),
            ("left_out", json!(["a"])),
            ("needs", json!("a")),
            ("run", json!({"play": ["cargo", "run", ""]})),
        ] {
            let mut one = good.clone();
            one["source"] = json!({name: value});
            assert_eq!(check(&one).unwrap().record().lowest_format(), 3, "{name}");
        }

        // The limit counts bytes, as the systems do.
        let wide = "\u{e9}".repeat(256);
        let mut fits = good.clone();
        fits["source"]["left_out"] = json!([wide]);
        fits["source"]["build"] = json!([wide.replacen('\u{e9}', "a/", 1)]);
        fits["source"]["dir"] = json!("\u{e9}".repeat(128));
        check(&fits).unwrap();
        let (long, longer) = (format!("{wide}a"), "r".repeat(201));
        let deep = format!("{}a", "\u{e9}".repeat(128));
        let many: Vec<_> = (0..1001).map(|n| format!("{n:04}")).collect();
        let path = "must be a relative path";
        let mut cases = vec![
            ("/source/left_out", json!(["b", "a"]), "not in order"),
            ("/source/left_out", json!(["a", "a"]), "twice"),
            (
                "/source/left_out",
                json!(["a", "a-b", "a/b"]),
                "in `a` already",
            ),
            (
                "/source/left_out",
                json!(["a", "a-b", "a/b/c/d"]),
                "in `a` already",
            ),
            ("/source/left_out", json!(many), "1000 are allowed"),
            ("/source/left_out", json!("a"), "can't be read"),
            ("/source/left_out", json!([]), "in another way"),
            ("/source/left_out", json!(null), "can't be read"),
            ("/source/left_out", json!(["tools"]), "leaves out `tools/is"),
            ("/source/left_out", json!(["Tools"]), "leaves out `tools/is"),
            (
                "/source/left_out",
                json!(["tools/islands"]),
                "leaves out `tools/is",
            ),
            (
                "/source/left_out",
                json!(["tools/islands/more"]),
                "leaves out `tools/is",
            ),
            ("/source/dir", json!(null), "in another way"),
            ("/source/dir", json!(deep), "longer than 256 bytes"),
            ("/source/needs", json!(null), "in another way"),
            ("/source/build", json!(null), "in another way"),
            ("/source/targets", json!(null), "in another way"),
            (
                "/source/targets",
                json!(["macos-arm64", "linux-x86_64"]),
                "in another way",
            ),
            (
                "/source/targets",
                json!(["linux-x86_64", "linux-x86_64"]),
                "in another way",
            ),
            (
                "/source",
                json!({"needs": "a", "run": {}}),
                "in another way",
            ),
            ("/source", json!(null), "in another way"),
            ("/source/build", json!([" "]), "without anything to see"),
            (
                "/source/run",
                json!({"play": ["\u{200d}\u{a0}"]}),
                "without anything to see",
            ),
            ("/source/dir", json!(1), "can't be read"),
            ("/source/dir", json!(".git/hooks"), "for a repository"),
            ("/source/dir", json!("a/.GIT"), "for a repository"),
            ("/source/dir", json!("a/git~1/b"), "for a repository"),
            ("/source/dir", json!(".g\u{200c}it"), "for a repository"),
            ("/source/dir", json!(".git. "), "for a repository"),
            ("/source/targets", json!([]), "is empty"),
            ("/source/targets", json!(["windows"]), "not a known target"),
            ("/source/targets", json!("linux-x86_64"), "can't be read"),
            ("/source/needs", json!(""), "is empty"),
            ("/source/needs", json!(longer), "longer than 200"),
            ("/source/needs", json!("one\ntwo"), "single line"),
            ("/source/needs", json!("a\u{1b}[2J"), "control characters"),
            ("/source/needs", json!("a\u{202e}b"), "how text is shown"),
            ("/source/needs", json!("a\u{200d}b"), "can't be seen"),
            ("/source/run", json!({}), "without [source.run]"),
            ("/source/run", json!([["a"]]), "can't be read"),
            ("/source/run", json!({"fly": ["a"]}), "not an action"),
            (
                "/source/run",
                json!({"play": ["a"], "fly": ["a"]}),
                "not an action",
            ),
            ("/source/run", json!({"../x": ["a"]}), "not a valid id"),
            ("/source/surprise", json!(null), "unknown field"),
            ("/source", json!({}), "nothing in it"),
            (
                "/source",
                json!({"dir": null, "left_out": [], "run": {}}),
                "nothing in it",
            ),
            ("/source", json!({"build": ["a"]}), "without [source.run]"),
            (
                "/source",
                json!({"targets": ["linux-x86_64"]}),
                "without [source.run]",
            ),
            ("/source", json!("local"), "can't be read"),
            ("/source", json!(["a", []]), "has a list where an object"),
            ("/format", json!(1), "`source`, which came with format 3"),
            ("/format", json!(2), "`source`, which came with format 3"),
        ];
        for bad in [
            "",
            "/",
            "/a",
            "a/",
            "a//b",
            ".",
            "..",
            "./a",
            "a/.",
            "a/./b",
            "a/../b",
            "../a",
            "a\nb",
            "a\0b",
            "a/\u{202e}b",
            "\u{200b}",
        ] {
            cases.push(("/source/dir", json!(bad), path));
            cases.push(("/source/left_out", json!([bad]), path));
            // A command has its own words for that one.
            let path = if bad.contains('\0') { "NUL" } else { path };
            cases.push(("/source/build", json!([bad]), path));
            cases.push(("/source/run", json!({"play": [bad]}), path));
        }
        for (pointer, value) in [
            ("/source/dir", json!(long)),
            ("/source/left_out", json!([long])),
            ("/source/build", json!([long])),
        ] {
            cases.push((pointer, value, "longer than 512 bytes"));
        }
        for pointer in ["/source/build", "/source/run/play"] {
            cases.push((pointer, json!([]), "at least a program"));
            cases.push((pointer, json!("make it"), "shell string"));
            cases.push((pointer, json!(["sh", "a\0b"]), "NUL"));
        }
        for (pointer, value, reason) in cases {
            let mut bad = good.clone();
            let (parent, name) = pointer.rsplit_once('/').unwrap();
            bad.pointer_mut(parent).unwrap()[name] = value;
            println!("{pointer} {}", bad.pointer(pointer).unwrap());
            refused(check(&bad), reason);
        }
        // A build can make what `run` starts. Without one it has to be there already.
        let mut made = good.clone();
        made["source"]["left_out"] = json!(["out"]);
        made["source"]["run"] = json!({"play": ["out/app"]});
        check(&made).unwrap();
        made["source"].as_object_mut().unwrap().remove("build");
        refused(check(&made), "leaves out `out/app`");
        // What comes from the computer has nothing to do with it.
        made["source"]["run"] = json!({"play": ["out"]});
        check(&made).unwrap();
        // It says how to build what isn't there.
        let mut bad = good.clone();
        bad["payloads"].as_array_mut().unwrap().pop();
        refused(check(&bad), "doesn't carry it");
        // Only something for agents.
        let mut bad = both.clone();
        bad["source"]["run"] = json!({"bench": ["a"]});
        refused(check(&bad), "[source.run] are hidden");
        bad["source"]["run"]["play"] = json!(["a"]);
        check(&bad).unwrap();
        // This program writes none of it either.
        let mut lying = check(&good).unwrap().record().clone();
        lying.format = 2;
        assert!(sign(&lying, &key).unwrap_err().message.contains("needs 3"));
    }

    /// A release that was signed once has to be read by every later Rampe. So this text never
    /// changes, also if something here begins to write times or numbers in another way.
    const FORMAT_3: &str = r#"{
        "format": 3, "app": {"id": "demo", "name": "Demo"},
        "release": "r1", "version": "1", "title": "First", "notes": "",
        "created": "2026-12-23T04:05:06.12Z", "commit": {"id": "3e4942a6", "dirty": false},
        "revision": "dusk-study 4f2a1c9",
        "actions": [
            {"id": "play", "label": "Play", "default_variant": "split",
                "run": {"linux-x86_64": {"command": ["run.sh"]}}},
            {"id": "bench", "label": "Benchmark", "requires_variant": true, "hidden": true,
                "run": {"linux-x86_64": {"command": ["run.sh", "", "two words"]}}}],
        "variants": [
            {"id": "split", "label": "Split", "args": [], "env": {}},
            {"id": "long", "label": "Long", "actions": ["bench"], "args": ["10"],
                "env": {"LOOK": ""}}],
        "payloads": [
            {"kind": "build", "target": "linux-x86_64",
                "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
                "size": 1, "unpacked_size": 1},
            {"kind": "source",
                "sha256": "1111111111111111111111111111111111111111111111111111111111111111",
                "size": 1, "unpacked_size": 1}],
        "source": {"dir": "games/sunward", "left_out": ["art"],
            "targets": ["linux-x86_64", "macos-arm64"], "needs": "Rust",
            "build": ["cargo", "build"], "run": {"play": ["target/app"]}}
    }"#;

    #[test]
    fn format_3_has_one_way_to_say_something() {
        let key = SecretKey::generate().unwrap();
        let check = |record: &Value| verify(sign_anything(&key, record), &[key.public()]);
        verify(sign_text(&key, FORMAT_3), &[key.public()]).unwrap();
        let good: Value = serde_json::from_str(FORMAT_3).unwrap();
        check(&good).unwrap();
        // What may be missing: that isn't left out, and the other way round.
        for (parent, name, value) in [
            ("", "revision", Value::Null),
            ("", "created", json!("2026-12-23T04:05:06.120Z")),
            ("", "created", json!("2026-12-23T05:05:06.12+01:00")),
            ("/actions/0", "hidden", json!(false)),
            ("/actions/0", "requires_variant", json!(false)),
            ("/actions/1", "default_variant", Value::Null),
            ("/variants/0", "actions", Value::Null),
            ("/payloads/1", "target", Value::Null),
            ("/source", "dir", Value::Null),
            ("/source", "left_out", json!([])),
        ] {
            let mut bad = good.clone();
            bad.pointer_mut(parent).unwrap()[name] = value;
            println!("{parent}/{name} {}", bad.pointer(parent).unwrap()[name]);
            let part = parent.split('/').nth(1).unwrap_or(name);
            refused(check(&bad), &format!("in `{part}` in another way"));
        }
        for (parent, name) in [
            ("", "commit"),
            ("/variants/0", "args"),
            ("/variants/0", "env"),
        ] {
            let mut bad = good.clone();
            let parts = bad.pointer_mut(parent).unwrap().as_object_mut().unwrap();
            parts.remove(name).unwrap();
            println!("no {parent}/{name}");
            let part = parent.split('/').nth(1).unwrap_or(name);
            refused(check(&bad), &format!("in `{part}` in another way"));
        }
        // Formats 1 and 2 accept all of these, now as before.
        let mut old = good.clone();
        old.as_object_mut().unwrap().remove("source");
        old["format"] = json!(2);
        old["revision"] = Value::Null;
        old["created"] = json!("2026-12-23T05:05:06.12000+01:00");
        old["actions"][0]["hidden"] = json!(false);
        old["actions"][0]["requires_variant"] = json!(false);
        old["actions"][1]["default_variant"] = Value::Null;
        old["variants"][0] = json!({"id": "split", "label": "Split", "actions": null});
        old["payloads"][1]["target"] = Value::Null;
        old.as_object_mut().unwrap().remove("commit");
        assert_eq!(check(&old).unwrap().record().format, 2);
        let mut old = serde_json::to_value(record()).unwrap();
        old.as_object_mut().unwrap().remove("commit");
        old["payloads"][0]["target"] = json!("linux-x86_64");
        old["variants"] = json!([{"id": "split", "label": "Split"}]);
        assert_eq!(check(&old).unwrap().record().format, 1);
        // Also one that says a higher format than it needs.
        old["format"] = json!(2);
        check(&old).unwrap();
        old["format"] = json!(3);
        refused(check(&old), "as it needs only 1");
    }

    /// The same for format 4: a release that is a branch and nothing else.
    const FORMAT_4: &str = r#"{
        "format": 4, "app": {"id": "demo", "name": "Demo"},
        "release": "r1", "version": "1", "title": "First", "notes": "Look at the light",
        "created": "2026-12-29T04:05:06.12Z",
        "commit": {"id": "3e4942a63e4942a63e4942a63e4942a63e4942a6", "dirty": false},
        "actions": [], "variants": [], "payloads": [],
        "checkout": {"branch": "look/dusk", "repository": "git@example.com:someone/demo.git"}
    }"#;

    #[test]
    fn format_4_is_read_and_checked() {
        let key = SecretKey::generate().unwrap();
        let check = |record: &Value| verify(sign_anything(&key, record), &[key.public()]);
        let release = verify(sign_text(&key, FORMAT_4), &[key.public()]).unwrap();
        assert!(release.record().is_only_branch());
        assert_eq!(release.record().lowest_format(), 4);
        let good: Value = serde_json::from_str(FORMAT_4).unwrap();
        let again = sign(release.record(), &key).unwrap();
        let written: Value = serde_json::from_slice(&again.record).unwrap();
        assert_eq!(written, good);
        // Without an address, which can have had a login in it.
        let mut unnamed = good.clone();
        unnamed["checkout"] = json!({"branch": "main"});
        check(&unnamed).unwrap();
        // With a build, and with everything of the older formats.
        let mut built: Value = serde_json::from_str(FORMAT_3).unwrap();
        built["format"] = json!(4);
        refused(check(&built), "as it needs only 3");
        built["commit"] = good["commit"].clone();
        built["checkout"] = good["checkout"].clone();
        let release = check(&built).unwrap();
        assert!(!release.record().is_only_branch());
        assert_eq!(release.record().source_build.iter().count(), 1);

        let id = |id: &str| json!({"id": id, "dirty": false});
        let whole = "3e4942a63e4942a63e4942a63e4942a63e4942a6";
        let action = json!([{"id": "play", "label": "Play",
            "run": {"linux-x86_64": {"command": ["run.sh"]}}}]);
        let variant = json!([{"id": "a", "label": "A", "args": [], "env": {}}]);
        let source =
            json!([{"kind": "source", "size": 1, "unpacked_size": 1, "sha256": "1".repeat(64)}]);
        let whole_id = "whole id of a commit";
        for (pointer, value, reason) in [
            ("/checkout/branch", json!("a..b"), "none that git takes"),
            ("/checkout/branch", json!("-x"), "none that git takes"),
            ("/checkout/branch", json!("a b"), "none that git takes"),
            ("/checkout/branch", json!("HEAD"), "none that git takes"),
            ("/checkout/branch", json!(""), "none that git takes"),
            ("/checkout/branch", json!("rampe/look/1"), "side branch"),
            ("/checkout/branch", json!("rampe"), "side branch"),
            ("/checkout/branch", json!("a\u{202e}b"), "how text is shown"),
            (
                "/checkout/branch",
                json!("a".repeat(245)),
                "longer than 244",
            ),
            ("/checkout/branch", json!(null), "can't be read"),
            ("/checkout/branch", json!(["main"]), "can't be read"),
            ("/checkout/repository", json!(null), "in another way"),
            ("/checkout/repository", json!(""), "no address"),
            (
                "/checkout/repository",
                json!("https://me:pw@example.com/x"),
                "a password",
            ),
            (
                "/checkout/repository",
                json!("https://token@example.com/x"),
                "a login",
            ),
            (
                "/checkout/repository",
                json!("ssh://me:pw@example.com/x"),
                "a password",
            ),
            ("/checkout/repository", json!("ext::sh -c x"), "a space"),
            ("/checkout/repository", json!("ext::sh"), "start a program"),
            (
                "/checkout/repository",
                json!("--upload-pack=x"),
                "start with `-`",
            ),
            (
                "/checkout/repository",
                json!("http://example.com/x"),
                "on the way",
            ),
            (
                "/checkout/repository",
                json!("/home/me/demo"),
                "a directory on the computer",
            ),
            (
                "/checkout/repository",
                json!("https://example.com/demo?token=x"),
                "a query in its address",
            ),
            (
                "/checkout/repository",
                json!("https://example.com/demo#x"),
                "a query in its address",
            ),
            ("/checkout/surprise", json!(1), "unknown field"),
            ("/checkout", json!(null), "at least one action"),
            ("/checkout", json!({}), "missing field `branch`"),
            (
                "/checkout",
                json!(["main", "example.com:x"]),
                "has a list where",
            ),
            ("/checkout", json!("main"), "can't be read"),
            ("/commit", json!(null), whole_id),
            ("/commit", id("3e4942a6"), whole_id),
            ("/commit", id(&whole.to_uppercase()), whole_id),
            ("/commit", json!({"id": whole, "dirty": true}), whole_id),
            ("/actions", action, "it has actions"),
            ("/variants", variant, "it has variants"),
            ("/source", json!({"needs": "a"}), "it has `source`"),
            ("/payloads", source, "at least one action"),
            ("/title", json!(""), "is empty"),
            ("/format", json!(3), "`checkout`, which came with format 4"),
            ("/format", json!(2), "`checkout`, which came with format 4"),
            ("/format", json!(1), "`checkout`, which came with format 4"),
        ] {
            let mut bad = good.clone();
            let (parent, name) = pointer.rsplit_once('/').unwrap();
            bad.pointer_mut(parent).unwrap()[name] = value;
            println!("{pointer} {}", bad.pointer(pointer).unwrap());
            refused(check(&bad), reason);
        }
        // Without a build and without a branch there is nothing in it, in any format.
        for format in [1, 4] {
            let mut empty = good.clone();
            empty.as_object_mut().unwrap().remove("checkout");
            empty["format"] = json!(format);
            assert!(check(&empty).is_err());
        }
        let twice = FORMAT_4.replacen("\"branch\"", "\"branch\": \"main\", \"branch\"", 1);
        refused(
            verify(sign_text(&key, &twice), &[key.public()]),
            "there twice",
        );
        // The publisher hears the same before it signs.
        let mut record = ReleaseRecord::parse(FORMAT_4.as_bytes()).unwrap();
        record.commit = None;
        assert_eq!(sign(&record, &key).unwrap_err().kind, Kind::Invalid);
    }

    /// Of two values with one name, one reader takes the last and another one the first. So the same
    /// signed bytes would start two different programs.
    #[test]
    fn no_name_is_there_twice_in_format_3() {
        let key = SecretKey::generate().unwrap();
        let check = |text: &str| verify(sign_text(&key, text), &[key.public()]);
        let mut good = as_written(newer_record());
        let with_source = record_with_source();
        for name in ["format", "payloads", "source"] {
            good[name] = with_source[name].clone();
        }
        good["variants"][0]["env"] = json!({"LOOK": "high"});
        let good = good.to_string();
        check(&good).unwrap();
        let of_action = r#""run":{"linux-x86_64":{"#;
        for (at, more, name) in [
            (
                r#""run":{"play":["#,
                r#""run":{"play":["evil"],"play":["#,
                "play",
            ),
            (
                r#""run":{"play":["#,
                r#""run":{"pl\u0061y":["evil"],"play":["#,
                "play",
            ),
            (r#""LOOK":"#, r#""LOOK":"low","LOOK":"#, "LOOK"),
            (
                of_action,
                r#""run":{"linux-x86_64":{"command":["evil"]},"linux-x86_64":{"#,
                "linux-x86_64",
            ),
            (r#""source":{"#, r#""source":null,"source":{"#, "source"),
            (r#""needs":"#, r#""needs":"nothing","needs":"#, "needs"),
            (r#""title":"#, r#""title":"x","title":"#, "title"),
        ] {
            assert!(good.contains(at), "{at}");
            let bad = good.replacen(at, more, 1);
            println!("{bad}");
            refused(check(&bad), &format!("`{name}` is there twice"));
        }
        // The older formats let it through where the names are free, and still do.
        let mut old = newer_record();
        old["variants"][0]["env"] = json!({"LOOK": "high"});
        let old = old.to_string();
        let twice = old
            .replacen(r#""LOOK":"#, r#""LOOK":"low","LOOK":"#, 1)
            .replacen(
                of_action,
                r#""run":{"linux-x86_64":{"command":["other"]},"linux-x86_64":{"#,
                1,
            );
        assert!(twice.len() > old.len() + 40);
        assert_eq!(
            check(&twice).unwrap().record(),
            check(&old).unwrap().record()
        );
    }

    #[test]
    fn formats_1_and_2_have_no_source_whatever_its_value() {
        let key = SecretKey::generate().unwrap();
        let mut good = record_with_source();
        let says = good.as_object_mut().unwrap().remove("source").unwrap();
        for format in [1, 2] {
            good["format"] = json!(format);
            verify(sign_anything(&key, &good), &[key.public()]).unwrap();
            for value in [says.clone(), json!({}), Value::Null, json!([]), json!("x")] {
                let mut bad = good.clone();
                bad["source"] = value;
                let result = verify(sign_anything(&key, &bad), &[key.public()]);
                refused(result, "`source`, which came with format 3");
            }
        }
    }

    /// The same record in both formats, with a second platform that only `second` runs on.
    fn on_two_platforms(second: Value) -> [Value; 2] {
        [1, 2].map(|format| {
            let mut json = serde_json::to_value(record()).unwrap();
            json["format"] = json!(format);
            let mut mac = json["payloads"][0].clone();
            mac["target"] = json!("macos-arm64");
            json["payloads"].as_array_mut().unwrap().push(mac);
            json["actions"].as_array_mut().unwrap().push(second.clone());
            json
        })
    }

    #[test]
    fn builds_and_actions_need_each_other() {
        let key = SecretKey::generate().unwrap();
        let check = |record: &Value| verify(sign_anything(&key, record), &[key.public()]);
        let run = json!({"macos-arm64": {"command": ["run.sh"]}});
        let tour = json!({"id": "tour", "label": "Tour", "run": run});
        for good in on_two_platforms(tour.clone()) {
            check(&good).unwrap();
            let mut idle = good.clone();
            idle["actions"].as_array_mut().unwrap().remove(1);
            refused(check(&idle), "the build for macos-arm64 has no action");
            let mut missing = good.clone();
            missing["payloads"].as_array_mut().unwrap().remove(1);
            refused(
                check(&missing),
                "`tour` runs on macos-arm64, but there is no",
            );
            // Files to build it from are no build.
            let mut source = good;
            let payload = source["payloads"][1].as_object_mut().unwrap();
            payload.insert("kind".into(), json!("source"));
            payload.remove("target");
            refused(
                check(&source),
                "`tour` runs on macos-arm64, but there is no",
            );
        }
        // Something to press on one platform doesn't help on the other.
        let mut hidden = tour;
        hidden["hidden"] = json!(true);
        let [_, record] = on_two_platforms(hidden);
        refused(check(&record), "for macos-arm64 are hidden");
    }

    #[test]
    fn source_and_builds_do_not_pass_for_each_other() {
        let key = SecretKey::generate().unwrap();
        let check = |record: &Value| verify(sign_anything(&key, record), &[key.public()]);
        for format in [1, 2] {
            let mut good = serde_json::to_value(record()).unwrap();
            good["format"] = json!(format);
            let mut source = good["payloads"][0].clone();
            source["kind"] = json!("source");
            source.as_object_mut().unwrap().remove("target");
            let payloads = |payloads: &[&Value]| {
                let mut record = good.clone();
                record["payloads"] = json!(payloads);
                record
            };
            let build = &good["payloads"][0];
            // In any order.
            for both in [payloads(&[build, &source]), payloads(&[&source, build])] {
                let release = check(&both).unwrap();
                let record = release.record();
                assert_eq!(record.lowest_format(), 1);
                assert!(record.source().unwrap().target.is_none());
                assert_eq!((record.builds().count(), record.targets().count()), (1, 1));
            }
            let two = payloads(&[build, &source, &source]);
            refused(check(&two), "two payloads are source");
            let mut with_target = source.clone();
            with_target["target"] = build["target"].clone();
            refused(check(&payloads(&[build, &with_target])), "target");
            // It can't stand in for the build either.
            refused(check(&payloads(&[&with_target])), "target");
            let mut without = build.clone();
            without.as_object_mut().unwrap().remove("target");
            refused(check(&payloads(&[build, &without])), "target");
            refused(check(&payloads(&[&without])), "target");
            // Something has to start.
            refused(check(&payloads(&[&source])), "there is no");
            let mut other = source.clone();
            other["kind"] = json!("sources");
            refused(check(&payloads(&[build, &other])), "sources");
        }
    }

    #[test]
    fn a_list_does_not_pass_for_an_object() {
        let key = SecretKey::generate().unwrap();
        let check = |record: &Value| verify(sign_anything(&key, record), &[key.public()]);
        let mut good = serde_json::to_value(record()).unwrap();
        good["commit"] = json!({"id": "3e4942a606", "dirty": false});
        good["variants"] = json!([{"id": "split", "label": "Split", "args": [], "env": {}}]);
        let run = good["actions"][0]["run"].clone();
        let sha = good["payloads"][0]["sha256"].clone();
        for format in [1, 2] {
            good["format"] = json!(format);
            check(&good).unwrap();
            for (pointer, list) in [
                ("/app", json!(["demo", "Demo"])),
                ("/commit", json!(["3e4942a606", false])),
                (
                    "/actions/0",
                    json!(["play", "Play", null, false, false, run]),
                ),
                ("/actions/0/run/linux-x86_64", json!([["run.sh"]])),
                ("/variants/0", json!(["split", "Split", null, [], {}])),
                ("/payloads/0", json!(["build", "linux-x86_64", sha, 1, 1])),
            ] {
                let mut bad = good.clone();
                *bad.pointer_mut(pointer).unwrap() = list;
                refused(check(&bad), "has a list where an object");
            }
            let fields = [
                "format", "app", "release", "version", "title", "notes", "created", "commit",
                "revision", "actions", "variants", "payloads",
            ];
            let all: Vec<_> = fields.map(|name| good[name].clone()).into();
            refused(check(&json!(all)), "");
        }
    }

    #[test]
    fn format_1_cannot_carry_what_came_later() {
        let key = SecretKey::generate().unwrap();
        let mut good = serde_json::to_value(record()).unwrap();
        good["variants"] = json!([{"id": "split", "label": "Split"}]);
        verify(sign_anything(&key, &good), &[key.public()]).unwrap();
        // Also what says nothing: a launcher that knows only format 1 refuses the name.
        for (parent, name, value) in [
            ("", "revision", json!("4f2a1c9")),
            ("", "revision", Value::Null),
            ("/actions/0", "default_variant", json!("split")),
            ("/actions/0", "default_variant", Value::Null),
            ("/actions/0", "requires_variant", json!(true)),
            ("/actions/0", "requires_variant", json!(false)),
            ("/actions/0", "hidden", json!(true)),
            ("/actions/0", "hidden", json!(false)),
            ("/variants/0", "actions", json!(["play"])),
            ("/variants/0", "actions", Value::Null),
        ] {
            let mut bad = good.clone();
            bad.pointer_mut(parent).unwrap()[name] = value;
            refused(
                verify(sign_anything(&key, &bad), &[key.public()]),
                &format!("`{name}`, which came with format 2"),
            );
        }
        // And this program doesn't write one.
        let mut lying = record();
        lying.revision = Some("4f2a1c9".into());
        let error = sign(&lying, &key).unwrap_err();
        assert!(error.message.contains("needs 2"), "{error}");
    }

    #[test]
    fn refuses_a_signed_record_that_breaks_the_rules() {
        let key = SecretKey::generate().unwrap();
        let good = record();
        let mut titled = good.clone();
        titled.title = "First\u{1b}[2J".into();
        let mut empty = good.clone();
        empty.payloads.clear();
        let mut newer = good;
        newer.format = 5;
        for (bad, reason) in [
            (titled, "control characters"),
            (empty, "no payload"),
            (newer, "update Rampe"),
        ] {
            // `sign` would refuse them too.
            refused(verify(sign_anything(&key, &bad), &[key.public()]), reason);
        }
    }
}
