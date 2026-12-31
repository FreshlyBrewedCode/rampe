//! Projects: git repositories that a person has added, to open their branches in an editor and to
//! send changes back. `docs/adr/0003-projects-are-git-checkouts.md` has the decisions.
//!
//! A project is in `projects/<name>` of the store: `project.toml`, the clone in `repository`, and
//! in `trees/<id>` what Rampe knows about the worktree of one branch. The worktrees are elsewhere,
//! in a directory of the person's. Nothing here is a release, and nothing of it is signed.
//!
//! What keeps a person's work:
//!
//! - Everything is committed before anything else is put in its place, and a commit stays in the
//!   clone until the project is removed.
//! - Before Rampe changes files in a worktree it writes down from where to where, and what was in
//!   each. The new ones trade places with the old ones, and each old one is looked at once more
//!   before it goes. If that is interrupted, the next command goes on.
//! - What somebody saves meanwhile is merged, or goes next to the worktree under its name.
//! - Whoever works on a worktree holds its `lock`. The program that it was opened with holds
//!   `running`.

mod address;
mod aside;
mod closing;
mod draft;
mod files;
mod get;
mod git;
mod moving;
mod names;
mod news;
mod open;
mod release;
mod send;
mod swap;
mod tree;
mod undone;
mod watch;

use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{At, Error, Kind, Result};
use crate::files as disk;
use crate::login::SearchPath;
use crate::model::{Id, is_commit};
use crate::store::{ReleaseRef, Store};

pub use address::Address;
pub use aside::{Aside, BroughtBack, KEPT_FOR, SentAside, SettingAside, aside_text};
pub use closing::{Agreed, Closed, OnlyHere, described, going_text};
pub use files::{Fit, Placed};
pub use get::{Again, Getting, Got, Gotten};
pub use git::Patience;
pub use news::NewCommit;
pub use open::{HowToOpen, Offered, Opened, Opening};
pub use release::{OpenedRelease, Standing, Whereabouts};
pub use send::{LARGE, Sending, Sent};
pub use tree::{Change, ChangeKind, Worktree, kept_text};
pub use watch::{Pace, Seen, Watched, Watcher};

use git::{Call, Git, text};
use names::Side;
pub(crate) use names::is_side;
use release::Known;
pub(crate) use tree::some_of;
use tree::{Record, Tree};

const REMOTE: &str = "refs/remotes/origin/";
const HEADS: &str = "refs/heads/";

/// What of each side branch was sent, by its name. No other program looks there.
const SENT: &str = "refs/rampe/sent/";

/// What was set aside, by its id. It is in the clone alone, and this is all that keeps it there.
const ASIDE: &str = "refs/rampe/aside/";

/// What is being brought back, by the directory that has what is known of the worktree.
const CHANGING: &str = "refs/rampe/changing/";

/// How the clone is set up besides where it comes from. Git would tidy up in the background, while
/// somebody works in the same clone, and version 2.54.0 loses commits that way.
const SETTINGS: [(&str, &str); 5] = [
    ("maintenance.auto", "false"),
    ("gc.auto", "0"),
    // By itself git doesn't wait until a new commit is on the disk, and after a crash there are
    // empty files where it was.
    ("core.fsync", "all"),
    // All of a commit at once. One file after the other can take half a minute for a thousand.
    ("core.fsyncMethod", "batch"),
    // A large file in a small fetch is written as it comes, and git says how far it is.
    ("fetch.unpackLimit", "1"),
];

/// Where each branch of the remote goes in the clone. The `+` is about what is known here of
/// somebody else's branch, which they may have rewritten.
const REFSPEC: &str = "+refs/heads/*:refs/remotes/origin/*";

/// `project.toml`.
#[derive(Serialize, Deserialize)]
struct Settings {
    url: Address,
    dir: PathBuf,
    #[serde(default)]
    auto: bool,
}

/// A repository that somebody added.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Project {
    pub name: Id,
    pub url: Address,
    /// Where its worktrees are.
    pub dir: PathBuf,
    /// Whether changes are sent without a press when files have been quiet for a while.
    pub auto: bool,
}

/// A branch at the remote, as it was when somebody last fetched.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Branch {
    pub branch: String,
    pub commit: String,
    pub subject: String,
    pub author: String,
    pub committed: Timestamp,
    /// Whether it has a worktree here.
    pub open: bool,
    /// The newest verified release that names this branch and is on it, or that was made from this
    /// commit.
    pub release: Option<BranchRelease>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BranchRelease {
    #[serde(flatten)]
    pub name: ReleaseRef,
    pub title: String,
}

/// All projects of a store, and the git to look after them with.
pub struct Projects {
    store: Store,
    git: Git,
}

/// A lock that somebody waits for only so long.
struct Held(File);

// For the same reason as that of the store lock.
impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl Held {
    /// `None` if somebody else has it for all of that time.
    fn take(path: &Path, patience: &Patience<'_>) -> Result<Option<Self>> {
        let end = Instant::now() + patience.lock;
        loop {
            let file = disk::lock_file(path)?;
            match file.try_lock() {
                Ok(()) => {
                    let held = Held(file);
                    // The project can have been removed while somebody waited for this file.
                    let now = fs::metadata(path).ok().map(|m| (m.dev(), m.ino()));
                    let own = held.0.metadata().at(path)?;
                    if now == Some((own.dev(), own.ino())) {
                        return Ok(Some(held));
                    }
                }
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(e)) => return Err(e).at(path),
            }
            if Instant::now() >= end || patience.has_stopped() {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

fn busy() -> Error {
    Error::busy("another Rampe is at work there right now, try again in a moment")
}

/// The branches in a clone and what they are at: at the remote without `origin/`, and here.
#[derive(Default)]
struct Refs {
    remote: BTreeMap<String, String>,
    local: BTreeMap<String, String>,
    sent: BTreeMap<String, String>,
    aside: BTreeMap<String, String>,
}

impl Refs {
    /// The names of all of them, for whoever needs a new one.
    fn names(&self) -> impl Iterator<Item = &str> {
        let names = self.remote.keys().chain(self.local.keys());
        names.chain(self.sent.keys()).map(String::as_str)
    }

    /// All that is or was at the remote of the side branches of this branch.
    fn sent_of<'a>(&'a self, branch: &'a str) -> impl Iterator<Item = &'a str> {
        let sides = self.remote.iter().chain(&self.sent);
        let sides = sides.filter(move |(name, _)| Side::parse(name, branch).is_some());
        sides.map(|(_, commit)| commit.as_str())
    }
}

impl Projects {
    /// `path` says where git is, and where the programs that projects are opened with find others.
    pub fn new(store: Store, path: SearchPath) -> Self {
        let git = Git::new(path);
        Projects { store, git }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Whether somebody has added any. Without a git, for whoever would only look for one then.
    pub fn are_there(store: &Store) -> Result<bool> {
        Ok(!disk::names(&store.root().join("projects"))?.is_empty())
    }

    fn home(&self) -> PathBuf {
        self.store.root().join("projects")
    }

    fn home_of(&self, name: &Id) -> PathBuf {
        self.home().join(name.as_str())
    }

    /// The clone that the worktrees of a project share. It has no files of its own.
    pub fn repository(&self, name: &Id) -> PathBuf {
        self.home_of(name).join("repository")
    }

    /// What adding a project means, for the person who decides that.
    pub fn question(url: &Address) -> String {
        format!(
            "This adds the git repository\n\n  {url}\n\nRampe clones it. When you open one of its branches, a program from that branch runs here, as you and without a sandbox. It can read, change and send whatever you can. No signature is checked, so you trust everybody who can push to this repository, now and later.\n\nYour changes go back to it on branches of their own that start with `rampe/`. Rampe uses the git on this computer and what you have set up for it."
        )
    }

    pub fn get(&self, name: &Id) -> Result<Project> {
        let path = self.home_of(name).join("project.toml");
        let bytes = match disk::read_small(&path, 64 * 1024) {
            Err(_) if !path.exists() => {
                return Err(Error::not_found(format!(
                    "there is no project `{name}`, see `rampe project list`"
                )));
            }
            other => other?,
        };
        let settings: Settings = toml::from_str(&String::from_utf8_lossy(&bytes))
            .map_err(|e| Error::invalid(format!("{}: {e}", path.display())))?;
        let Settings { url, dir, auto } = settings;
        Ok(Project {
            name: name.clone(),
            url,
            dir,
            auto,
        })
    }

    /// All that can be read. [`unreadable`](Projects::unreadable) has the others.
    pub fn list(&self) -> Result<Vec<Project>> {
        Ok(self
            .all()?
            .filter_map(|(_, project)| project.ok())
            .collect())
    }

    /// The projects whose settings can't be read, and why.
    pub fn unreadable(&self) -> Result<Vec<(Id, Error)>> {
        let broken = |(name, project): (Id, Result<Project>)| Some((name, project.err()?));
        Ok(self.all()?.filter_map(broken).collect())
    }

    fn all(&self) -> Result<impl Iterator<Item = (Id, Result<Project>)>> {
        let names = disk::names(&self.home())?.into_iter();
        let names = names.filter_map(|name| name.parse::<Id>().ok());
        Ok(names.map(|name| {
            let project = self.get(&name);
            (name, project)
        }))
    }

    /// The branches of a project that have a worktree.
    pub fn open_branches(&self, name: &Id) -> Result<Vec<String>> {
        let records = self.records(name)?.into_iter();
        Ok(records.map(|record| record.branch).collect())
    }

    fn write_settings(project: &Project, path: &Path) -> Result<()> {
        let settings = Settings {
            url: project.url.clone(),
            dir: project.dir.clone(),
            auto: project.auto,
        };
        let text = toml::to_string(&settings)
            .map_err(|e| Error::invalid(format!("this can't be written down: {e}")))?;
        disk::replace(path, text.as_bytes())
    }

    /// `~/Rampe/<name>`.
    fn usual_dir(name: &Id) -> Result<PathBuf> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let home = home.filter(|home| home.is_absolute());
        let home = home.ok_or_else(|| {
            Error::invalid("HOME is not set, say where the worktrees go with --dir DIR")
        })?;
        Ok(home.join("Rampe").join(name.as_str()))
    }

    /// Clones a repository. Whoever calls this has shown [`question`](Projects::question) to a
    /// person who said yes. Opens nothing.
    pub fn add(
        &self,
        url: &Address,
        name: Option<Id>,
        dir: Option<&Path>,
        patience: Patience<'_>,
    ) -> Result<Project> {
        let name = name.map_or_else(|| url.name(), Ok)?;
        let dir = dir.map_or_else(
            || Self::usual_dir(&name),
            |dir| std::path::absolute(dir).at(dir),
        )?;
        let is_text = dir
            .to_str()
            .is_some_and(|dir| !dir.chars().any(char::is_control));
        if !is_text || is_inside(&dir, self.store.root())? {
            return Err(Error::invalid(
                "the worktrees can't be there: use a directory outside of Rampe's own, with a name that is plain text",
            ));
        }
        let project = Project {
            name,
            url: url.clone(),
            dir,
            auto: false,
        };
        let is_free = || match self.home_of(&project.name).exists() {
            true => Err(Error::invalid(format!(
                "there is a project `{}` already, choose another name with --name",
                project.name
            ))),
            false => Ok(()),
        };
        is_free()?;
        // Everything is made in a place that is swept up if this doesn't come to its end.
        let workspace = self.store.workspace(&self.store.lock()?)?;
        let new = workspace.path("project");
        let repository = new.join("repository");
        fs::create_dir_all(new.join("trees")).at(&new)?;
        let anywhere = self.git.nowhere(patience);
        let init = ["init", "--quiet", "--bare", "--"].map(std::ffi::OsStr::new);
        let init = init.into_iter().chain([repository.as_os_str()]);
        anywhere.run(init)?.or(Kind::Io, "make a repository")?;
        let call = self.git.nowhere(patience).in_repository(&repository);
        let of_this = [
            ("remote.origin.url", url.as_str()),
            // For everybody else who uses git in a worktree.
            ("remote.origin.fetch", REFSPEC),
            ("remote.origin.followRemoteHEAD", "never"),
        ];
        for (setting, value) in of_this.into_iter().chain(SETTINGS) {
            let done = call.run(["config", setting, value])?;
            done.or(Kind::Io, "write its configuration")?;
        }
        fetch(&call)?;
        Self::write_settings(&project, &new.join("project.toml"))?;
        disk::sync_many(&new, &disk::tree(&new)?)?;
        let _lock = self.store.lock()?;
        is_free()?;
        fs::create_dir_all(self.home()).at(&self.home())?;
        let home = self.home_of(&project.name);
        fs::rename(&new, &home).at(&home)?;
        disk::sync_dir(&self.home())?;
        Ok(project)
    }

    /// Whether changes are sent without a press.
    pub fn set_auto(&self, name: &Id, auto: bool, patience: Patience<'_>) -> Result<Project> {
        self.get(name)?;
        let _lock = self.hold(name, &patience)?;
        let project = Project {
            auto,
            ..self.get(name)?
        };
        Self::write_settings(&project, &self.home_of(name).join("project.toml"))?;
        Ok(project)
    }

    /// The lock of what all worktrees share: what is known of the remote, and the settings.
    fn hold(&self, name: &Id, patience: &Patience<'_>) -> Result<Held> {
        let path = self.home_of(name).join("lock");
        let held = Held::take(&path, patience);
        // It can go while somebody waits.
        self.get(name)?;
        let held = held?.ok_or_else(busy)?;
        for (setting, value) in self.missing_settings(name) {
            let repository = self.repository(name);
            let call = self.git.nowhere(*patience).in_repository(&repository);
            let done = call.run(["config", setting, value])?;
            done.or(Kind::Io, "write the configuration of the clone")?;
        }
        Ok(held)
    }

    /// What a clone lacks that an earlier Rampe has made.
    fn missing_settings(&self, name: &Id) -> impl Iterator<Item = (&'static str, &'static str)> {
        let config = fs::read_to_string(self.repository(name).join("config")).unwrap_or_default();
        let known = settings_in(&config);
        SETTINGS
            .into_iter()
            .filter(move |(setting, value)| known.get(*setting).is_none_or(|known| known != value))
    }

    /// Asks the remote for its branches. Changes no worktree. Returns the names that this disk
    /// can't keep apart, such as `Look` and `look` on a Mac: what is known here of one of them can
    /// be the other one.
    pub fn fetch(&self, name: &Id, patience: Patience<'_>) -> Result<Vec<String>> {
        self.fetch_within(name, None, patience)
    }

    fn fetch_within(
        &self,
        name: &Id,
        limit: Option<Duration>,
        patience: Patience<'_>,
    ) -> Result<Vec<String>> {
        self.get(name)?;
        let lock = self.hold(name, &patience)?;
        let repository = self.repository(name);
        let call = self.git.nowhere(patience);
        let call = call.in_repository(&repository).holding(&lock.0);
        let call = call.at_most(limit);
        fetch(&call)?;
        let said = fs::read(repository.join("FETCH_HEAD")).unwrap_or_default();
        let known = refs(&call)?.remote;
        let confused = said_branches(&String::from_utf8_lossy(&said))
            .into_iter()
            .filter(|(branch, commit)| known.get(branch) != Some(commit));
        Ok(confused.map(|(branch, _)| branch).collect())
    }

    /// The same for somebody who is about to use what is known of `branch`, and waits no longer
    /// than `limit`.
    fn fetch_for(
        &self,
        name: &Id,
        branch: &str,
        limit: Option<Duration>,
        patience: Patience<'_>,
    ) -> Result<()> {
        match self
            .fetch_within(name, limit, patience)?
            .iter()
            .any(|b| b == branch)
        {
            false => Ok(()),
            true => Err(Error::unavailable(format!(
                "the repository has a branch whose name this disk can't tell from `{branch}`, because they differ only in upper and lower case or in how a letter is written. One of the two needs another name"
            ))),
        }
    }

    /// When the remote was asked last, by whoever did that.
    pub fn fetched(&self, name: &Id) -> Option<Timestamp> {
        let meta = fs::metadata(self.repository(name).join("FETCH_HEAD")).ok()?;
        disk::modified(&meta)
    }

    fn refs(&self, name: &Id, patience: Patience<'_>) -> Result<Refs> {
        let repository = self.repository(name);
        refs(&self.git.nowhere(patience).in_repository(&repository))
    }

    /// The branches that people work on, those with the newest commits first. As they were when
    /// somebody last fetched.
    pub fn branches(&self, name: &Id, patience: Patience<'_>) -> Result<Vec<Branch>> {
        self.get(name)?;
        let repository = self.repository(name);
        let call = self.git.nowhere(patience).in_repository(&repository);
        let format = "--format=%(refname)%00%(symref)%00%(objectname)%00%(committerdate:unix)%00%(authorname)%00%(subject)";
        let args = ["for-each-ref", "--sort=-committerdate", format, REMOTE];
        let out = call.run(args)?.or(Kind::Io, "list the branches")?;
        let releases = Known::read(self)?;
        let open = self.open_branches(name)?;
        let mut branches = Vec::new();
        for line in out.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
            // Nobody could type one that is no text.
            let Ok(line) = std::str::from_utf8(line) else {
                continue;
            };
            let parts: Vec<_> = line.splitn(6, '\0').collect();
            let [reference, target, commit, time, author, subject] = parts[..] else {
                continue;
            };
            let Some(branch) = reference.strip_prefix(REMOTE) else {
                continue;
            };
            if !target.is_empty() || is_side(branch) {
                continue;
            }
            let time = time
                .parse()
                .ok()
                .and_then(|s| Timestamp::from_second(s).ok());
            branches.push(Branch {
                branch: branch.to_owned(),
                commit: commit.to_owned(),
                subject: subject.to_owned(),
                author: author.to_owned(),
                committed: time.unwrap_or(Timestamp::UNIX_EPOCH),
                open: open.iter().any(|open| open == branch),
                release: releases.newest(&call, branch, commit)?,
            });
        }
        Ok(branches)
    }

    // Worktrees

    fn trees(&self, name: &Id) -> PathBuf {
        self.home_of(name).join("trees")
    }

    /// Where Rampe keeps what it knows about the worktree of a branch, whatever is in its name.
    fn tree_home(&self, name: &Id, branch: &str) -> PathBuf {
        let hash = hex::encode(Sha256::digest(branch.as_bytes()));
        self.trees(name).join(&hash[..16])
    }

    /// What is written down about each worktree, in order of the branches' names.
    fn records(&self, name: &Id) -> Result<Vec<Record>> {
        let trees = self.trees(name);
        let mut records = Vec::new();
        for tree in disk::names(&trees)? {
            records.extend(Record::read(&trees.join(tree))?);
        }
        records.sort_by(|a, b| a.branch.cmp(&b.branch));
        Ok(records)
    }

    /// Holds the worktree of a branch for somebody who changes it, and finishes what somebody
    /// before them could not.
    fn hold_tree(
        &self,
        project: &Project,
        branch: &str,
        patience: Patience<'_>,
    ) -> Result<Tree<'_>> {
        self.finish_closing(project, branch, patience)?;
        if self.missing_settings(&project.name).next().is_some() {
            drop(self.hold(&project.name, &patience)?);
        }
        self.take_tree(project, branch, patience)
    }

    fn take_tree(
        &self,
        project: &Project,
        branch: &str,
        patience: Patience<'_>,
    ) -> Result<Tree<'_>> {
        let missing = || not_open(project, branch);
        let home = self.tree_home(&project.name, branch);
        Record::read(&home)?.ok_or_else(missing)?;
        let lock = Held::take(&home.join("lock"), &patience)?.ok_or_else(busy)?;
        // It can have been closed since.
        let record = Record::read(&home)?.ok_or_else(missing)?;
        Ok(Tree::new(self, project, home, record, lock))
    }

    /// How a worktree is. Asks nobody but git here, and changes nothing.
    pub fn status(&self, name: &Id, branch: &str, patience: Patience<'_>) -> Result<Worktree> {
        let project = self.get(name)?;
        let record = Record::read(&self.tree_home(name, branch))?
            .ok_or_else(|| Error::not_found(format!("`{branch}` of `{name}` is not open here")))?;
        let refs = self.refs(name, patience)?;
        let releases = Known::read(self)?;
        let asides = self.known_asides(name, &refs, &mut BTreeMap::new(), patience)?;
        tree::look(
            self, &project, &record, &refs, &releases, &asides, &mut None, patience,
        )
    }

    /// How all worktrees of a project are.
    pub fn worktrees(&self, name: &Id, patience: Patience<'_>) -> Result<Vec<Worktree>> {
        let project = self.get(name)?;
        let refs = self.refs(name, patience)?;
        let records = self.records(name)?;
        let releases = match records.is_empty() {
            true => Known::default(),
            false => Known::read(self)?,
        };
        let asides = self.known_asides(name, &refs, &mut BTreeMap::new(), patience)?;
        let look = |record| {
            tree::look(
                self, &project, record, &refs, &releases, &asides, &mut None, patience,
            )
        };
        records.iter().map(look).collect()
    }

    /// The same for all projects.
    pub fn all_worktrees(&self, patience: Patience<'_>) -> Result<Vec<Worktree>> {
        let projects = self.list()?.into_iter();
        let trees = projects.map(|project| self.worktrees(&project.name, patience));
        Ok(trees.collect::<Result<Vec<_>>>()?.concat())
    }

    /// Removes a project with its clone and all worktrees, if all that was made in them was sent
    /// and somebody has agreed to what [`before_closing`](Projects::before_closing) says.
    pub fn remove(
        &self,
        name: &Id,
        agreed: Agreed<'_>,
        patience: Patience<'_>,
    ) -> Result<Vec<Closed>> {
        let project = self.get(name)?;
        let mut trees = Vec::new();
        for branch in self.open_branches(name)? {
            self.finish_closing(&project, &branch, patience)?;
        }
        for record in self.records(name)? {
            trees.push(self.hold_tree(&project, &record.branch, patience)?);
        }
        for tree in &mut trees {
            let all = tree.check_closable(patience)?;
            agreed.check(tree, &all)?;
        }
        self.check_rest(name, agreed, patience)?;
        let shared = self.hold(name, &patience)?;
        if self.records(name)?.len() != trees.len() {
            return Err(busy());
        }
        self.check_removable(&project, &trees, patience)?;
        let mut closed: Vec<Closed> = Vec::new();
        for tree in &mut trees {
            let done = tree.close(agreed, patience);
            let done = tree.telling(done);
            closed.push(done.map_err(|e| {
                let names: Vec<_> = closed.iter().map(|c| c.branch.as_str()).collect();
                match names.is_empty() {
                    true => e,
                    false => Error::new(
                        e.kind,
                        format!("{e}. The others are closed already: {}", names.join(", ")),
                    ),
                }
            })?);
        }
        let store = self.store.lock()?;
        let workspace = self.store.workspace(&store)?;
        workspace.discard(&self.home_of(name))?;
        drop((store, shared, trees));
        // Only if nothing else is in it.
        let _ = fs::remove_dir(&project.dir);
        Ok(closed)
    }

    /// The clone can have work that is in no worktree of Rampe's: what somebody did in it with git.
    fn check_removable(
        &self,
        project: &Project,
        trees: &[Tree<'_>],
        patience: Patience<'_>,
    ) -> Result<()> {
        let repository = self.repository(&project.name);
        let call = self.git.nowhere(patience).in_repository(&repository);
        let refuse = |what: String| Err(Error::busy(format!("{what}. Nothing was removed")));
        let listed = call.run(["worktree", "list", "--porcelain", "-z"])?;
        // Git before 2.36 doesn't know `-z`, and Rampe needs a newer one anyway.
        let listed = listed.or(Kind::Io, "list the worktrees")?;
        let own: Vec<&Path> = trees.iter().map(|tree| tree.dir()).collect();
        for entry in listed.split(|b| *b == 0) {
            let entry = String::from_utf8_lossy(entry);
            let Some(dir) = entry.strip_prefix("worktree ").map(Path::new) else {
                continue;
            };
            let is_clone = fs::canonicalize(dir).ok() == fs::canonicalize(&repository).ok();
            if dir.exists() && !is_clone && !own.contains(&dir) {
                return refuse(format!(
                    "there is a worktree at {} that Rampe didn't make",
                    dir.display()
                ));
            }
        }
        let args = ["for-each-ref", "--format=%(refname)", HEADS, "refs/stash"];
        let found = call.run(args)?.or(Kind::Io, "list what is in the clone")?;
        for reference in text(&found).lines() {
            let mut args = vec!["rev-list", "--ignore-missing", reference];
            args.extend(["--not", "--remotes=origin", "--glob=refs/rampe/sent/*"]);
            args.extend(trees.iter().flat_map(|tree| tree.given()));
            let commits = text(&call.run(args)?.or(Kind::Io, "compare commits")?);
            let is_work = |commit| !trees.iter().any(|tree| tree.made(commit));
            // What is stashed is never anywhere else.
            if commits.lines().any(is_work) {
                return refuse(format!(
                    "`{}` in {} has commits that were never sent",
                    reference.strip_prefix(HEADS).unwrap_or("git stash"),
                    repository.display()
                ));
            }
        }
        Ok(())
    }
}

/// What a branch is at in a repository that is no project, by the person's own settings for git
/// alone. Nothing if it has no such branch.
pub(crate) fn tip_at(
    path: &SearchPath,
    url: &str,
    branch: &str,
    patience: Patience<'_>,
) -> Result<Option<String>> {
    let git = Git::new(path.clone());
    let call = git.nowhere(patience).with_remote(url);
    let reference = format!("{HEADS}{branch}");
    let args = [
        "ls-remote",
        "--quiet",
        "--",
        git::REMOTE_BY_NAME,
        &reference,
    ];
    let out = call.over_network(args)?;
    let out = text(&out.or(Kind::Unreachable, "ask the repository for the branch")?);
    // It also names `x/refs/heads/main` if somebody asks for `refs/heads/main`.
    let mut lines = out.lines().filter_map(|line| line.split_once('\t'));
    let found = lines.find(|(commit, name)| *name == reference && is_commit(commit));
    Ok(found.map(|(commit, _)| commit.to_owned()))
}

fn fetch(call: &Call<'_>) -> Result<()> {
    let args = [
        "fetch",
        "--progress",
        "--prune",
        "--no-recurse-submodules",
        "origin",
        REFSPEC,
    ];
    call.over_network(args)?
        .or(Kind::Unreachable, "fetch from the repository")
        .map(|_| ())
}

fn refs(call: &Call<'_>) -> Result<Refs> {
    let format = "--format=%(objectname) %(symref) %(refname)";
    let out = call.run(["for-each-ref", format, REMOTE, HEADS, SENT, ASIDE])?;
    let out = out.or(Kind::Io, "list the branches")?;
    let mut refs = Refs::default();
    for line in out.split(|b| *b == b'\n') {
        let line = std::str::from_utf8(line).unwrap_or_default();
        // One that only points to another has something in the middle.
        let Some((commit, name)) = line.split_once("  ") else {
            continue;
        };
        if let Some(name) = name.strip_prefix(REMOTE) {
            refs.remote.insert(name.to_owned(), commit.to_owned());
        } else if let Some(name) = name.strip_prefix(HEADS) {
            refs.local.insert(name.to_owned(), commit.to_owned());
        } else if let Some(name) = name.strip_prefix(SENT) {
            refs.sent.insert(name.to_owned(), commit.to_owned());
        } else if let Some(name) = name.strip_prefix(ASIDE) {
            refs.aside.insert(name.to_owned(), commit.to_owned());
        }
    }
    Ok(refs)
}

/// `section.key` and the last value of each, from a configuration as git writes it.
fn settings_in(config: &str) -> BTreeMap<String, String> {
    let mut section = "";
    let mut settings = BTreeMap::new();
    for line in config.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name;
        } else if let Some((key, value)) = line.split_once('=') {
            let setting = format!("{section}.{}", key.trim_end());
            settings.insert(setting, value.trim_start().to_owned());
        }
    }
    settings
}

/// The branches that a fetch has heard of, from what it writes down: `<commit>`, whether they are
/// for a merge, and `branch '<name>' of <address>`.
fn said_branches(said: &str) -> Vec<(String, String)> {
    let line = |line: &str| {
        let mut parts = line.splitn(3, '\t');
        let commit = parts.next()?;
        let (name, _) = parts
            .nth(1)?
            .strip_prefix("branch '")?
            .split_once("' of ")?;
        Some((name.to_owned(), commit.to_owned()))
    };
    said.lines().filter_map(line).collect()
}

fn not_open(project: &Project, branch: &str) -> Error {
    Error::not_found(format!(
        "`{branch}` of `{0}` is not open here, `rampe project open {0} {branch}` does that",
        project.name
    ))
}

fn not_a_branch(project: &Project, branch: &str) -> Error {
    let name = &project.name;
    let branch = branch.escape_debug();
    Error::not_found(format!(
        "`{name}` has no branch `{branch}` at the remote, see `rampe project branches {name}`"
    ))
}

/// What the system says about something that may not be there.
fn there<T>(found: io::Result<T>) -> io::Result<Option<T>> {
    match found {
        Ok(found) => Ok(Some(found)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Whether a place, which needn't exist, is in a directory that does. However it is written: a link
/// can lead there, and some disks take another case for the same name.
fn is_inside(place: &Path, dir: &Path) -> Result<bool> {
    let same = |meta: fs::Metadata| (meta.dev(), meta.ino());
    let dir = same(fs::metadata(dir).at(dir)?);
    let Some(real) = place.ancestors().find_map(|p| fs::canonicalize(p).ok()) else {
        return Ok(false);
    };
    let mut metas = real.ancestors().filter_map(|p| fs::metadata(p).ok());
    Ok(metas.any(|meta| same(meta) == dir))
}

/// For removing something that may not be there.
fn gone(done: io::Result<()>, path: &Path) -> Result<()> {
    match done {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other.at(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_inside_however_it_is_written() {
        let top = tempfile::tempdir().unwrap();
        let path = |name: &str| top.path().join(name);
        fs::create_dir_all(path("store/deep")).unwrap();
        fs::create_dir(path("other")).unwrap();
        std::os::unix::fs::symlink(path("store/deep"), path("link")).unwrap();
        let is_inside = |name: &str| super::is_inside(&path(name), &path("store")).unwrap();
        for name in [
            "store",
            "store/new/x",
            "link",
            "link/new/x",
            "other/../store/new",
        ] {
            assert!(is_inside(name), "{name}");
        }
        for name in ["other", "other/store", "new/x", "store-2/x", "store/../new"] {
            assert!(!is_inside(name), "{name}");
        }
    }

    #[test]
    fn what_a_fetch_has_heard_of_is_read() {
        let said = "aa\t\tbranch 'main' of /srv/x\n\
                    bb\tnot-for-merge\tbranch 'Look' of https://example.com/x\n\
                    cc\tnot-for-merge\ttag 'v1' of https://example.com/x\n\
                    dd\tnot-for-merge\t'refs/x' of https://example.com/x\nee\n";
        let expected = [("main", "aa"), ("Look", "bb")];
        let expected = expected.map(|(name, commit)| (name.to_owned(), commit.to_owned()));
        assert_eq!(said_branches(said), expected);
    }

    #[test]
    fn settings_are_read_by_their_section() {
        let config = "[core]\n\tbare = true\n\tfsync = none\n\tfsync = all\n[gc]\n\tauto = 0\n\
                      [remote \"origin\"]\n\turl = x=y\n";
        let expected = [
            ("core.bare", "true"),
            ("core.fsync", "all"),
            ("gc.auto", "0"),
            ("remote \"origin\".url", "x=y"),
        ];
        let expected = expected.map(|(name, value)| (name.to_owned(), value.to_owned()));
        assert_eq!(settings_in(config), expected.into());
    }
}
