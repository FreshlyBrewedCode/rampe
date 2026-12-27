//! One worktree: what is written down about it, how it is, making it and removing it.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::error::{At, Error, Kind, Result};
use crate::files as disk;

use super::files::{Placed, Placing};
use super::git::{Call, Patience, text};
use super::names::{Side, directory};
use super::{Closed, Held, Project, Projects, Refs, gone};

const RECORD: &str = "tree.json";

/// Most names of files in a message.
const MOST_NAMED: usize = 5;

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
    // On a disk that can't tell upper from lower case, git says nothing about a file whose name a
    // person has changed only in that. This way it takes it for a new one.
    let args = ["-c", "core.ignoreCase=false"].into_iter().chain(args);
    let mut state = parse_status(&call.run(args)?.or(Kind::Io, "look for changes")?)?;
    sort_out_renamed(call, &mut state)?;
    Ok(state)
}

/// Finds the new files that are old ones under a name in another case, if this disk can't tell
/// those apart. The old name counts as removed then. If only the name of a directory differs, that
/// is no change: git itself leaves a directory as it is called when a branch renames it.
fn sort_out_renamed(call: &Call<'_>, state: &mut State) -> Result<()> {
    let Some(dir) = call.dir() else {
        return Ok(());
    };
    let is_new = |(_, kind): &&(PathBuf, ChangeKind)| *kind == ChangeKind::Added;
    let which = |path: &Path| {
        let meta = fs::symlink_metadata(dir.join(path)).ok()?;
        Some((meta.dev(), meta.ino()))
    };
    let in_other_case = |path: &Path| {
        let name = path.to_str()?;
        let turned = |c: char| match c.is_lowercase() {
            true => c.to_uppercase().next().unwrap_or(c),
            false => c.to_lowercase().next().unwrap_or(c),
        };
        let other: String = name.chars().map(turned).collect();
        (other != name).then(|| PathBuf::from(other))
    };
    let new = state.changed.iter().filter(is_new).map(|(path, _)| path);
    let mut new = new.filter_map(|path| Some((path, in_other_case(path)?)));
    let Some(true) = new
        .next()
        .map(|(path, other)| which(path).is_some() && which(path) == which(&other))
    else {
        return Ok(());
    };
    let listed = call
        .run(["ls-files", "-z"])?
        .or(Kind::Io, "list the files")?;
    let listed = String::from_utf8_lossy(&listed).into_owned();
    let known: BTreeMap<String, &str> = listed
        .split('\0')
        .map(|name| (name.to_lowercase(), name))
        .collect();
    let mut removed = Vec::new();
    state.changed.retain(|(path, kind)| {
        let name = path.to_string_lossy();
        let old = known.get(&name.to_lowercase()).filter(|old| **old != name);
        let Some(old) = old.filter(|_| *kind == ChangeKind::Added) else {
            return true;
        };
        let old = Path::new(old);
        let is_file = old.file_name() != path.file_name();
        if is_file {
            removed.push(old.to_owned());
        }
        is_file
    });
    // It can also be changed, and then it is one of the changed files already.
    state.changed.retain(|(path, _)| !removed.contains(path));
    let removed = removed.into_iter();
    state
        .changed
        .extend(removed.map(|path| (path, ChangeKind::Removed)));
    Ok(())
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

/// Where the clone has what it knows about the worktree in this directory, if it is one of its own.
fn admin_of(dir: &Path, repository: &Path) -> Option<PathBuf> {
    let said = disk::read_small(&dir.join(".git"), 64 * 1024).ok()?;
    let said = String::from_utf8(said).ok()?;
    let admin = said.strip_prefix("gitdir: ")?.trim_end();
    let admin = fs::canonicalize(dir.join(admin)).ok()?;
    let all = fs::canonicalize(repository.join("worktrees")).ok()?;
    (admin.parent() == Some(&all)).then_some(admin)
}

/// Where a worktree is now, if somebody has given its directory another name.
fn moved_to(dir: &Path, repository: &Path, branch: &str) -> Option<PathBuf> {
    if dir.exists() {
        return None;
    }
    let others = fs::read_dir(dir.parent()?).ok()?;
    others.flatten().map(|entry| entry.path()).find(|other| {
        let Some(admin) = admin_of(other, repository) else {
            return false;
        };
        let read = |name: &str| fs::read_to_string(admin.join(name)).unwrap_or_default();
        // Git writes down the new place some day. A side branch can be only in one worktree.
        let (place, head) = (read("gitdir"), read("HEAD"));
        let head = head.trim_end().strip_prefix("ref: refs/heads/");
        head.is_some_and(|head| Side::parse(head, branch).is_some())
            || Path::new(place.trim_end()) == dir.join(".git")
    })
}

fn moved(dir: &Path, now: &Path) -> String {
    format!(
        "the folder {} has another name now, {}. Give it back the one that it had",
        dir.display(),
        now.display()
    )
}

/// Whether the directory is still the worktree that Rampe made. If somebody has removed its `.git`,
/// git would look further up and find a repository that is about something else. `Err` says what is
/// wrong, for a person.
pub(super) fn check_place(dir: &Path, repository: &Path) -> std::result::Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("{} isn't there any more", dir.display()));
    }
    match admin_of(dir, repository) {
        Some(_) => Ok(()),
        None => Err(format!(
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
        let now = moved_to(&record.dir, &repository, &record.branch);
        tree.trouble = Some(now.map_or(trouble, |now| moved(&record.dir, &now)));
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
            (_, true) => "closing it was interrupted, and files can be missing",
            _ => return None,
        };
        Some(format!("{what}. The next command for it sees to that"))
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

    /// Lets git write down which files it has read. It takes its lock on the index only if nobody
    /// has it, and only for the end of that.
    pub fn refresh(&self, patience: Patience<'_>) -> Result<()> {
        let call = self.call(patience).refreshing();
        let args = ["status", "--porcelain", "--untracked-files=no"];
        call.run(args).map(|_| ())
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

    /// Git's part of a renamed worktree is still in the clone and has only room for one, so a new
    /// one in the old place would share it.
    fn refuse_moved(&self) -> Result<()> {
        match moved_to(self.dir(), &self.repository, &self.record.branch) {
            None => Ok(()),
            Some(now) => Err(Error::unavailable(moved(self.dir(), &now))),
        }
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
        self.refuse_moved()?;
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
        self.record.closing = false;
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
        self.look_again(&done, patience)?;
        Ok(true)
    }

    /// Fails while there is something in it that was never sent, or that git wouldn't remove.
    pub fn check_closable(&mut self, patience: Patience<'_>) -> Result<()> {
        self.refuse_running()?;
        self.refuse_moved()?;
        let branch = self.record.branch.clone();
        let name = self.project.name.clone();
        let refuse = |what: String| {
            Err(Error::busy(format!(
                "`{branch}` can't be closed, {what}. `rampe project send {name} {branch}` sends it"
            )))
        };
        let refs = self.projects.refs(&self.project.name, patience)?;
        if check_place(self.dir(), &self.repository).is_err() {
            // Somebody has removed the files. Their commits are still in the clone.
            if !self.is_untouched()? {
                let what = check_place(self.dir(), &self.repository);
                let more = match self.record.closing {
                    true => {
                        ". Closing it was interrupted, and what is left there can be removed by hand"
                    }
                    false => "",
                };
                return what.map_err(|e| Error::unavailable(e + more));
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
            0 => {}
            1 => return refuse("a commit in it was never sent".to_owned()),
            n => return refuse(format!("{n} commits in it were never sent")),
        }
        self.refuse_repositories(patience)
    }

    /// What is in a repository inside of this one, nobody has sent, and git would name only the
    /// directory. Git itself removes no worktree with submodules.
    fn refuse_repositories(&self, patience: Patience<'_>) -> Result<()> {
        let branch = &self.record.branch;
        let mut found = Vec::new();
        for name in self.ignored(patience)? {
            find_repositories(&self.dir().join(name), &mut found).at(self.dir())?;
        }
        if !found.is_empty() {
            let names = found.iter().map(|dir| shown(self.inside(dir)));
            return Err(Error::busy(format!(
                "`{branch}` can't be closed, there are repositories in it that git ignores, and they would be removed with all that is in them: {}. Move them somewhere else first",
                some_of(names)
            )));
        }
        let listed = self.call(patience).run(["ls-files", "-z", "--stage"])?;
        let listed = listed.or(Kind::Io, "list its files")?;
        let modules = listed.split(|b| *b == 0);
        let modules = modules.filter(|line| line.starts_with(b"160000 "));
        let modules = modules.filter_map(|line| line.splitn(2, |b| *b == b'\t').nth(1));
        let modules = modules.map(|name| Path::new(OsStr::from_bytes(name)));
        let modules: Vec<_> = modules
            .filter(|name| self.dir().join(name).join(".git").exists())
            .map(shown)
            .collect();
        let admin = admin_of(self.dir(), &self.repository);
        if modules.is_empty() && !admin.is_some_and(|admin| admin.join("modules").exists()) {
            return Ok(());
        }
        let modules = match modules.is_empty() {
            true => "submodules".to_owned(),
            false => format!("submodules ({})", some_of(modules)),
        };
        Err(Error::busy(format!(
            "`{branch}` can't be closed, somebody has set up {modules} in it, and Rampe doesn't look into those. Save what you changed there, remove the folder {} yourself, and close it again",
            self.dir().display()
        )))
    }

    fn inside<'p>(&self, path: &'p Path) -> &'p Path {
        path.strip_prefix(self.dir()).unwrap_or(path)
    }

    /// What git ignores in it. A directory with nothing else in it is one name.
    fn ignored(&self, patience: Patience<'_>) -> Result<Vec<PathBuf>> {
        let args = ["ls-files", "-z", "--others", "--ignored"];
        let args = args.into_iter().chain(["--exclude-standard"]);
        let args = args.chain(["--directory", "--no-empty-directory"]);
        let out = self.call(patience).run(args)?;
        let out = out.or(Kind::Io, "list what it ignores")?;
        let names = out.split(|b| *b == 0).filter(|name| !name.is_empty());
        Ok(names
            .map(|name| PathBuf::from(OsStr::from_bytes(name)))
            .collect())
    }

    /// Removes it. Whoever calls this has asked [`check_closable`](Tree::check_closable).
    pub fn close(&mut self, patience: Patience<'_>) -> Result<Closed> {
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
        let mut ignored = Vec::new();
        let mut args = ["worktree", "remove"].map(OsStr::new).to_vec();
        if is_here {
            let names = self.ignored(patience)?;
            ignored = names
                .iter()
                .map(|name| name.to_string_lossy().into_owned())
                .collect();
            self.record.closing = true;
            self.save()?;
        } else {
            args.push(OsStr::new("--force"));
        }
        args.extend([OsStr::new("--"), self.record.dir.as_os_str()]);
        let call = self.repository_call(patience);
        let done = call.run(args)?;
        if is_here {
            // Without force, git looks once more before it starts.
            done.or(Kind::Busy, "remove the worktree")?;
            if self.dir().exists() {
                return Err(Error::busy(format!(
                    "{} is still there, although git has removed it. Something new must be in it",
                    self.dir().display()
                )));
            }
        }
        for name in [RECORD, super::open::LOG, super::open::LOG_BEFORE] {
            let path = self.home.join(name);
            gone(fs::remove_file(&path), &path)?;
        }
        Ok(Closed {
            branch: self.record.branch.clone(),
            dir: self.record.dir.clone(),
            was_there: is_here,
            ignored,
        })
    }
}

/// The directories that git takes for a repository, in `path` or below it.
fn find_repositories(path: &Path, found: &mut Vec<PathBuf>) -> io::Result<()> {
    let is_dir = |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    if !is_dir(path) {
        return Ok(());
    }
    let has = |name: &str| path.join(name).exists();
    if has(".git") || (has("HEAD") && is_dir(&path.join("objects")) && is_dir(&path.join("refs"))) {
        found.push(path.to_owned());
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            find_repositories(&entry.path(), found)?;
        }
    }
    Ok(())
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
