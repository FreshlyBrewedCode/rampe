//! Signing and verifying releases.
//!
//! A release travels as two files: the record, a JSON document, and a detached signature over
//! its exact bytes. The record names each payload by hash and size, so the signature covers them.

use serde::{Deserialize, Serialize};

use crate::error::{Error, Kind, Result};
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
            return Err(Error::refused(format!(
                "it is signed with the key {}, which is not trusted for the source `{source}`",
                file.key.escape_debug()
            )));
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
        let bytes = serde_json::to_vec(record).unwrap();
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
            ("/surprise", json!(1), "unknown field"),
            ("/format", json!(1), "came with format 2"),
            ("/format", json!(3), "update Rampe"),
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
        newer.format = 3;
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
