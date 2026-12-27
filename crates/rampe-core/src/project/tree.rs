//! One worktree: what is written down about it, how it is, and changing its files as a whole.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::error::{At, Error, Kind, Result};
use crate::files as disk;

use super::files::{Placed, Placing};
use super::git::{Call, Patience, text};
use super::names::{Side, directory};
use super::{Closed, Held, Project, Projects, Refs, gone, there};

const RECORD: &str = "tree.json";

/// Most names of files in a message.
const MOST_NAMED: usize = 5;

/// Most of what git ignores that is named when it goes.
const MOST_IGNORED: usize = 50;

/// `tree.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Record {
    pub branch: String,
    /// Real, without a link in it.
    pub dir: PathBuf,
    /// The number of the side branch that it was made with. Later, git knows it.
    pub number: u32,
    /// Where the branch was each time that the worktree got it. So these commits are not the
    /// person's, also after somebody has rewritten the branch and it doesn't have them any more.
    pub bases: Vec<String>,
    /// Set before the files of the worktree are changed, and removed after that.
    #[serde(default)]
    pub moving: Option<Moving>,
    /// Everything in it was sent, and it is being removed.
    #[serde(default)]
    pub closing: bool,
    /// What came from a release, by where it is in the worktree.
    #[serde(default)]
    pub placed: BTreeMap<String, Placed>,
    #[serde(default)]
    pub placing: Option<Placing>,
}

/// From one commit to another, in a worktree that had no changes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Moving {
    /// None if it is new and empty.
    pub from: Option<String>,
    pub to: String,
    /// Which side branch it is on after that.
    pub number: u32,
    /// Where the branch is that this is about.
    pub base: String,
    /// Whether that side branch is a new one.
    pub again: bool,
}

impl Record {
    pub fn read(home: &Path) -> Result<Option<Self>> {
        let path = home.join(RECORD);
        let bytes = match disk::read_small(&path, 16 * 1024 * 1024) {
            Err(_) if !disk::is_there(&path)? => return Ok(None),
            other => other?,
        };
        let record = serde_json::from_slice(&bytes);
        record
            .map(Some)
            .map_err(|e| Error::new(Kind::Io, format!("{}: {e}", path.display())))
    }

    pub fn write(&self, home: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| Error::new(Kind::Io, format!("can't write {RECORD}: {e}")))?;
        disk::replace(&home.join(RECORD), &bytes)
    }

    /// The commits that are not the person's.
    fn given(&self) -> impl Iterator<Item = &str> {
        let moving = self.moving.iter().map(|moving| &moving.base);
        self.bases.iter().chain(moving).map(String::as_str)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeKind {
    Added,
    Changed,
    Removed,
}

/// A file that is not as it was in the last commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Change {
    pub path: String,
    pub kind: ChangeKind,
}

/// How a worktree is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Worktree {
    pub project: crate::model::Id,
    pub branch: String,
    pub dir: PathBuf,
    /// The name of its side branch, here and at the remote.
    pub side: Option<String>,
    pub commit: Option<String>,
    /// Whether the program that it was opened with still runs.
    pub running: bool,
    /// Files that were changed and not sent.
    pub changed: Vec<Change>,
    /// Commits here that the branch doesn't have and that didn't come from it.
    pub own: usize,
    /// Those of them that were never sent.
    pub unsent: usize,
    /// Commits of the branch that aren't here.
    pub new: usize,
    /// The branch doesn't go on from where it was when it came here.
    pub rewritten: bool,
    /// The remote doesn't have the branch any more.
    pub gone: bool,
    /// What came from releases.
    pub files: BTreeMap<String, Placed>,
    /// What the program printed that it was opened with last.
    pub log: Option<PathBuf>,
    /// Why Rampe can't do anything with it as it is.
    pub trouble: Option<String>,
}

impl Worktree {
    /// Whether there is something to send.
    pub fn has_unsent(&self) -> bool {
        !self.changed.is_empty() || self.unsent > 0
    }
}

/// What git says about the files of a worktree.
#[derive(Debug, Default, PartialEq)]
pub(super) struct State {
    pub commit: Option<String>,
    /// The branch it is on.
    pub head: Option<String>,
    pub changed: Vec<(PathBuf, ChangeKind)>,
    /// Repositories in the worktree. Git would send only that they are there.
    pub nested: Vec<PathBuf>,
    /// Both sides of a merge that somebody has to finish.
    pub unmerged: Vec<PathBuf>,
}

/// Reads `git status --porcelain=v2 --branch -z --no-renames`.
fn parse_status(out: &[u8]) -> Result<State> {
    let strange = || {
        Error::new(
            Kind::Io,
            "git lists changes in a way that this Rampe doesn't know",
        )
    };
    let path = |bytes: &[u8]| PathBuf::from(OsStr::from_bytes(bytes));
    let mut state = State::default();
    for entry in out.split(|b| *b == 0).filter(|entry| !entry.is_empty()) {
        let (kind, rest) = entry.split_at(entry.len().min(2));
        match kind {
            b"# " => {
                let line = String::from_utf8_lossy(rest);
                if let Some(commit) = line.strip_prefix("branch.oid ") {
                    state.commit = super::is_commit(commit).then(|| commit.to_owned());
                } else if let Some(head) = line.strip_prefix("branch.head ") {
                    state.head = (head != "(detached)").then(|| head.to_owned());
                }
            }
            b"? " => match rest.strip_suffix(b"/") {
                Some(dir) => state.nested.push(path(dir)),
                None => state.changed.push((path(rest), ChangeKind::Added)),
            },
            b"1 " => {
                // `XY sub mH mI mW hH hI path`
                let parts: Vec<_> = rest.splitn(8, |b| *b == b' ').collect();
                let [state_of, _, _, _, now, _, _, name] = parts[..] else {
                    return Err(strange());
                };
                let kind = match (state_of.first(), now) {
                    (_, b"000000") => ChangeKind::Removed,
                    (Some(b'A'), _) => ChangeKind::Added,
                    _ => ChangeKind::Changed,
                };
                state.changed.push((path(name), kind));
            }
            b"u " => {
                let name = rest.splitn(10, |b| *b == b' ').nth(9);
                state.unmerged.push(path(name.ok_or_else(strange)?));
            }
            _ => return Err(strange()),
        }
    }
    Ok(state)
}

pub(super) fn state(call: &Call<'_>) -> Result<State> {
    let args = ["status", "--porcelain=v2", "--branch", "-z", "--no-renames"];
    let args = args
        .into_iter()
        .chain(["--untracked-files=all", "--ignore-submodules=none"]);
    parse_status(&call.run(args)?.or(Kind::Io, "look for changes")?)
}

pub(super) fn shown(path: &Path) -> String {
    crate::archive::shown(path)
}

/// Some names for a message.
pub(super) fn some_of(paths: impl IntoIterator<Item = String>) -> String {
    let names: Vec<_> = paths.into_iter().collect();
    let more = match names.len().saturating_sub(MOST_NAMED) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!("{}{more}", names[..names.len().min(MOST_NAMED)].join(", "))
}

/// Whether the directory is still the worktree that Rampe made. If somebody has removed its `.git`,
/// git would look further up and find a repository that is about something else. `Err` says what is
/// wrong, for a person.
fn check_place(dir: &Path, repository: &Path) -> std::result::Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("{} isn't there any more", dir.display()));
    }
    let said = disk::read_small(&dir.join(".git"), 64 * 1024).ok();
    let said = said.and_then(|said| String::from_utf8(said).ok());
    let admin = said
        .as_deref()
        .and_then(|said| said.strip_prefix("gitdir: "));
    let admin = admin.and_then(|admin| fs::canonicalize(dir.join(admin.trim_end())).ok());
    let all = fs::canonicalize(repository.join("worktrees")).ok();
    match admin.as_deref().and_then(Path::parent) {
        Some(parent) if Some(parent) == all.as_deref() => Ok(()),
        _ => Err(format!(
            "{} is no worktree of this project any more, its `.git` is gone or about something else",
            dir.display()
        )),
    }
}

/// What has to be counted again only when one of these changes.
#[derive(Clone, PartialEq)]
pub(super) struct Counted {
    about: Vec<Option<String>>,
    own: usize,
    unsent: usize,
    new: usize,
    rewritten: bool,
}

fn count(call: &Call<'_>, from: &str, without: &[&str]) -> Result<usize> {
    let mut args = vec!["rev-list", "--count", "--ignore-missing", from, "--not"];
    args.extend(without);
    let out = call.run(args)?.or(Kind::Io, "compare commits")?;
    let count = text(&out).parse();
    count.map_err(|_| Error::new(Kind::Io, "git counts in a way that this Rampe doesn't know"))
}

fn is_ancestor(call: &Call<'_>, one: &str, of: &str) -> Result<bool> {
    // Something else than 1 means that one of them isn't here.
    Ok(call.run(["merge-base", "--is-ancestor", one, of])?.code() == Some(0))
}

/// How a worktree is, without a lock. `counted` is from the last time, if there was one.
pub(super) fn look(
    projects: &Projects,
    project: &Project,
    record: &Record,
    refs: &Refs,
    counted: &mut Option<Counted>,
    patience: Patience<'_>,
) -> Result<Worktree> {
    let home = projects.tree_home(&project.name, &record.branch);
    let repository = projects.repository(&project.name);
    let tip = refs.remote.get(&record.branch);
    let log = home.join(super::open::LOG);
    let mut tree = Worktree {
        project: project.name.clone(),
        branch: record.branch.clone(),
        dir: record.dir.clone(),
        side: None,
        commit: None,
        running: disk::is_locked(&home.join(super::open::RUNNING))?,
        changed: Vec::new(),
        own: 0,
        unsent: 0,
        new: 0,
        rewritten: false,
        gone: tip.is_none(),
        files: record.placed.clone(),
        log: log.exists().then_some(log),
        trouble: None,
    };
    if let Err(trouble) = check_place(&record.dir, &repository) {
        tree.trouble = Some(trouble);
        return Ok(tree);
    }
    let call = projects.git.nowhere(patience).in_tree(&record.dir);
    let state = state(&call)?;
    tree.trouble = record.trouble().or_else(|| state.trouble(&record.branch));
    tree.side = (state.head.clone()).filter(|head| Side::parse(head, &record.branch).is_some());
    tree.commit = state.commit.clone();
    let nested = state.nested.iter().map(|path| (path, ChangeKind::Added));
    let changed = state.changed.iter().map(|(path, kind)| (path, *kind));
    tree.changed = changed
        .chain(nested)
        .map(|(path, kind)| Change {
            path: path.to_string_lossy().into_owned(),
            kind,
        })
        .collect();
    if let Some(head) = &state.commit {
        let mut about = vec![Some(head.clone()), tip.cloned()];
        let sent = refs.sent_of(&record.branch);
        about.extend(
            sent.chain(record.given())
                .map(|commit| Some(commit.to_owned())),
        );
        let now = match counted.take().filter(|counted| counted.about == about) {
            Some(counted) => counted,
            None => {
                let mut given: Vec<&str> = record.given().collect();
                given.extend(tip.map(String::as_str));
                let own = count(&call, head, &given)?;
                given.extend(refs.sent_of(&record.branch));
                Counted {
                    own,
                    unsent: if own == 0 {
                        0
                    } else {
                        count(&call, head, &given)?
                    },
                    new: tip.map_or(Ok(0), |tip| count(&call, tip, &[head]))?,
                    rewritten: is_rewritten(&call, record, tip.map(String::as_str))?,
                    about,
                }
            }
        };
        (tree.own, tree.unsent) = (now.own, now.unsent);
        (tree.new, tree.rewritten) = (now.new, now.rewritten);
        *counted = Some(now);
    }
    Ok(tree)
}

/// Whether the branch has left out what the worktree got from it last.
fn is_rewritten(call: &Call<'_>, record: &Record, tip: Option<&str>) -> Result<bool> {
    match (record.bases.last(), tip) {
        (Some(base), Some(tip)) if base != tip => Ok(!is_ancestor(call, base, tip)?),
        _ => Ok(false),
    }
}

impl Record {
    fn trouble(&self) -> Option<String> {
        let what = match (&self.moving, self.closing) {
            (Some(_), _) => "getting its files was interrupted, and some can look like changes",
            (_, true) => "closing it was interrupted, and files are missing",
            _ => return None,
        };
        Some(format!("{what}. The next command for it goes on"))
    }
}

impl State {
    /// Why nothing can be done with a worktree that somebody is in the middle of changing with git.
    fn trouble(&self, branch: &str) -> Option<String> {
        if !self.unmerged.is_empty() {
            return Some(format!(
                "a merge in it isn't finished, git has both sides of {}. Finish it or take it back with git",
                some_of(self.unmerged.iter().map(|path| shown(path)))
            ));
        }
        match &self.head {
            None => Some(
                "it is on no branch, so somebody is in the middle of something with git".to_owned(),
            ),
            Some(head) if Side::parse(head, branch).is_none() => Some(format!(
                "it is on `{}`, and Rampe sends only from the branches that start with `rampe/{branch}/`. `git switch` goes back",
                head.escape_debug()
            )),
            Some(_) => None,
        }
    }
}

/// A worktree that is held by whoever changes it.
pub(super) struct Tree<'a> {
    pub projects: &'a Projects,
    pub project: Project,
    pub home: PathBuf,
    pub record: Record,
    pub lock: Held,
    pub repository: PathBuf,
}

impl<'a> Tree<'a> {
    pub fn new(
        projects: &'a Projects,
        project: &Project,
        home: PathBuf,
        record: Record,
        lock: Held,
    ) -> Self {
        Tree {
            projects,
            project: project.clone(),
            home,
            record,
            lock,
            repository: projects.repository(&project.name),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.record.dir
    }

    /// Git in the clone, which is there whatever happened to the directory.
    pub fn repository_call<'b>(&'b self, patience: Patience<'b>) -> Call<'b> {
        let call = self.projects.git.nowhere(patience);
        call.in_repository(&self.repository).holding(&self.lock.0)
    }

    pub fn call<'b>(&'b self, patience: Patience<'b>) -> Call<'b> {
        let call = self.projects.git.nowhere(patience);
        call.in_tree(&self.record.dir).holding(&self.lock.0)
    }

    pub fn save(&self) -> Result<()> {
        self.record.write(&self.home)
    }

    pub fn is_running(&self) -> Result<bool> {
        disk::is_locked(&self.home.join(super::open::RUNNING))
    }

    /// The commits that came from the branch, also if it doesn't have them any more.
    pub fn given(&self) -> impl Iterator<Item = &str> {
        self.record.given()
    }

    pub fn refuse_running(&self) -> Result<()> {
        match self.is_running()? {
            false => Ok(()),
            true => Err(Error::busy(format!(
                "`{}` is still open, close the program first",
                self.record.branch
            ))),
        }
    }

    /// How it is, for whoever holds it. Fails if nothing can be done with it.
    pub fn check(&self, patience: Patience<'_>) -> Result<(State, Side)> {
        check_place(self.dir(), &self.repository).map_err(Error::unavailable)?;
        let state = state(&self.call(patience))?;
        if let Some(trouble) = state.trouble(&self.record.branch) {
            return Err(Error::busy(format!("{}: {trouble}", self.dir().display())));
        }
        let head = state.head.as_deref().unwrap_or_default();
        let side = Side::parse(head, &self.record.branch).ok_or_else(super::busy)?;
        Ok((state, side))
    }

    /// Commits in `from` that are the person's, and those of them that were never sent.
    pub fn own(&self, from: &str, refs: &Refs, patience: Patience<'_>) -> Result<(usize, usize)> {
        let call = self.repository_call(patience);
        let mut known: Vec<&str> = self.record.given().collect();
        known.extend(refs.remote.get(&self.record.branch).map(String::as_str));
        let own = count(&call, from, &known)?;
        if own == 0 {
            return Ok((0, 0));
        }
        known.extend(refs.sent_of(&self.record.branch));
        Ok((own, count(&call, from, &known)?))
    }

    fn is_all_sent(&self, commit: &str, refs: &Refs, patience: Patience<'_>) -> Result<bool> {
        Ok(self.own(commit, refs, patience)?.1 == 0)
    }

    pub fn is_ancestor(&self, one: &str, of: &str, patience: Patience<'_>) -> Result<bool> {
        is_ancestor(&self.repository_call(patience), one, of)
    }

    pub fn is_rewritten(&self, tip: &str, patience: Patience<'_>) -> Result<bool> {
        is_rewritten(&self.repository_call(patience), &self.record, Some(tip))
    }

    // Changing its files

    /// Makes the worktree what `to` says, on the side branch with that number. Whoever calls this
    /// has seen that it has no changes. Git leaves everything as it is if a file is in the way that
    /// it doesn't know, also an ignored one.
    pub fn go(&mut self, to: Moving, patience: Patience<'_>) -> Result<()> {
        let side = Side::new(&self.record.branch, to.number);
        let target = to.to.clone();
        // A new name must not be one that is there.
        let create = if to.again { "-b" } else { "-B" };
        self.record.moving = Some(to);
        self.save()?;
        let args = [
            "checkout",
            "--quiet",
            "--no-track",
            "--no-overwrite-ignore",
            create,
        ];
        let name = side.name();
        let args = args
            .into_iter()
            .chain([name.as_str(), target.as_str(), "--"]);
        let done = self.call(patience).run(args);
        let done = done.and_then(|answer| answer.or(Kind::Busy, "change the files"));
        if let Err(e) = done {
            // It says no before it changes the first file. If it was ended later, the next one who
            // holds the worktree goes on.
            let still = Patience {
                stop: &std::sync::atomic::AtomicBool::new(false),
                ..patience
            };
            let state = state(&self.call(still));
            if state.is_ok_and(|state| state.changed.is_empty() && state.commit != Some(target)) {
                self.record.moving = None;
                self.save()?;
            }
            return Err(e);
        }
        self.arrived()
    }

    fn arrived(&mut self) -> Result<()> {
        if let Some(moving) = self.record.moving.take() {
            self.record.number = moving.number;
            self.got(moving.base);
        }
        self.save()
    }

    /// Notes that the worktree has this commit of the branch.
    fn got(&mut self, base: String) {
        self.record.bases.retain(|known| *known != base);
        self.record.bases.push(base);
    }

    /// Goes on where somebody was interrupted.
    pub fn settle(&mut self, patience: Patience<'_>) -> Result<()> {
        if let Some(placing) = self.record.placing.take() {
            self.settle_file(placing)?;
            self.save()?;
        }
        let Some(moving) = self.record.moving.clone() else {
            return Ok(());
        };
        if check_place(self.dir(), &self.repository).is_err() {
            // There are no files that could be somebody's. Opening makes it anew.
            return Ok(());
        }
        self.wait_for_index(patience)?;
        self.finish_files(&moving, patience)?;
        let reference = Side::new(&self.record.branch, moving.number).reference();
        let call = self.call(patience);
        for args in [
            &["update-ref", &reference, &moving.to][..],
            &["symbolic-ref", "HEAD", &reference],
            // Only what git knows about the files. It is quiet about those that differ.
            &["reset", "--quiet", "--mixed"],
        ] {
            call.run(args)?
                .or(Kind::Io, "go on where it was interrupted")?;
        }
        self.arrived()
    }

    /// A git that was killed leaves its lock on the index. It is dead, or it would still hold ours.
    /// If the lock is new, it can be that of somebody who uses git there now.
    fn wait_for_index(&self, patience: Patience<'_>) -> Result<()> {
        let answer = self
            .call(patience)
            .run(["rev-parse", "--git-path", "index.lock"])?;
        let path = text(&answer.or(Kind::Io, "find its index")?);
        let path = self.dir().join(path);
        for _ in 0..100 {
            let Ok(meta) = fs::metadata(&path) else {
                return Ok(());
            };
            let age = meta
                .modified()
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok());
            if age.is_some_and(|age| age > Duration::from_secs(3)) {
                return gone(fs::remove_file(&path), &path);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(super::busy())
    }

    /// Changes the files that differ between the two commits, if git didn't get to them. They are
    /// still what they were before, or cut off, or missing. Everything else in the worktree is by
    /// somebody who has been there since, and stays.
    fn finish_files(&self, moving: &Moving, patience: Patience<'_>) -> Result<()> {
        let call = self.call(patience);
        let empty;
        let from = match &moving.from {
            Some(from) => from,
            None => {
                // The name of the empty tree depends on the kind of repository.
                let answer = call.ask(["hash-object", "-t", "tree", "--stdin"], Vec::new())?;
                empty = text(&answer.or(Kind::Io, "compare two commits")?);
                &empty
            }
        };
        let args = [
            "diff-tree",
            "-r",
            "-z",
            "--no-renames",
            "--raw",
            "--no-abbrev",
            from,
            &moving.to,
        ];
        let out = call.run(args)?.or(Kind::Io, "compare two commits")?;
        let parts: Vec<&[u8]> = out.split(|b| *b == 0).collect();
        let hashes = self.hashes(&call, parts.iter().skip(1).step_by(2).copied())?;
        let mut take: BTreeSet<&[u8]> = BTreeSet::new();
        for &[about, name] in parts.as_chunks::<2>().0 {
            // `:<mode> <mode> <hash> <hash> <letter>`
            let about = String::from_utf8_lossy(about);
            let about: Vec<_> = about.trim_start_matches(':').split(' ').collect();
            let [_, mode, before, after, _] = about[..] else {
                return Err(Error::new(
                    Kind::Io,
                    "git compares in a way that this Rampe doesn't know",
                ));
            };
            let path = self.dir().join(OsStr::from_bytes(name));
            let Some(now) = hashes.get(name) else {
                // Removed first, and not written yet.
                if mode != "000000" {
                    take.insert(name);
                }
                continue;
            };
            if *now == after {
                continue;
            }
            if mode == "000000" {
                if *now == before {
                    gone(fs::remove_file(&path), &path)?;
                    self.remove_empty_above(&path);
                }
            } else if *now == before || self.is_cut_off(&call, &path, &moving.to, name)? {
                take.insert(name);
            }
        }
        if take.is_empty() {
            return Ok(());
        }
        let list = self.home.join("list");
        let names: Vec<u8> = take
            .into_iter()
            .flat_map(|name| [name, b"\0"].concat())
            .collect();
        disk::write_synced(&list, &names)?;
        let mut from_file = OsString::from("--pathspec-from-file=");
        from_file.push(&list);
        let source = format!("--source={}", moving.to);
        let args = ["restore", "--worktree", &source, "--pathspec-file-nul"].map(OsStr::new);
        let args = args.into_iter().chain([from_file.as_os_str()]);
        let done = call
            .run(args)?
            .or(Kind::Io, "go on where it was interrupted");
        gone(fs::remove_file(&list), &list)?;
        done.map(|_| ())
    }

    /// The hashes that git has for what is in these files, or for where links lead. Nothing for one
    /// that isn't there.
    fn hashes<'n>(
        &self,
        call: &Call<'_>,
        names: impl Iterator<Item = &'n [u8]>,
    ) -> Result<BTreeMap<&'n [u8], String>> {
        let mut hashes = BTreeMap::new();
        let mut list = Vec::new();
        let mut listed = Vec::new();
        for name in names {
            let path = self.dir().join(OsStr::from_bytes(name));
            let Some(meta) = there(fs::symlink_metadata(&path)).at(&path)? else {
                continue;
            };
            if meta.is_symlink() {
                let target = fs::read_link(&path).at(&path)?;
                let target = target.as_os_str().as_bytes().to_vec();
                let answer = call.ask(["hash-object", "--stdin"], target)?;
                hashes.insert(name, text(&answer.or(Kind::Io, "read a link")?));
            } else if meta.is_file() && !name.contains(&b'\n') && !name.starts_with(b"\"") {
                list.extend(name);
                list.push(b'\n');
                listed.push(name);
            } else {
                // A directory, or a name that can't be asked for. It counts as somebody's.
                hashes.insert(name, String::new());
            }
        }
        let answer = call.ask(["hash-object", "--stdin-paths"], list)?;
        let out = text(&answer.or(Kind::Io, "read the files")?);
        hashes.extend(listed.into_iter().zip(out.lines().map(str::to_owned)));
        Ok(hashes)
    }

    /// Whether a file is only the start of what it was going to be.
    fn is_cut_off(&self, call: &Call<'_>, path: &Path, to: &str, name: &[u8]) -> Result<bool> {
        if !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()) {
            return Ok(false);
        }
        let object = [to.as_bytes(), b":", name].concat();
        let args = ["cat-file", "--filters"].map(OsStr::new);
        let answer = call.run(args.into_iter().chain([OsStr::from_bytes(&object)]))?;
        let whole = answer.or(Kind::Io, "read a file")?;
        let mut there = Vec::new();
        let file = fs::File::open(path).at(path)?;
        file.take(whole.len() as u64 + 1)
            .read_to_end(&mut there)
            .at(path)?;
        Ok(whole.starts_with(&there))
    }

    fn remove_empty_above(&self, path: &Path) {
        let above = path.ancestors().skip(1);
        for dir in above.take_while(|dir| *dir != self.dir()) {
            if fs::remove_dir(dir).is_err() {
                return;
            }
        }
    }

    // Making and removing

    /// Notes a worktree for a branch at `tip` that isn't there yet, and holds it.
    pub fn plan(
        projects: &'a Projects,
        project: &Project,
        branch: &str,
        tip: &str,
        refs: &Refs,
        patience: Patience<'_>,
    ) -> Result<Self> {
        let number = Side::next(branch, refs.names())?.number();
        let home = projects.tree_home(&project.name, branch);
        // Held by whoever chooses a name, so that two don't choose the same.
        let _shared = projects.hold(&project.name, &patience)?;
        fs::create_dir_all(&home).at(&home)?;
        let lock = Held::take(&home.join("lock"), &patience)?.ok_or_else(super::busy)?;
        if Record::read(&home)?.is_some() {
            return Err(super::busy());
        }
        fs::create_dir_all(&project.dir).at(&project.dir)?;
        let parent = fs::canonicalize(&project.dir).at(&project.dir)?;
        let mut taken = disk::names(&parent)?;
        for record in projects.records(&project.name)? {
            let name = record
                .dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            taken.extend(name.filter(|_| record.dir.parent() == Some(&parent)));
        }
        let name = directory(branch, taken.iter().map(String::as_str));
        let record = Record {
            branch: branch.to_owned(),
            dir: parent.join(name),
            number,
            bases: vec![tip.to_owned()],
            moving: Some(Moving {
                from: None,
                to: tip.to_owned(),
                number,
                base: tip.to_owned(),
                again: false,
            }),
            closing: false,
            placed: BTreeMap::new(),
            placing: None,
        };
        let tree = Tree::new(projects, project, home, record, lock);
        tree.save()?;
        Ok(tree)
    }

    /// Whether its directory is one that nobody has put anything into: it isn't there, or has only
    /// what git starts with.
    fn is_untouched(&self) -> Result<bool> {
        match fs::read_dir(self.dir()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(e) => Err(e).at(self.dir()),
            Ok(entries) => {
                for entry in entries {
                    if entry.at(self.dir())?.file_name() != ".git" {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        }
    }

    /// Makes the worktree if it isn't there: a new one, one whose making was interrupted, or one
    /// whose directory somebody has removed. The latter comes back as it was sent or committed.
    pub fn make(&mut self, patience: Patience<'_>) -> Result<bool> {
        if check_place(self.dir(), &self.repository).is_ok() {
            return Ok(false);
        }
        if !self.is_untouched()? {
            check_place(self.dir(), &self.repository).map_err(Error::unavailable)?;
        }
        let _shared = self.projects.hold(&self.project.name, &patience)?;
        let repository = self.repository.clone();
        let call = self.projects.git.nowhere(patience);
        let call = call.in_repository(&repository).holding(&self.lock.0);
        // Forgets what git may still know about it. If it knows nothing, it says so.
        let forget = ["worktree", "remove", "--force", "--force", "--"].map(OsStr::new);
        call.run(forget.into_iter().chain([self.record.dir.as_os_str()]))?;
        let dot = self.dir().join(".git");
        gone(fs::remove_file(&dot), &dot)?;
        gone(fs::remove_dir(self.dir()), self.dir())?;
        let refs = super::refs(&call)?;
        let side = Side::new(&self.record.branch, self.record.number);
        let args = ["worktree", "add", "--quiet", "--no-checkout"];
        let name = side.name();
        let (tip, is_new) = match (refs.local.get(&name), self.record.moving.take()) {
            (Some(tip), _) => (tip.clone(), false),
            (None, Some(moving)) => (moving.to, true),
            // Somebody has removed that too. What was sent is in the clone all the same.
            (None, None) => {
                let tip = refs.sent.get(&name).or(self.record.bases.last());
                (tip.cloned().ok_or_else(super::busy)?, true)
            }
        };
        let base = self
            .record
            .bases
            .last()
            .cloned()
            .unwrap_or_else(|| tip.clone());
        self.record.moving = Some(Moving {
            from: None,
            to: tip.clone(),
            number: self.record.number,
            base,
            again: false,
        });
        self.save()?;
        let mut args: Vec<&OsStr> = args.map(OsStr::new).to_vec();
        if is_new {
            args.extend(["--no-track", "-b", &name].map(OsStr::new));
        }
        args.push(self.record.dir.as_os_str());
        args.push(OsStr::new(if is_new { &tip } else { &name }));
        call.run(args)?.or(Kind::Io, "make the worktree")?;
        // Only now the files, which can take long. If that ends early, it can go on.
        let call = self.call(patience);
        let done = call.run(["reset", "--quiet", "--hard"])?;
        done.or(Kind::Io, "write the files of the branch")?;
        self.arrived()?;
        Ok(true)
    }

    /// Fails while there is something in it that was never sent.
    pub fn check_closable(&mut self, patience: Patience<'_>) -> Result<()> {
        self.refuse_running()?;
        let branch = self.record.branch.clone();
        let name = self.project.name.clone();
        let refuse = |what: String| {
            Err(Error::busy(format!(
                "`{branch}` can't be closed, {what}. `rampe project send {name} {branch}` sends it"
            )))
        };
        let refs = self.projects.refs(&self.project.name, patience)?;
        let is_here = check_place(self.dir(), &self.repository).is_ok();
        if !is_here {
            // Somebody has removed the files. Their commits are still in the clone.
            if !self.is_untouched()? {
                check_place(self.dir(), &self.repository).map_err(Error::unavailable)?;
            }
            let name = Side::new(&branch, self.record.number).name();
            let commit = refs.local.get(&name).cloned();
            let own = |commit: String| self.own(&commit, &refs, patience);
            let (_, unsent) = commit.map_or(Ok((0, 0)), own)?;
            return match unsent {
                0 => Ok(()),
                n => refuse(format!(
                    "its files are gone, and {n} commits were never sent"
                )),
            };
        }
        if self.record.closing {
            // It was fine before the first file went. What is missing went with that.
            let state = state(&self.call(patience))?;
            let mut left = state
                .changed
                .iter()
                .filter(|(_, kind)| *kind != ChangeKind::Removed);
            if let Some((path, _)) = left.next() {
                let path = shown(path);
                self.record.closing = false;
                self.save()?;
                return Err(Error::busy(format!(
                    "`{branch}` was being closed when {path} appeared or changed in it. `git restore .` in {} brings back what is missing",
                    self.dir().display()
                )));
            }
            return Ok(());
        }
        self.settle(patience)?;
        let (state, _) = self.check(patience)?;
        let changed = state
            .changed
            .iter()
            .map(|(path, _)| path)
            .chain(&state.nested);
        let changed: Vec<_> = changed.map(|path| shown(path)).collect();
        if !changed.is_empty() {
            return refuse(format!(
                "it has changes that were not sent: {}",
                some_of(changed)
            ));
        }
        let head = state.commit.unwrap_or_default();
        match self.own(&head, &refs, patience)?.1 {
            0 => Ok(()),
            1 => refuse("a commit in it was never sent".to_owned()),
            n => refuse(format!("{n} commits in it were never sent")),
        }
    }

    /// Removes it. Whoever calls this has asked [`check_closable`](Tree::check_closable).
    pub fn close(&mut self, patience: Patience<'_>) -> Result<Closed> {
        let mut ignored = Vec::new();
        // All of it is there, or came from there. Nobody can tell once the record is gone.
        let refs = self.projects.refs(&self.project.name, patience)?;
        for (name, commit) in &refs.local {
            if let Some(side) = Side::parse(name, &self.record.branch)
                && refs.sent.get(name) != Some(commit)
                && self.is_all_sent(commit, &refs, patience)?
            {
                self.note_sent(&side, commit, patience)?;
            }
        }
        let is_here = check_place(self.dir(), &self.repository).is_ok();
        if is_here && !self.record.closing {
            let args = [
                "ls-files",
                "-z",
                "--others",
                "--ignored",
                "--exclude-standard",
            ];
            let args = args
                .into_iter()
                .chain(["--directory", "--no-empty-directory"]);
            let out = self.call(patience).run(args)?;
            let out = out.or(Kind::Io, "list what it ignores")?;
            let names = out.split(|b| *b == 0).filter(|name| !name.is_empty());
            let names = names.map(|name| String::from_utf8_lossy(name).into_owned());
            ignored = names.take(MOST_IGNORED).collect();
        }
        {
            let call = self.projects.git.nowhere(patience);
            let call = call.in_repository(&self.repository).holding(&self.lock.0);
            let mut args = ["worktree", "remove"].map(OsStr::new).to_vec();
            if self.record.closing || !is_here {
                args.push(OsStr::new("--force"));
            } else {
                self.record.closing = true;
                self.save()?;
            }
            args.extend([OsStr::new("--"), self.record.dir.as_os_str()]);
            let done = call.run(args)?;
            let done = done.or(Kind::Busy, "remove the worktree");
            if let Err(e) = done
                && is_here
            {
                // Git looks once more before it starts.
                let state = state(&self.call(patience));
                let is_whole = |(_, kind): &(PathBuf, ChangeKind)| *kind != ChangeKind::Removed;
                if state.is_ok_and(|state| state.changed.iter().all(is_whole)) {
                    self.record.closing = false;
                    self.save()?;
                }
                return Err(e);
            }
        }
        for name in [RECORD, super::open::LOG, super::open::LOG_BEFORE] {
            let path = self.home.join(name);
            gone(fs::remove_file(&path), &path)?;
        }
        Ok(Closed {
            branch: self.record.branch.clone(),
            dir: self.record.dir.clone(),
            ignored,
        })
    }
}

/// The time that a file was changed last and its size, to see whether somebody is still at it.
pub(super) fn trace(path: &Path) -> Option<(Timestamp, u64)> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some((disk::modified(&meta)?, meta.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_git_says_about_changes_is_read() {
        let id = "0123456789".repeat(4);
        let entry = |xy: &str, now: &str, name: &str| {
            format!("1 {xy} N... 100644 100644 {now} {id} {id} {name}\0")
        };
        let out = [
            format!("# branch.oid {id}\0# branch.head rampe/a/1\0"),
            entry(".M", "100644", "a b"),
            entry("A.", "100644", "new\nline"),
            entry(".D", "000000", "gone"),
            format!("u UU N... 100644 100644 100644 100644 {id} {id} {id} both of\0"),
            "? other\0? nested/\0".to_owned(),
        ];
        let state = parse_status(out.concat().as_bytes()).unwrap();
        assert_eq!(state.commit.as_deref(), Some(id.as_str()));
        assert_eq!(state.head.as_deref(), Some("rampe/a/1"));
        let changed = [
            ("a b", ChangeKind::Changed),
            ("new\nline", ChangeKind::Added),
            ("gone", ChangeKind::Removed),
            ("other", ChangeKind::Added),
        ];
        assert_eq!(
            state.changed,
            changed.map(|(path, kind)| (path.into(), kind))
        );
        assert_eq!(state.nested, [PathBuf::from("nested")]);
        assert_eq!(state.unmerged, [PathBuf::from("both of")]);
        assert!(state.trouble("a").unwrap().contains("both of"));

        let detached = parse_status(b"# branch.oid (initial)\0# branch.head (detached)\0").unwrap();
        assert_eq!((detached.commit, detached.head), (None, None));
        for strange in ["1 .M x\0", "x\0", "3 a\0", "u UU\0"] {
            assert!(parse_status(strange.as_bytes()).is_err(), "{strange}");
        }
    }
}
