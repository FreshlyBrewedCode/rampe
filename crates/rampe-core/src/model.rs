//! What a release is. The manifest and the signed record share these types, so a value that
//! exists has passed the same checks in both.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::RangeInclusive;
use std::path::{Component, Path};
use std::str::FromStr;

use jiff::Timestamp;
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::archive;
use crate::error::{Error, Result};
use crate::project::{Address, is_side};
use crate::worktree::LeftOut;

/// The record formats this version reads. Any change to the shape of a record adds one. A record is
/// written in the [lowest that can express it](ReleaseRecord::lowest_format).
pub const FORMATS: RangeInclusive<u32> = 1..=4;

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

/// Most bytes of a [`PlainPath`]. A Mac takes at most 1024 for a whole path, and it lies below some
/// other directory.
const LONGEST_PATH: usize = 512;

/// Most bytes of where a source is in its repository. Together with a path in it that leaves a
/// quarter of what a Mac takes for where the repository is.
const LONGEST_DIR: usize = 256;

/// A path below some directory that is written in only one way: no part of it is empty, `.` or
/// `..`, and nothing in it deceives whoever reads it. For paths that others compare.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PlainPath(String);
checked_string!(PlainPath);

impl FromStr for PlainPath {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        let is_part = |part: &str| !matches!(part, "" | "." | "..");
        if text.len() > LONGEST_PATH {
            return Err(Error::invalid(format!(
                "a path is longer than {LONGEST_PATH} bytes: `{}`",
                shortened(text, 60)
            )));
        }
        if !text.split('/').all(is_part) || text.chars().any(is_deceptive) {
            return Err(Error::invalid(format!(
                "`{}` must be a relative path that stays inside its directory, without `.`, `..`, empty parts or characters that change how text is shown",
                text.escape_debug()
            )));
        }
        Ok(PlainPath(text.to_owned()))
    }
}

impl PlainPath {
    pub fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl TryFrom<&RelativePath> for PlainPath {
    type Error = Error;
    /// `art/raw/` and `art//raw` are `art/raw`.
    fn try_from(path: &RelativePath) -> Result<Self> {
        let parts = Path::new(path.as_str()).components();
        let parts: Vec<_> = parts.map(|c| c.as_os_str().to_string_lossy()).collect();
        parts.join("/").parse()
    }
}

/// Most bytes of the name of a branch. Together with `refs/heads/` that is what a file system takes
/// for one name, and what the large hosts take.
const LONGEST_BRANCH: usize = 244;

/// The name of a branch that people work on. Git would take it, all of it can be seen, and it is
/// none of the side branches that Rampe makes.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BranchName(String);
checked_string!(BranchName);

impl FromStr for BranchName {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        let bad = |what: &str| {
            let shown = shortened(text, 60).escape_debug().to_string();
            Err(Error::invalid(format!("the branch name `{shown}` {what}")))
        };
        if text.len() > LONGEST_BRANCH {
            return bad(&format!("is longer than {LONGEST_BRANCH} bytes"));
        }
        // What `git check-ref-format --branch` refuses.
        let is_part =
            |part: &str| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock");
        let forbidden = |c: char| c.is_ascii_control() || " ~^:?*[\\".contains(c);
        if !text.split('/').all(is_part)
            || text.contains(forbidden)
            || text.contains("..")
            || text.contains("@{")
            || text.starts_with('-')
            || text.ends_with('.')
            || matches!(text, "@" | "HEAD")
        {
            return bad("is none that git takes");
        }
        if text.contains(|c: char| is_deceptive(c) || is_unseen(c) || c.is_whitespace()) {
            return bad("has characters that can't be seen or that change how text is shown");
        }
        if is_side(text) {
            return bad(
                "is that of a side branch. Those that start with `rampe/` are for what people send back",
            );
        }
        Ok(BranchName(text.to_owned()))
    }
}

/// Whether this is the full name of a commit, as git writes it.
pub(crate) fn is_commit(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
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

    /// Whether the program is a file below the directory where it starts, and not one that the
    /// computer has.
    pub(crate) fn is_file(&self) -> bool {
        self.program().contains('/')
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
    /// Used when nobody chooses one. Format 2, like the next two.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_variant: Option<Id>,
    /// It makes no sense without a variant.
    #[serde(default, skip_serializing_if = "is_false")]
    pub requires_variant: bool,
    /// For agents and scripts: started only by its id, and no button anywhere.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
    pub run: BTreeMap<Target, Launch>,
}

fn is_false(value: &bool) -> bool {
    !value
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
    /// The actions it is for. All of them if not given. Format 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<Vec<Id>>,
    /// Added after the action's own arguments.
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl Variant {
    pub fn applies_to(&self, action: &Id) -> bool {
        self.actions.as_ref().is_none_or(|a| a.contains(action))
    }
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

/// Most paths that a source can leave out.
const MOST_LEFT_OUT: usize = 1000;

/// What a release says about its source that the files alone don't: where they belong and how they
/// are built. Format 3.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SourceBuild {
    /// Where the files are in their repository. At its top if not given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<PlainPath>,
    /// Files and directories below `dir` that belong there and are not in the payload. Sorted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<PlainPath>,
    /// Where it can be built. Everywhere if not given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub targets: Option<BTreeSet<Target>>,
    /// What building needs, in a line for people.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<BuildCommand>,
    /// How each action starts in the directory where it was built.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub run: BTreeMap<Id, BuildCommand>,
}

impl SourceBuild {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether it says how to build something for this platform that can be started.
    pub fn is_for(&self, target: &Target) -> bool {
        let targets = self.targets.as_ref();
        !self.run.is_empty() && targets.is_none_or(|targets| targets.contains(target))
    }

    /// The commands whose program has to be in the source already, if it isn't one of the
    /// computer's own: with a build, that can make what `run` starts.
    pub(crate) fn first_commands(&self) -> impl Iterator<Item = &BuildCommand> {
        let run = self.run.values().filter(|_| self.build.is_none());
        self.build.iter().chain(run)
    }

    /// The rules for the manifest's section and for the record. Its paths have checked themselves.
    pub(crate) fn check(&self, actions: &[Action]) -> Result<()> {
        if let Some(dir) = &self.dir
            && dir.as_str().len() > LONGEST_DIR
        {
            return Err(Error::invalid(format!(
                "the source is from a directory whose path in the repository is longer than {LONGEST_DIR} bytes: `{}`",
                shortened(dir.as_str(), 60)
            )));
        }
        // Whoever puts the files there would write into the repository's own directory.
        if let Some(dir) = &self.dir
            && dir.as_str().split('/').any(archive::is_repository_name)
        {
            return Err(Error::invalid(format!(
                "the source is from `{}`, and git takes a part of that for a repository",
                dir.as_str().escape_debug()
            )));
        }
        check_left_out(&self.left_out)?;
        for id in self.run.keys() {
            if !actions.iter().any(|a| a.id == *id) {
                return Err(Error::invalid(format!(
                    "[source.run] names `{id}`, which is not an action"
                )));
            }
        }
        let for_people = |id: &Id| actions.iter().any(|a| a.id == *id && !a.hidden);
        if !self.run.is_empty() && !self.run.keys().any(for_people) {
            return Err(Error::invalid(
                "all actions in [source.run] are hidden, one must be for people",
            ));
        }
        if self.run.is_empty() && (self.build.is_some() || self.targets.is_some()) {
            return Err(Error::invalid(
                "[source] says how or where to build it, but without [source.run] nothing could be started after that",
            ));
        }
        if self.targets.as_ref().is_some_and(BTreeSet::is_empty) {
            return Err(Error::invalid(
                "`targets` in [source] is empty, leave it out if it can be built everywhere",
            ));
        }
        if let Some(needs) = &self.needs {
            check_name("`needs` in [source]", needs, 200)?;
        }
        for command in self.build.iter().chain(self.run.values()) {
            let program = command.program().parse::<PlainPath>();
            program.map_err(|e| Error::invalid(format!("a program in [source]: {e}")))?;
            let is_seen = |c: char| !c.is_whitespace() && !is_unseen(c);
            if !command.program().chars().any(is_seen) {
                return Err(Error::invalid(format!(
                    "a program in [source] has a name without anything to see: `{}`",
                    command.program().escape_unicode()
                )));
            }
        }
        let left_out = LeftOut::new(&self.left_out);
        for command in self.first_commands() {
            let program = Path::new(command.program());
            let is_file = command.is_file();
            if is_file && (left_out.has(program) || left_out.is_below(program)) {
                return Err(Error::invalid(format!(
                    "the source leaves out `{}`, so it could never be started from it",
                    command.program().escape_debug()
                )));
            }
        }
        Ok(())
    }
}

/// There is one way to write down what was left out, so that two records of the same are equal.
fn check_left_out(paths: &[PlainPath]) -> Result<()> {
    if paths.len() > MOST_LEFT_OUT {
        return Err(Error::invalid(format!(
            "the source leaves out {} paths, and {MOST_LEFT_OUT} are allowed",
            paths.len()
        )));
    }
    let all: BTreeSet<&Path> = paths.iter().map(PlainPath::as_path).collect();
    for path in paths {
        let mut above = path.as_path().ancestors().skip(1);
        if let Some(outer) = above.find(|above| all.contains(above)) {
            return Err(Error::invalid(format!(
                "the source leaves out `{}`, which is in `{}` already",
                path.as_str().escape_debug(),
                outer.display().to_string().escape_debug()
            )));
        }
    }
    for pair in paths.windows(2) {
        if pair[0] >= pair[1] {
            return Err(Error::invalid(format!(
                "what the source leaves out has `{}` twice or not in order",
                pair[1].as_str().escape_debug()
            )));
        }
    }
    Ok(())
}

/// The branch that a release was made from, and that can be opened as a worktree. Format 4.
///
/// Whoever reads it trusts nothing for that: a project that a person has added has to have the
/// commit on this branch, see [`Projects::open_release`](crate::project::Projects::open_release).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseCheckout {
    pub branch: BranchName,
    /// Where the publisher's git has the repository from. Text for a person who wants to add it as
    /// a project. Nothing clones or asks it by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<Address>,
}

impl ReleaseCheckout {
    /// An address without a login in it, that means the same on another computer. Behind a `?` or
    /// a `#` there can be a login too, and no git server needs one.
    pub(crate) fn can_say(repository: &Address) -> bool {
        !repository.as_str().starts_with('/') && !repository.as_str().contains(['?', '#'])
    }

    fn check(&self, commit: Option<&Commit>) -> Result<()> {
        if !commit.is_some_and(|c| !c.dirty && is_commit(&c.id)) {
            return Err(Error::invalid(
                "the release names a branch, and not the whole id of a commit without other changes",
            ));
        }
        if !self.repository.iter().all(Self::can_say) {
            return Err(Error::invalid(
                "the repository of the release is a directory on the computer that published it, or has a query in its address",
            ));
        }
        Ok(())
    }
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
    /// Where the manifest is. That may be another repository than the app's own.
    pub commit: Option<Commit>,
    /// What people call the state of the app that this was made from. Format 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub actions: Vec<Action>,
    pub variants: Vec<Variant>,
    pub payloads: Vec<Payload>,
    /// More about the source that is among the payloads. Format 3.
    #[serde(default, rename = "source", skip_serializing_if = "Option::is_none")]
    pub source_build: Option<SourceBuild>,
    /// The branch that it can be opened as. Then it needs no payload. Format 4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<ReleaseCheckout>,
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
        if !FORMATS.contains(&format) {
            return Err(Error::refused(format!(
                "the release record has format {format} and this Rampe reads {} to {}, update Rampe",
                FORMATS.start(),
                FORMATS.end()
            )));
        }
        let given = serde_json::from_slice(bytes).map_err(unreadable)?;
        refuse_newer_fields(format, &given)?;
        if format >= 3 {
            // Of two values with one name serde takes the last, and others may take the first. In
            // older formats that was let through, and stays so.
            serde_json::from_slice::<NamesOnce>(bytes).map_err(unreadable)?;
        }
        let record: Self = serde_json::from_slice(bytes).map_err(unreadable)?;
        let written = serde_json::to_value(&record).map_err(unreadable)?;
        if !names_its_fields(&given, &written) {
            return Err(Error::refused(
                "the release record has a list where an object with named fields belongs",
            ));
        }
        record.check()?;
        if format >= 3 {
            record.check_spelling(&given, &written)?;
        }
        Ok(record)
    }

    /// From format 3 on there is one way to say something: what Rampe writes for it, apart from
    /// space and the order of names. Older formats never asked for that, and releases exist.
    fn check_spelling(&self, given: &Value, written: &Value) -> Result<()> {
        if self.format != self.lowest_format() {
            return Err(Error::refused(format!(
                "the release record says format {} in another way than Rampe writes it, as it needs only {}",
                self.format,
                self.lowest_format()
            )));
        }
        let objects = [given, written].into_iter().filter_map(Value::as_object);
        let names: BTreeSet<&String> = objects.flat_map(|object| object.keys()).collect();
        match names
            .iter()
            .find(|name| given.get(name) != written.get(name))
        {
            None => Ok(()),
            Some(name) => Err(Error::refused(format!(
                "the release record says something in `{name}` in another way than Rampe writes it, such as with an empty field or a list that is not in order"
            ))),
        }
    }

    /// The oldest format that has everything this record says. Launchers that don't know a newer
    /// one can still read what doesn't need it.
    pub fn lowest_format(&self) -> u32 {
        if self.checkout.is_some() {
            return 4;
        }
        if self.source_build.is_some() {
            return 3;
        }
        let newer = self.revision.is_some()
            || self
                .actions
                .iter()
                .any(|a| a.default_variant.is_some() || a.requires_variant || a.hidden)
            || self.variants.iter().any(|v| v.actions.is_some());
        if newer { 2 } else { 1 }
    }

    /// The rules that the types alone don't express. The publisher checks them before it signs,
    /// and every reader checks them again.
    pub fn check(&self) -> Result<()> {
        if self.format < self.lowest_format() {
            return Err(Error::invalid(format!(
                "the release record says format {} and needs {}",
                self.format,
                self.lowest_format()
            )));
        }
        check_line("the app name", &self.app.name, 100)?;
        check_line("the version", &self.version, 100)?;
        check_line("the title", &self.title, 200)?;
        check_text("the notes", &self.notes, 64 * 1024)?;
        if let Some(commit) = &self.commit
            && !(commit.id.len() >= 7 && commit.id.chars().all(|c| c.is_ascii_hexdigit()))
        {
            return Err(Error::invalid("the commit is not a git commit id"));
        }
        if let Some(revision) = &self.revision {
            check_revision(revision)?;
        }
        if let Some(checkout) = &self.checkout {
            checkout.check(self.commit.as_ref())?;
            if self.payloads.is_empty() {
                return self.check_only_branch();
            }
        }
        check_actions(&self.actions)?;
        check_variants(&self.variants)?;
        check_choices(&self.actions, &self.variants)?;
        if self.payloads.is_empty() {
            return Err(Error::invalid("the release has no payload"));
        }
        let mut targets = BTreeSet::new();
        for payload in &self.payloads {
            let twice = match (payload.kind, &payload.target) {
                (PayloadKind::Build, None) | (PayloadKind::Source, Some(_)) => {
                    return Err(Error::invalid(
                        "a build payload needs a target, and source can't have one",
                    ));
                }
                (PayloadKind::Build, Some(_)) => "two payloads are for the same target",
                (PayloadKind::Source, None) => "two payloads are source, and there can be one",
            };
            if !targets.insert(&payload.target) {
                return Err(Error::invalid(twice));
            }
        }
        if let Some(source) = &self.source_build {
            if self.source().is_none() {
                return Err(Error::invalid(
                    "the release says something about its source and doesn't carry it",
                ));
            }
            if source.is_empty() {
                return Err(Error::invalid(
                    "the release has `source` with nothing in it, which must be left out",
                ));
            }
            source.check(&self.actions)?;
        }
        // As in the manifest: whatever is offered can be started, and the other way round.
        for target in self.targets() {
            if !self.actions.iter().any(|a| a.run.contains_key(target)) {
                return Err(Error::invalid(format!(
                    "the build for {target} has no action"
                )));
            }
        }
        for action in &self.actions {
            if let Some(target) = action.run.keys().find(|t| self.build(t).is_none()) {
                let id = &action.id;
                return Err(Error::invalid(format!(
                    "action `{id}` runs on {target}, but there is no build for it"
                )));
            }
        }
        Ok(())
    }

    /// The rules for a release that is a branch and nothing else.
    fn check_only_branch(&self) -> Result<()> {
        let useless = [
            (self.actions.is_empty(), "actions"),
            (self.variants.is_empty(), "variants"),
            (self.source_build.is_none(), "`source`"),
        ];
        match useless.iter().find(|(is_missing, _)| !is_missing) {
            None => Ok(()),
            Some((_, what)) => Err(Error::invalid(format!(
                "the release has no build and no source, and it has {what}"
            ))),
        }
    }

    /// Whether it can only be opened as a branch, because it has no build at all.
    pub fn is_only_branch(&self) -> bool {
        self.checkout.is_some() && self.payloads.is_empty()
    }

    /// The builds, one for each platform that it has any for.
    pub fn builds(&self) -> impl Iterator<Item = &Payload> {
        self.payloads
            .iter()
            .filter(|p| p.kind == PayloadKind::Build)
    }

    /// The build for a platform.
    pub fn build(&self, target: &Target) -> Option<&Payload> {
        self.builds().find(|p| p.target.as_ref() == Some(target))
    }

    /// The platforms that there is a build for.
    pub fn targets(&self) -> impl Iterator<Item = &Target> {
        self.builds().filter_map(|p| p.target.as_ref())
    }

    /// How to build it on a platform that it has no build for, if it says so.
    pub fn buildable(&self, target: &Target) -> Option<&SourceBuild> {
        let source = self.source_build.as_ref().filter(|s| s.is_for(target));
        source.filter(|_| self.build(target).is_none())
    }

    /// Whether an action can be started on a platform: from the build for it, or from what is built
    /// there if there is none.
    pub fn starts_on(&self, action: &Action, target: &Target) -> bool {
        match self.buildable(target) {
            Some(says) => says.run.contains_key(&action.id),
            None => action.run.contains_key(target),
        }
    }

    /// What a platform can have of it: the build for it, or else the source.
    pub(crate) fn needed_on(&self, target: &Target) -> Option<&Payload> {
        self.build(target).or_else(|| self.source())
    }

    /// The files that it was made from, if it carries them. Nothing in here can be started.
    pub fn source(&self) -> Option<&Payload> {
        self.payloads.iter().find(|p| p.kind == PayloadKind::Source)
    }
}

/// Any JSON in which no object has a name twice, at any depth.
struct NamesOnce;

impl<'de> Deserialize<'de> for NamesOnce {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Any;
        impl<'de> Visitor<'de> for Any {
            type Value = NamesOnce;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("JSON")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<NamesOnce, A::Error> {
                let mut names = BTreeSet::new();
                while let Some(name) = map.next_key::<String>()? {
                    if names.contains(&name) {
                        let name = shortened(&name, 60);
                        return Err(serde::de::Error::custom(format!("`{name}` is there twice")));
                    }
                    names.insert(name);
                    map.next_value::<NamesOnce>()?;
                }
                Ok(NamesOnce)
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<NamesOnce, A::Error> {
                while seq.next_element::<NamesOnce>()?.is_some() {}
                Ok(NamesOnce)
            }
            fn visit_bool<E>(self, _: bool) -> std::result::Result<NamesOnce, E> {
                Ok(NamesOnce)
            }
            fn visit_i64<E>(self, _: i64) -> std::result::Result<NamesOnce, E> {
                Ok(NamesOnce)
            }
            fn visit_u64<E>(self, _: u64) -> std::result::Result<NamesOnce, E> {
                Ok(NamesOnce)
            }
            fn visit_f64<E>(self, _: f64) -> std::result::Result<NamesOnce, E> {
                Ok(NamesOnce)
            }
            fn visit_str<E>(self, _: &str) -> std::result::Result<NamesOnce, E> {
                Ok(NamesOnce)
            }
            fn visit_unit<E>(self) -> std::result::Result<NamesOnce, E> {
                Ok(NamesOnce)
            }
        }
        deserializer.deserialize_any(Any)
    }
}

/// Whether everything that Rampe writes as an object is one in what was `given` too. serde also
/// takes a list of the values in their order, and in that no field has a name to check.
fn names_its_fields(given: &Value, written: &Value) -> bool {
    match (given, written) {
        (Value::Object(given), Value::Object(written)) => written
            .iter()
            .all(|(name, value)| given.get(name).is_none_or(|g| names_its_fields(g, value))),
        (_, Value::Object(_)) => false,
        (Value::Array(given), Value::Array(written)) => given
            .iter()
            .zip(written)
            .all(|(given, written)| names_its_fields(given, written)),
        _ => true,
    }
}

/// A record that carries something of a later format than it says was made by nothing that we know.
/// The launchers that read only its format refuse it, and so does everybody else. This looks at what
/// is written, because `"hidden": false` and a missing one are the same once they are parsed.
fn refuse_newer_fields(format: u32, record: &Value) -> Result<()> {
    let list = |name: &str| record[name].as_array().into_iter().flatten();
    let action_fields = ["default_variant", "requires_variant", "hidden"];
    let revision = record.get("revision").map(|_| "revision");
    let of_action = list("actions")
        .find_map(|action| action_fields.into_iter().find(|f| action.get(f).is_some()));
    let of_variant = list("variants").find_map(|v| v.get("actions").map(|_| "actions"));
    let second = revision.or(of_action).or(of_variant);
    let third = record.get("source").map(|_| "source");
    let fourth = record.get("checkout").map(|_| "checkout");
    let fields = [(second, 2), (third, 3), (fourth, 4)].into_iter();
    let mut newer = fields.filter_map(|(field, since)| Some((field?, since)));
    match newer.find(|(_, since)| format < *since) {
        None => Ok(()),
        Some((field, since)) => Err(Error::refused(format!(
            "the release record says format {format} and has `{field}`, which came with format {since}"
        ))),
    }
}

pub(crate) fn check_revision(revision: &str) -> Result<()> {
    check_name("the revision", revision, 100)
}

/// A line that people compare or act on, so everything in it can be seen.
fn check_name(what: &str, text: &str, limit: usize) -> Result<()> {
    check_line(what, text, limit)?;
    if text.chars().any(|c| is_deceptive(c) || is_unseen(c)) {
        return Err(Error::invalid(format!(
            "{what} has characters that can't be seen or that change how text is shown"
        )));
    }
    Ok(())
}

/// Whether actions and variants fit together, so that everything that is offered can be started.
pub(crate) fn check_choices(actions: &[Action], variants: &[Variant]) -> Result<()> {
    for Variant {
        id, actions: of, ..
    } in variants
    {
        let Some(of) = of else { continue };
        if of.is_empty() {
            return Err(Error::invalid(format!(
                "variant `{id}` is for no action, leave `actions` out if it is for all"
            )));
        }
        if unique("action", of.iter()).is_err() {
            return Err(Error::invalid(format!(
                "variant `{id}` names an action twice"
            )));
        }
        if let Some(unknown) = of.iter().find(|of| !actions.iter().any(|a| a.id == **of)) {
            return Err(Error::invalid(format!(
                "variant `{id}` is for `{unknown}`, which is not an action"
            )));
        }
    }
    for action in actions {
        let id = &action.id;
        if let Some(default) = &action.default_variant {
            let Some(variant) = variants.iter().find(|v| v.id == *default) else {
                return Err(Error::invalid(format!(
                    "the default variant `{default}` of action `{id}` doesn't exist"
                )));
            };
            if !variant.applies_to(id) {
                return Err(Error::invalid(format!(
                    "the default variant `{default}` of action `{id}` is not for that action"
                )));
            }
        }
        if action.requires_variant && !variants.iter().any(|v| v.applies_to(id)) {
            return Err(Error::invalid(format!(
                "action `{id}` requires a variant, but there is none for it"
            )));
        }
        // Otherwise there would be a build that is offered to people and has nothing to press.
        for target in action.run.keys() {
            if !actions
                .iter()
                .any(|a| !a.hidden && a.run.contains_key(target))
            {
                return Err(Error::invalid(format!(
                    "all actions for {target} are hidden, one must be for people"
                )));
            }
        }
    }
    Ok(())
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
        actions: _,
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

/// Characters that change how the text around them is shown, or that hide in it: control
/// characters, line ends that don't look like one, those that turn the direction of reading, and
/// those that show nothing. Joiners and variation selectors are not among them, because Persian,
/// Mongolian, Japanese names and emoji are written with them.
pub fn is_deceptive(c: char) -> bool {
    c.is_control()
        || matches!(c,
            // Soft hyphen, grapheme joiner, Arabic letter mark, fillers without a shape.
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180e}' | '\u{3164}' | '\u{ffa0}'
            // Zero width space, left-to-right and right-to-left marks.
            | '\u{200b}' | '\u{200e}' | '\u{200f}'
            // Line ends, embeddings, overrides, isolates, invisible operators.
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            // Byte order mark, annotations, shorthand and musical controls, tags.
            | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e007f}')
}

/// What else can't be seen. It belongs into text in some scripts, but not into a name that people
/// compare.
fn is_unseen(c: char) -> bool {
    matches!(c,
        '\u{180b}'..='\u{180d}' | '\u{180f}' | '\u{200c}' | '\u{200d}' | '\u{2800}'
        | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')
}

fn harmless(c: char) -> char {
    match c {
        '\n' | '\t' => c,
        c if is_deceptive(c) => char::REPLACEMENT_CHARACTER,
        c => c,
    }
}

/// Text that is shown to somebody and may be from another computer. Deceptive characters in it are
/// replaced, but not ends of lines and tabs.
pub fn printable(text: &str) -> String {
    text.chars().map(harmless).collect()
}

/// Arguments as one line in which each can be told from the next, whatever is in it. They can come
/// from another computer.
pub fn arguments(args: &[String]) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_=+:,./@%".contains(c);
    let shown = args.iter().map(|arg| match arg.is_empty() {
        false if arg.chars().all(plain) => arg.clone(),
        // What Rust shows as it is although it can't be seen.
        _ => (format!("{arg:?}").chars())
            .map(|c| match is_deceptive(c) {
                true => c.escape_unicode().to_string(),
                false => c.to_string(),
            })
            .collect(),
    });
    shown.collect::<Vec<_>>().join(" ")
}

/// One word of a command that somebody copies into a shell. Names of branches can have quotes and
/// `$(…)` in them.
pub fn shell_word(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_=+:,./@%".contains(c);
    match !word.is_empty() && word.chars().all(plain) {
        true => word.to_owned(),
        false => format!("'{}'", word.replace('\'', "'\\''")),
    }
}

/// At most `limit` characters of a text, in a form that `check_text` accepts.
pub(crate) fn shortened(text: &str, limit: usize) -> String {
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
    fn arguments_are_told_apart() {
        let args = [
            "--seed=7",
            "",
            "two words",
            "a\"b'c",
            "\u{1b}[2J\n| ok\u{202e}",
            "\u{3164}",
        ];
        let text = arguments(&args.map(str::to_owned));
        assert_eq!(
            text,
            r#"--seed=7 "" "two words" "a\"b'c" "\u{1b}[2J\n| ok\u{202e}" "\u{3164}""#
        );
        assert_eq!(printable(&text), text);
    }

    #[test]
    fn a_word_stays_one_in_a_shell() {
        for word in [
            "main",
            "a b",
            "",
            "it's",
            "$(touch x)",
            "`x`",
            "a;b",
            "é",
            "\"",
            "\\",
        ] {
            let command = format!("printf %s {}", shell_word(word));
            let shell = std::process::Command::new("sh")
                .args(["-c", &command])
                .output();
            assert_eq!(String::from_utf8(shell.unwrap().stdout).unwrap(), word);
        }
        assert_eq!(shell_word("feature/caves-2"), "feature/caves-2");
    }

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
    fn a_plain_path_is_written_in_one_way() {
        let long = "a".repeat(LONGEST_PATH);
        for good in [
            "art/raw",
            ".github",
            "..a/b..",
            "\u{645}\u{6cc}\u{200c}\u{62e}",
            &long,
        ] {
            good.parse::<PlainPath>().unwrap();
        }
        let longer = format!("{long}a");
        // It counts bytes, as every system does.
        let wide = "\u{e9}".repeat(LONGEST_PATH / 2);
        wide.parse::<PlainPath>().unwrap();
        assert!(format!("{wide}a").parse::<PlainPath>().is_err());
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
            &longer,
        ] {
            assert!(bad.parse::<PlainPath>().is_err(), "{bad:?}");
        }
        for (written, plain) in [("art/raw/", "art/raw"), ("a//b", "a/b"), ("a/./b", "a/b")] {
            let written: RelativePath = written.parse().unwrap();
            assert_eq!(PlainPath::try_from(&written).unwrap().as_str(), plain);
        }
    }

    #[test]
    fn a_branch_name_is_one_that_git_takes() {
        let long = "a".repeat(LONGEST_BRANCH);
        for good in [
            "main",
            "feature/caves",
            "a.b/c-d_e",
            "x@y",
            "@x",
            "ramp",
            "rampes/1",
            "caf\u{e9}/\u{5cf6}",
            "it's;$(x)",
            &long,
        ] {
            assert_eq!(good.parse::<BranchName>().unwrap().as_str(), good);
        }
        let longer = format!("{long}a");
        for bad in [
            "",
            "/",
            "/a",
            "a/",
            "a//b",
            "-a",
            "--upload-pack=x",
            ".a",
            "a/.b",
            "a.",
            "a..b",
            "a/../b",
            "a.lock",
            "a.lock/b",
            "a b",
            "a~1",
            "a^",
            "a:b",
            "a?",
            "a*",
            "a[b",
            "a\\b",
            "a@{1}",
            "@",
            "HEAD",
            "a\nb",
            "a\0b",
            "a\u{7f}",
            "a\u{202e}b",
            "a\u{200b}b",
            "a\u{200d}b",
            "a\u{a0}b",
            "rampe",
            "rampe/look/1",
            &longer,
        ] {
            assert!(bad.parse::<BranchName>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_commit_is_a_whole_hash() {
        assert!(is_commit(&"0a".repeat(20)));
        for bad in [
            "",
            "HEAD",
            "--all",
            "0a0a",
            &"0A".repeat(20),
            &"0g".repeat(20),
        ] {
            assert!(!is_commit(bad), "{bad}");
        }
    }

    #[test]
    fn the_current_platform_is_known() {
        Target::current().as_str().parse::<Target>().unwrap();
    }

    #[test]
    fn a_newer_record_asks_for_an_update() {
        for format in [0, 5] {
            let record = format!(r#"{{"format":{format},"surprise":true}}"#);
            let error = ReleaseRecord::parse(record.as_bytes()).unwrap_err();
            assert!(error.message.contains("update Rampe"), "{error}");
        }
    }
}
