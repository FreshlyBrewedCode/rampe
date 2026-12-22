//! What a release is. The manifest and the signed record share these types, so a value that
//! exists has passed the same checks in both.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path};
use std::str::FromStr;

use jiff::Timestamp;
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{Error, Result};

/// The record format this version writes and reads. Any change to its shape raises it.
pub const FORMAT: u32 = 1;

/// A checked string: `FromStr` holds the rule, serde and `Display` follow from it.
macro_rules! checked_string {
    ($name:ident) => {
        impl TryFrom<String> for $name {
            type Error = Error;
            fn try_from(text: String) -> Result<Self> {
                text.parse()
            }
        }
        impl From<$name> for String {
            fn from(value: $name) -> String {
                value.0
            }
        }
        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.pad(&self.0)
            }
        }
    };
}

/// Names an app, release, action, variant, source or run. Always safe as a file name, also where
/// upper and lower case are the same.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Id(String);
checked_string!(Id);

impl FromStr for Id {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        let ends = |c: char| c == '-';
        if text.is_empty()
            || text.len() > 64
            || !text.chars().all(allowed)
            || text.starts_with(ends)
            || text.ends_with(ends)
        {
            return Err(Error::invalid(format!(
                "`{}` is not a valid id: use 1 to 64 of a-z, 0-9 and `-`, with no `-` at either end",
                text.escape_debug()
            )));
        }
        Ok(Id(text.to_owned()))
    }
}

/// A platform, written `os-arch`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Target(String);
checked_string!(Target);

impl Target {
    pub const KNOWN: [&'static str; 4] =
        ["linux-arm64", "linux-x86_64", "macos-arm64", "macos-x86_64"];

    /// The platform this program was built for.
    pub fn current() -> Self {
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            other => other,
        };
        Target(format!("{}-{arch}", std::env::consts::OS))
    }
}

impl FromStr for Target {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        if !Self::KNOWN.contains(&text) {
            return Err(Error::invalid(format!(
                "`{}` is not a known target, use one of {}",
                text.escape_debug(),
                Self::KNOWN.join(", ")
            )));
        }
        Ok(Target(text.to_owned()))
    }
}

/// The SHA-256 of a payload file, which is also its name in the store.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BlobId(String);
checked_string!(BlobId);

impl FromStr for BlobId {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        let digit = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
        if text.len() != 64 || !text.chars().all(digit) {
            let shown = text.escape_debug();
            return Err(Error::invalid(format!("`{shown}` is not a SHA-256")));
        }
        Ok(BlobId(text.to_owned()))
    }
}

/// A path below some directory. Never absolute, never with `.` or `..`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RelativePath(String);
checked_string!(RelativePath);

impl FromStr for RelativePath {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        let normal = |c| matches!(c, Component::Normal(_));
        if text.is_empty()
            || text.chars().any(char::is_control)
            || !Path::new(text).components().all(normal)
        {
            return Err(Error::invalid(format!(
                "`{}` must be a relative path that stays inside its directory, without `.` or `..`",
                text.escape_debug()
            )));
        }
        Ok(RelativePath(text.to_owned()))
    }
}

/// A program and its arguments. Never a shell string.
struct Words(Vec<String>);

impl<'de> Deserialize<'de> for Words {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct List;
        impl<'de> Visitor<'de> for List {
            type Value = Words;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(r#"a list such as ["program", "argument"], not a shell string"#)
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Words, A::Error> {
                let mut words = Vec::new();
                while let Some(word) = seq.next_element()? {
                    words.push(word);
                }
                Ok(Words(words))
            }
        }
        deserializer.deserialize_seq(List)
    }
}

fn check_words(words: &[String]) -> Result<&str> {
    if words.iter().any(|w| w.contains('\0')) {
        return Err(Error::invalid("a command can't contain a NUL character"));
    }
    match words.first() {
        Some(program) => Ok(program),
        None => Err(Error::invalid("a command needs at least a program")),
    }
}

/// How an action starts: a program inside the payload and its arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Words", into = "Vec<String>")]
pub struct Command {
    pub program: RelativePath,
    pub args: Vec<String>,
}

impl TryFrom<Words> for Command {
    type Error = Error;
    fn try_from(Words(mut words): Words) -> Result<Self> {
        let program = check_words(&words)?.parse()?;
        let args = words.split_off(1);
        Ok(Command { program, args })
    }
}

impl From<Command> for Vec<String> {
    fn from(command: Command) -> Self {
        let mut words = vec![command.program.into()];
        words.extend(command.args);
        words
    }
}

/// A command on the machine that builds. Its program is a file next to the manifest when it has
/// a `/`, and is looked up in `PATH` when it is a bare name such as `cargo`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Words", into = "Vec<String>")]
pub struct BuildCommand(Vec<String>);

impl TryFrom<Words> for BuildCommand {
    type Error = Error;
    fn try_from(Words(words): Words) -> Result<Self> {
        check_words(&words)?.parse::<RelativePath>()?;
        Ok(BuildCommand(words))
    }
}

impl From<BuildCommand> for Vec<String> {
    fn from(command: BuildCommand) -> Self {
        command.0
    }
}

impl BuildCommand {
    pub fn words(&self) -> &[String] {
        &self.0
    }

    pub fn program(&self) -> &str {
        &self.0[0]
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub id: Id,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub id: Id,
    pub label: String,
    pub run: BTreeMap<Target, Launch>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub command: Command,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variant {
    pub id: Id,
    pub label: String,
    /// Added after the action's own arguments.
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    pub id: String,
    /// The working tree had changes that this commit doesn't contain.
    pub dirty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PayloadKind {
    Build,
    Source,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Payload {
    pub kind: PayloadKind,
    /// Set for a build, absent for source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Target>,
    pub sha256: BlobId,
    /// Bytes of the compressed file.
    pub size: u64,
    /// Bytes of the archive inside it. Unpacking stops at this many.
    pub unpacked_size: u64,
}

/// Everything a release says about itself. This is plain data that anybody can write. Only a
/// [`Release`](crate::release::Release) has been checked against a trusted key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseRecord {
    pub format: u32,
    pub app: App,
    pub release: Id,
    pub version: String,
    pub title: String,
    pub notes: String,
    pub created: Timestamp,
    pub commit: Option<Commit>,
    pub actions: Vec<Action>,
    pub variants: Vec<Variant>,
    pub payloads: Vec<Payload>,
}

impl ReleaseRecord {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        // Only the format is read first, so a newer record gets a useful message.
        #[derive(Deserialize)]
        struct Format {
            format: u32,
        }
        let unreadable = |e| Error::refused(format!("the release record can't be read: {e}"));
        let Format { format } = serde_json::from_slice(bytes).map_err(unreadable)?;
        if format != FORMAT {
            return Err(Error::refused(format!(
                "the release record has format {format} and this Rampe reads format {FORMAT}, update Rampe"
            )));
        }
        let record: Self = serde_json::from_slice(bytes).map_err(unreadable)?;
        record.check()?;
        Ok(record)
    }

    /// The rules that the types alone don't express.
    pub fn check(&self) -> Result<()> {
        check_line("the app name", &self.app.name, 100)?;
        check_line("the version", &self.version, 100)?;
        check_line("the title", &self.title, 200)?;
        check_text("the notes", &self.notes, 64 * 1024)?;
        if let Some(commit) = &self.commit
            && !(commit.id.len() >= 7 && commit.id.chars().all(|c| c.is_ascii_hexdigit()))
        {
            return Err(Error::invalid("the commit is not a git commit id"));
        }
        check_actions(&self.actions)?;
        check_variants(&self.variants)?;
        if self.payloads.is_empty() {
            return Err(Error::invalid("the release has no payload"));
        }
        let mut targets = BTreeSet::new();
        for payload in &self.payloads {
            if payload.target.is_some() != (payload.kind == PayloadKind::Build) {
                return Err(Error::invalid(
                    "a build payload needs a target, and source can't have one",
                ));
            }
            if !targets.insert(&payload.target) {
                return Err(Error::invalid("two payloads are for the same target"));
            }
        }
        Ok(())
    }

    /// The build for a platform.
    pub fn build(&self, target: &Target) -> Option<&Payload> {
        self.payloads
            .iter()
            .find(|p| p.target.as_ref() == Some(target))
    }

    pub fn targets(&self) -> impl Iterator<Item = &Target> {
        self.payloads.iter().filter_map(|p| p.target.as_ref())
    }
}

pub(crate) fn check_actions(actions: &[Action]) -> Result<()> {
    unique("action", actions.iter().map(|a| &a.id))?;
    if actions.is_empty() {
        return Err(Error::invalid("there must be at least one action"));
    }
    for action in actions {
        check_line("an action label", &action.label, 100)?;
        if action.run.is_empty() {
            let id = &action.id;
            return Err(Error::invalid(format!("action `{id}` runs on no target")));
        }
    }
    Ok(())
}

pub(crate) fn check_variants(variants: &[Variant]) -> Result<()> {
    unique("variant", variants.iter().map(|v| &v.id))?;
    for Variant {
        id,
        label,
        args,
        env,
    } in variants
    {
        check_line("a variant label", label, 100)?;
        if args.iter().chain(env.values()).any(|v| v.contains('\0')) {
            let message = format!("variant `{id}` contains a NUL character");
            return Err(Error::invalid(message));
        }
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        for name in env.keys() {
            let starts_well = !name.starts_with(|c: char| c.is_ascii_digit());
            if name.is_empty() || !name.chars().all(word) || !starts_well {
                let name = name.escape_debug();
                return Err(Error::invalid(format!(
                    "variant `{id}`: `{name}` is not a usable environment variable name"
                )));
            }
            if name.starts_with("RAMPE_") {
                return Err(Error::invalid(format!(
                    "variant `{id}` can't set `{name}`, Rampe sets the RAMPE_ variables itself"
                )));
            }
        }
    }
    Ok(())
}

/// Characters that change how the text around them is shown: control characters, line ends that
/// don't look like one, and those that turn the direction of reading.
pub fn is_deceptive(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// At most `limit` characters of a text, in a form that `check_text` accepts.
pub(crate) fn shortened(text: &str, limit: usize) -> String {
    let harmless = |c| match c {
        '\n' | '\t' => c,
        c if is_deceptive(c) => char::REPLACEMENT_CHARACTER,
        c => c,
    };
    let mut chars = text.chars().map(harmless);
    let mut short: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        short.pop();
        short.push('…');
    }
    short
}

/// A number of bytes for people.
pub fn size_text(bytes: u64) -> String {
    match bytes {
        0..1000 => format!("{bytes} B"),
        1000..1_000_000 => format!("{:.1} kB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.1} GB", bytes as f64 / 1e9),
    }
}

fn unique<'a>(what: &str, ids: impl Iterator<Item = &'a Id>) -> Result<()> {
    let mut seen = BTreeSet::new();
    for id in ids {
        if !seen.insert(id) {
            return Err(Error::invalid(format!("two {what}s have the id `{id}`")));
        }
    }
    Ok(())
}

/// One visible line. Control characters could rewrite what a terminal shows.
pub(crate) fn check_line(what: &str, text: &str, limit: usize) -> Result<()> {
    if text.trim().is_empty() {
        return Err(Error::invalid(format!("{what} is empty")));
    }
    if text.contains('\n') {
        return Err(Error::invalid(format!("{what} must be a single line")));
    }
    check_text(what, text, limit)
}

pub(crate) fn check_text(what: &str, text: &str, limit: usize) -> Result<()> {
    if text.chars().count() > limit {
        return Err(Error::invalid(format!(
            "{what} is longer than {limit} characters"
        )));
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(Error::invalid(format!("{what} has control characters")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_safe_file_names() {
        for good in ["a", "sunward", "20261222-101500-a1b2c3"] {
            good.parse::<Id>().unwrap();
        }
        let long = "a".repeat(65);
        for bad in [
            "", ".", "..", "a/b", "A", "-a", "a-", "a b", "a\n", "é", &long,
        ] {
            assert!(bad.parse::<Id>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn paths_stay_inside() {
        for good in ["run.sh", "My App.app/Contents/MacOS/My App", "..a/b.."] {
            good.parse::<RelativePath>().unwrap();
        }
        for bad in [
            "",
            "/bin/sh",
            "..",
            "../x",
            "a/../../x",
            "./x",
            "a\0b",
            "a\nb",
        ] {
            assert!(bad.parse::<RelativePath>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_current_platform_is_known() {
        Target::current().as_str().parse::<Target>().unwrap();
    }

    #[test]
    fn a_newer_record_asks_for_an_update() {
        let error = ReleaseRecord::parse(br#"{"format":2,"surprise":true}"#).unwrap_err();
        assert!(error.message.contains("update Rampe"), "{error}");
    }
}
