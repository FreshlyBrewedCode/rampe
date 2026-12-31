//! Changes that are out of the way: set aside, discarded, brought back, or sent as they are.
//! `docs/adr/0005-changes-can-be-set-aside.md` has the decisions.
//!
//! What was set aside is one commit in the clone with everything that was changed, on top of the
//! commit that the folder was at. Nobody but a reference of Rampe's own names it, and that is all
//! there is to know: when it was, from which branch, and whether it was discarded is in its
//! message. So there is no second place that could say something else.
//!
//! The commit and its name are on the disk before a file in the folder changes. The files go and
//! come with what [`moving`](super::moving) has for new commits, so all that is said there about
//! interruptions and about somebody who saves meanwhile is so here too.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::error::{At, Error, Kind, Result};
use crate::files as disk;
use crate::model::{Id, check_text, shell_word, size_text};
use crate::worktree::as_a_mac_reads;

use super::closing::OnlyHere;
use super::get::{Merge, merge};
use super::git::{Apart, Call, Patience, text};
use super::moving::{Object, differences};
use super::names::Side;
use super::send::{LARGE, LONGEST, Whose, check_identity, usual_message};
use super::tree::{
    Change, ChangeKind, Changes, Left, Moving, State, Tree, admin_of, shown, some_of,
};
use super::{ASIDE, CHANGING, Projects, Refs, Sending, busy, gone, is_commit};

/// How long something that was discarded can be brought back, at least.
pub const KEPT_FOR: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// Between finding that something was discarded too long ago and letting go of it. If a clock was
/// wrong, at either of the two, nobody loses it at once.
const GRACE: Duration = Duration::from_secs(24 * 60 * 60);

/// In the directory of the project: when something was found to be too old.
const OLD: &str = "aside-old.json";

/// The line of the message that Rampe reads.
const ABOUT: &str = "Rampe-Aside: ";

/// These commits are nobody's work until somebody sends them, and git wants a name for each.
const NOBODY: [&str; 4] = ["-c", "user.name=Rampe", "-c", "user.email=rampe@localhost"];

/// Where git puts together what is in the folder. Nobody else looks at it.
const INDEX: &str = "aside.index";

/// Changes that are not in the folder of their branch any more, and nowhere else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Aside {
    /// Sorts by time.
    pub id: Id,
    pub branch: String,
    pub at: Timestamp,
    /// When somebody discarded it. Rampe forgets it some time after [`until`](Aside::until).
    pub discarded: Option<Timestamp>,
    /// What the person had typed about it.
    pub words: Option<String>,
    pub files: Vec<Change>,
    /// Commits that were never sent and went with it.
    pub commits: usize,
    /// What it is in the clone.
    pub commit: String,
    /// What it was made on. Its files are compared with that.
    pub base: String,
}

/// Commits of the person's that can't stay on the side branch of the folder.
pub(super) struct Unsent {
    /// What stays there.
    pub left: Left,
    pub count: usize,
    /// The folder without them, but with all that had come from the branch. So the files that the
    /// branch has changed don't count as the person's.
    pub base: String,
}

/// Where changes of the person's are that are not in their folder any more.
pub fn aside_text(project: &Id, aside: &Aside) -> String {
    let names = match aside.files.is_empty() {
        true => String::new(),
        false => {
            let names = aside.files.iter().map(|file| file.path.clone());
            format!(": {}", some_of(names))
        }
    };
    format!(
        "changes of yours are set aside, and not in the folder now{names}. `rampe project bring-back {project} {} {}` brings them back",
        shell_word(&aside.branch),
        aside.id
    )
}

impl Aside {
    /// Until when it can be brought back for sure. For ever, if nobody has discarded it.
    pub fn until(&self) -> Option<Timestamp> {
        self.discarded?.checked_add(KEPT_FOR).ok()
    }

    fn is_over(&self, now: Timestamp) -> bool {
        self.until().is_some_and(|until| until <= now)
    }
}

/// What is in the message of the commit.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct About {
    branch: String,
    at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discarded: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    words: Option<String>,
    /// If it isn't the commit below: that has commits which were never sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<String>,
    #[serde(default)]
    commits: usize,
}

impl About {
    fn message(&self) -> Result<String> {
        let what = match self.discarded {
            None => "Set aside from",
            Some(_) => "Discarded from",
        };
        let about = serde_json::to_string(self)
            .map_err(|e| Error::new(Kind::Io, format!("this can't be written down: {e}")))?;
        let branch = self.branch.escape_debug();
        Ok(format!("{what} {branch}\n\n{ABOUT}{about}\n"))
    }
}

/// What to set aside, and how.
#[derive(Clone, Copy, Debug, Default)]
pub struct SettingAside<'a> {
    /// Only these: names as in [`Worktree::changed`](super::Worktree::changed), or directories with
    /// everything that was changed in them. Everything if not given.
    pub paths: Option<&'a [PathBuf]>,
    /// What the person has typed about it.
    pub words: Option<&'a str>,
    /// Nobody needs it any more. It can be brought back all the same, for [`KEPT_FOR`].
    pub discard: bool,
}

/// What came of bringing back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "done", rename_all = "kebab-case")]
pub enum BroughtBack {
    /// It is in the folder, as changes that weren't sent, and not set aside any more.
    Back { aside: Aside },
    /// It doesn't fit to these files as they are now. The folder is as it was, and it is still set
    /// aside.
    Conflict { aside: Aside, files: Vec<String> },
}

/// What came of sending something that was set aside.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SentAside {
    pub aside: Aside,
    /// The side branch that was made for it.
    pub side: String,
    pub commit: String,
}

/// What is known of commits that somebody has looked at before. They never change.
pub(super) type Memory = BTreeMap<String, Aside>;

/// Which files.
#[derive(Clone, Copy)]
pub(super) enum Of<'a> {
    All,
    Some(&'a [(PathBuf, ChangeKind)]),
}

impl Projects {
    /// Takes the changes out of the folder of a branch, so that it is as its last commit has it,
    /// and keeps them in the clone. Nothing if there are none. Fails while the program runs, which
    /// would write its old files back.
    pub fn set_aside(
        &self,
        name: &Id,
        branch: &str,
        setting: SettingAside<'_>,
        patience: Patience<'_>,
    ) -> Result<Option<Aside>> {
        let project = self.get(name)?;
        let mut tree = self.hold_tree(&project, branch, patience)?;
        tree.refuse_running()?;
        let done = tree
            .settle(patience)
            .and_then(|_| tree.set_aside_changes(&setting, patience));
        tree.telling(done)
    }

    /// Puts something that was set aside, or discarded, into the folder of its branch again, as
    /// changes that weren't sent. The newest if no `id` is given. Whatever is in the folder by now
    /// stays: git merges both, and if it can't, nothing is changed.
    pub fn bring_back(
        &self,
        name: &Id,
        branch: &str,
        id: Option<&Id>,
        patience: Patience<'_>,
    ) -> Result<BroughtBack> {
        let project = self.get(name)?;
        let mut tree = self.hold_tree(&project, branch, patience)?;
        tree.refuse_running()?;
        // It can be gone once it is there.
        let before = tree.asides(patience)?;
        let done = tree
            .settle(patience)
            .and_then(|_| tree.bring_back(id, before, patience));
        tree.telling(done)
    }

    /// Discards something that is set aside already. It can still be brought back for a while.
    pub fn discard_aside(
        &self,
        name: &Id,
        branch: &str,
        id: &Id,
        patience: Patience<'_>,
    ) -> Result<Aside> {
        let project = self.get(name)?;
        let mut tree = self.hold_tree(&project, branch, patience)?;
        tree.settle(patience)?;
        let aside = tree.aside(Some(id), true, patience)?;
        match aside.discarded {
            Some(_) => Ok(aside),
            None => tree.mark_discarded(aside, patience),
        }
    }

    /// Pushes something that was set aside as it is to a side branch of its own, for whoever works
    /// on the branch. The folder and its own side branch stay as they are. The newest if no `id` is
    /// given, but nothing that was discarded: that needs its `id`. It isn't set aside any more
    /// then, because it is at the remote.
    pub fn send_aside(
        &self,
        name: &Id,
        branch: &str,
        id: Option<&Id>,
        sending: Sending<'_>,
        patience: Patience<'_>,
    ) -> Result<SentAside> {
        let project = self.get(name)?;
        let mut tree = self.hold_tree(&project, branch, patience)?;
        let done = tree
            .settle(patience)
            .and_then(|_| tree.send_aside(id, sending, patience));
        tree.telling(done)
    }

    /// Everything of a project that was set aside or discarded, the newest first. Also of branches
    /// that have no folder here any more, which happens only if an older Rampe has removed it.
    pub fn asides(&self, name: &Id, patience: Patience<'_>) -> Result<Vec<Aside>> {
        self.get(name)?;
        let refs = self.refs(name, patience)?;
        self.known_asides(name, &refs, &mut Memory::new(), patience)
    }

    /// The same by what is known of the clone already. Asks git only about what isn't in `memory`.
    pub(super) fn known_asides(
        &self,
        name: &Id,
        refs: &Refs,
        memory: &mut Memory,
        patience: Patience<'_>,
    ) -> Result<Vec<Aside>> {
        memory.retain(|commit, _| refs.aside.values().any(|known| known == commit));
        let is_new = |(_, commit): &(&String, &String)| !memory.contains_key(*commit);
        let new: Vec<_> = refs.aside.iter().filter(is_new).collect();
        if !new.is_empty() {
            let repository = self.repository(name);
            let call = self.git.nowhere(patience).in_repository(&repository);
            for (commit, aside) in read(&call, &new)? {
                memory.insert(commit, aside);
            }
        }
        let known = refs.aside.values().filter_map(|c| memory.get(c));
        let mut known: Vec<_> = known.cloned().collect();
        known.sort_by(|a, b| (b.at, &b.id).cmp(&(a.at, &a.id)));
        Ok(known)
    }

    /// Lets go of what was discarded long ago. Then nothing in the clone names it any more, and git
    /// may remove it. Whether there was something. It goes only if it was found to be too old
    /// before, at least [`GRACE`] ago.
    pub(super) fn forget_old(
        &self,
        name: &Id,
        all: &[Aside],
        patience: Patience<'_>,
    ) -> Result<bool> {
        let now = Timestamp::now();
        let path = self.repository(name).with_file_name(OLD);
        let known: BTreeMap<Id, Timestamp> = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(_) => BTreeMap::new(),
        };
        let repository = self.repository(name);
        let call = self.git.nowhere(patience).in_repository(&repository);
        let call = call.without_hooks();
        let (mut waiting, mut has_gone) = (BTreeMap::new(), false);
        for aside in all.iter().filter(|aside| aside.is_over(now)) {
            // One from the future is from a clock that was wrong too.
            let found = known.get(&aside.id).filter(|found| **found <= now);
            let found = found.copied().unwrap_or(now);
            if found.checked_add(GRACE).is_ok_and(|end| end <= now) {
                drop_reference(&call, &format!("{ASIDE}{}", aside.id))?;
                has_gone = true;
            } else {
                waiting.insert(aside.id.clone(), found);
            }
        }
        if waiting != known {
            match waiting.is_empty() {
                true => gone(fs::remove_file(&path), &path)?,
                false => {
                    let bytes = serde_json::to_vec(&waiting).unwrap_or_default();
                    disk::replace(&path, &bytes)?;
                }
            }
        }
        Ok(has_gone)
    }

    /// Whether a clone can have something with a name that begins like this, without a git.
    fn may_have(&self, name: &Id, start: &str) -> bool {
        let repository = self.repository(name);
        let loose = disk::names(&repository.join(start));
        let packed = || fs::read(repository.join("packed-refs")).unwrap_or_default();
        let is_one = |line: &[u8]| {
            line.windows(start.len())
                .any(|part| part == start.as_bytes())
        };
        !loose.is_ok_and(|names| names.is_empty()) || packed().split(|b| *b == b'\n').any(is_one)
    }
}

/// Lets nothing name a commit any more. No error if nothing does.
pub(super) fn drop_reference(call: &Call<'_>, reference: &str) -> Result<()> {
    let done = call.run(["update-ref", "-d", reference])?;
    done.or(Kind::Io, "forget what was set aside").map(|_| ())
}

fn read(call: &Call<'_>, new: &[(&String, &String)]) -> Result<Vec<(String, Aside)>> {
    let questions: String = new
        .iter()
        .map(|(_, commit)| format!("{commit}\n"))
        .collect();
    let out = call.ask(["cat-file", "--batch"], questions.into_bytes())?;
    let out = out.or(Kind::Io, "read what was set aside")?;
    let mut rest = &out[..];
    let mut all = Vec::new();
    for (id, commit) in new {
        // `<commit> commit <bytes>`, all of it, and the end of a line. Or `<commit> missing`.
        let end = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
        let line = String::from_utf8_lossy(&rest[..end]).into_owned();
        rest = rest.get(end + 1..).unwrap_or_default();
        let Some(size) = line.rsplit(' ').next().and_then(|size| size.parse().ok()) else {
            continue;
        };
        let object: &[u8] = rest.get(..size).unwrap_or_default();
        let object = String::from_utf8_lossy(object).into_owned();
        rest = rest.get(size + 1..).unwrap_or_default();
        // Something that isn't from Rampe, or from one that is newer than this.
        let about = object.lines().find_map(|line| line.strip_prefix(ABOUT));
        let about = about.and_then(|about| serde_json::from_str::<About>(about).ok());
        let parent = object.lines().find_map(|line| line.strip_prefix("parent "));
        let (Some(about), Some(parent), Ok(id)) = (about, parent, id.parse::<Id>()) else {
            continue;
        };
        let base = about.base.unwrap_or_else(|| parent.to_owned());
        if !is_commit(&base) {
            continue;
        }
        let files = differences(call, &base, commit)?.into_iter().map(|file| {
            let kind = match (&file.before, &file.after) {
                (None, _) => ChangeKind::Added,
                (_, None) => ChangeKind::Removed,
                _ => ChangeKind::Changed,
            };
            let path = file.name.path().to_string_lossy().into_owned();
            Change { path, kind }
        });
        let aside = Aside {
            id,
            branch: about.branch,
            at: about.at,
            discarded: about.discarded,
            words: about.words,
            files: files.collect(),
            commits: about.commits,
            commit: (*commit).clone(),
            base,
        };
        all.push(((*commit).clone(), aside));
    }
    Ok(all)
}

/// The names of files for git, one after the other.
fn listed<'p>(paths: impl IntoIterator<Item = &'p Path>) -> Vec<u8> {
    let mut all = Vec::new();
    for path in paths {
        all.extend(path.as_os_str().as_bytes());
        all.push(0);
    }
    all
}

/// A copy of what git knows about files. It takes a file for unchanged if size and second are as
/// they were, unless that is the second in which it wrote the index. So the copy has to be from the
/// same time, or git would overlook what somebody changed right after.
pub(super) fn copy_index(from: &Path, to: &Path) -> Result<()> {
    let written = fs::metadata(from)
        .and_then(|meta| meta.modified())
        .at(from)?;
    fs::copy(from, to).at(to)?;
    let copy = fs::File::options().write(true).open(to).at(to)?;
    copy.set_modified(written).at(to)
}

fn is_or_is_below(path: &Path, top: &Path) -> bool {
    path.starts_with(top)
}

impl Tree<'_> {
    /// What is set aside of this branch, the newest first.
    pub fn asides(&self, patience: Patience<'_>) -> Result<Vec<Aside>> {
        let refs = self.projects.refs(&self.project.name, patience)?;
        let name = &self.project.name;
        let all = self
            .projects
            .known_asides(name, &refs, &mut Memory::new(), patience)?;
        let ours = |aside: &Aside| aside.branch == self.record.branch;
        Ok(all.into_iter().filter(ours).collect())
    }

    /// By its id. Without one it is the newest that was set aside, or if there is none and
    /// `also_discarded` is set, the newest that was discarded.
    fn aside(
        &self,
        id: Option<&Id>,
        also_discarded: bool,
        patience: Patience<'_>,
    ) -> Result<Aside> {
        let mut all = self.asides(patience)?.into_iter();
        let found = match id {
            Some(id) => all.find(|aside| aside.id == *id),
            None => {
                let all: Vec<_> = all.collect();
                let kept = all.iter().find(|aside| aside.discarded.is_none());
                kept.or(all.first().filter(|_| also_discarded)).cloned()
            }
        };
        found.ok_or_else(|| {
            let (name, branch) = (&self.project.name, shell_word(&self.record.branch));
            let what = match id {
                Some(id) => format!("nothing with the id {id} is set aside"),
                None if also_discarded => "nothing is set aside".to_owned(),
                None => {
                    "nothing is set aside that wasn't discarded, and that needs its id".to_owned()
                }
            };
            Error::not_found(format!(
                "{what} for `{}`, see `rampe project aside {name} {branch}`",
                self.record.branch
            ))
        })
    }

    /// Lets go of what was discarded long ago, in all of the clone. It is in nobody's way if that
    /// doesn't work.
    pub fn forget_old(&self, patience: Patience<'_>) {
        let name = &self.project.name;
        // Somebody was interrupted right after the changes were back.
        if self.record.moving.is_none() && self.projects.may_have(name, CHANGING) {
            let _ = self.drop_changing(patience);
        }
        if self.projects.may_have(name, ASIDE)
            && let Ok(all) = self.projects.asides(name, patience)
        {
            let _ = self.projects.forget_old(name, &all, patience);
        }
    }

    // Taking the changes out

    fn set_aside_changes(
        &mut self,
        setting: &SettingAside<'_>,
        patience: Patience<'_>,
    ) -> Result<Option<Aside>> {
        let (state, side) = self.check(patience)?;
        let planned = match self.plan_aside(&state, &side, setting, patience) {
            // Somebody has begun with the same before, and it is done now.
            Err(e) if e.kind == Kind::Invalid && self.finished.is_some() => None,
            planned => planned?,
        };
        if let Some(moving) = planned {
            self.go(moving, patience)?;
        }
        self.finished_aside(patience)
    }

    /// What the last change of the files has set aside.
    pub fn finished_aside(&self, patience: Patience<'_>) -> Result<Option<Aside>> {
        match &self.finished {
            // Whoever stops it now hears all the same what was done.
            Some(Changes::Aside { id, .. }) => {
                let still = AtomicBool::new(false);
                let patience = Patience {
                    stop: &still,
                    ..patience
                };
                self.aside(Some(id), true, patience).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// Commits the changes for being set aside, and says which files go then. Nothing if there is
    /// nothing that git would commit.
    pub fn plan_aside(
        &mut self,
        state: &State,
        side: &Side,
        setting: &SettingAside<'_>,
        patience: Patience<'_>,
    ) -> Result<Option<Moving>> {
        let head = state.commit.clone().ok_or_else(busy)?;
        let some;
        let of = match setting.paths {
            None => Of::All,
            Some(paths) => {
                some = self.selected(state, paths)?;
                Of::Some(&some)
            }
        };
        if state.all().next().is_none() {
            return Ok(None);
        }
        let commit = self.commit_aside(state, of, setting, None, patience)?;
        let Some((id, commit)) = commit else {
            return Ok(None);
        };
        Ok(Some(Moving {
            from: Some(commit),
            to: head.clone(),
            number: side.number(),
            // Nothing comes from the branch.
            base: self.record.bases.last().cloned().ok_or_else(busy)?,
            again: false,
            head: Some(head),
            changes: Some(Changes::Aside {
                id,
                all: setting.paths.is_none(),
                left: None,
            }),
        }))
    }

    /// The commit with the changes and the name that it gets. With `unsent`, it also has the
    /// commits since that one. Nothing if git sees no difference.
    pub fn commit_aside(
        &self,
        state: &State,
        of: Of<'_>,
        setting: &SettingAside<'_>,
        unsent: Option<&Unsent>,
        patience: Patience<'_>,
    ) -> Result<Option<(Id, String)>> {
        self.refuse_unfit(state, of, "set aside")?;
        let words = setting.words.map(str::trim).filter(|w| !w.is_empty());
        if let Some(words) = words {
            check_text("the message", words, LONGEST)?;
        }
        let head = state.commit.as_deref().ok_or_else(busy)?;
        let made = self.tree_of_files(state, of, true, patience);
        if made.is_err() {
            self.clear_index()?;
        }
        let made = made?;
        if made == self.tree_of(head, patience)? && unsent.is_none() {
            // Such as a file whose line ends git changes back. Git shows it as changed until its
            // index knows.
            self.take_over_index(of, patience)?;
            self.clear_index()?;
            return Ok(None);
        }
        let now = disk::now();
        let about = About {
            branch: self.record.branch.clone(),
            at: now,
            discarded: setting.discard.then_some(now),
            words: words.map(str::to_owned),
            base: unsent.map(|unsent| unsent.base.clone()),
            commits: unsent.map_or(0, |unsent| unsent.count),
        };
        // Nothing else may keep git from tidying up what it is compared with.
        let mut parents = vec![head];
        parents.extend(unsent.map(|unsent| &*unsent.base));
        let commit = self.commit_tree(&made, &parents, &about.message()?, patience);
        if commit.is_err() {
            self.clear_index()?;
        }
        Ok(Some((disk::timed_id(now)?, commit?)))
    }

    /// Makes git name the commit, and waits until both are on the disk. Nothing in the folder has
    /// changed before this.
    pub fn name_aside(&self, id: &Id, commit: &str, patience: Patience<'_>) -> Result<()> {
        self.name(&format!("{ASIDE}{id}"), commit, patience)
    }

    /// The same for what is coming back. If git tidied up while that is interrupted, nobody could
    /// go on with it otherwise.
    pub fn name_changing(&self, commit: &str, patience: Patience<'_>) -> Result<()> {
        self.name(&self.changing(), commit, patience)
    }

    fn name(&self, reference: &str, commit: &str, patience: Patience<'_>) -> Result<()> {
        let call = self.repository_call(patience).without_hooks();
        let done = call.run(["update-ref", reference, commit])?;
        done.or(Kind::Io, "write down what is set aside")?;
        // Git has waited for the disk already where that is set up. Not every disk keeps to it.
        let file = self.repository.join(reference);
        let above = file.ancestors().take_while(|a| *a != self.repository);
        let paths: Vec<_> = above.map(Path::to_owned).collect();
        disk::sync_many(&self.repository, &paths)
    }

    pub fn drop_aside(&self, id: &Id, patience: Patience<'_>) -> Result<()> {
        let call = self.repository_call(patience).without_hooks();
        drop_reference(&call, &format!("{ASIDE}{id}"))
    }

    /// What keeps the commits of a change that is being made.
    fn changing(&self) -> String {
        let name = self.home.file_name().unwrap_or_default().to_string_lossy();
        format!("{CHANGING}{name}")
    }

    pub fn drop_changing(&self, patience: Patience<'_>) -> Result<()> {
        let call = self.repository_call(patience).without_hooks();
        drop_reference(&call, &self.changing())
    }

    /// Which of the changes are meant. With one goes what git can't tell apart from it: the other
    /// half of a name whose case has changed, and what is in the way of the old file.
    fn selected(&self, state: &State, paths: &[PathBuf]) -> Result<Vec<(PathBuf, ChangeKind)>> {
        let nested = state.nested.iter().map(|path| (path, ChangeKind::Added));
        let modules = state.modules.iter();
        let modules = modules.map(|path| (path, ChangeKind::Changed));
        let changed = state.changed.iter().map(|(path, kind)| (path, *kind));
        let all: Vec<(&PathBuf, ChangeKind)> = changed.chain(nested).chain(modules).collect();
        let mut chosen: BTreeSet<&Path> = BTreeSet::new();
        for wanted in paths {
            // Most often a script whose variable is empty. That must not mean everything.
            if wanted.as_os_str().is_empty() {
                return Err(Error::invalid(
                    "one of the names is empty, so nothing was done. Without any name it is about everything",
                ));
            }
            let inside = self.inside(wanted).components();
            let inside: PathBuf = inside.filter(|part| *part != Component::CurDir).collect();
            let inside = inside.as_path();
            let is_meant = |path: &Path| {
                is_or_is_below(path, inside)
                    // A window has only text.
                    || path.to_string_lossy() == inside.to_string_lossy()
            };
            let before = chosen.len();
            let meant = all.iter().map(|(path, _)| path.as_path());
            let meant: Vec<_> = meant.filter(|path| is_meant(path)).collect();
            if meant.is_empty() && chosen.len() == before {
                return Err(Error::invalid(format!(
                    "nothing was changed in {}, so nothing was done. `rampe project status {} {}` names what was",
                    shown(wanted),
                    self.project.name,
                    shell_word(&self.record.branch)
                )));
            }
            chosen.extend(meant);
        }
        let which = |path: &Path| {
            let meta = fs::symlink_metadata(self.dir().join(path)).ok()?;
            Some((meta.dev(), meta.ino()))
        };
        let folded = |path: &Path| as_a_mac_reads(&path.to_string_lossy());
        loop {
            let names: BTreeMap<String, &Path> =
                chosen.iter().map(|path| (folded(path), *path)).collect();
            let above: BTreeSet<&Path> = chosen.iter().flat_map(|path| path.ancestors()).collect();
            let more = all.iter().map(|(path, _)| path.as_path());
            let more = more.filter(|path| !chosen.contains(path));
            let more = more.filter(|path| {
                let other = names.get(&folded(path));
                let is_same = other.is_some_and(|o| which(o).is_some() && which(o) == which(path));
                is_same || above.contains(path) || path.ancestors().any(|a| chosen.contains(a))
            });
            let more: Vec<_> = more.collect();
            if more.is_empty() {
                break;
            }
            chosen.extend(more);
        }
        let chosen = all
            .iter()
            .filter(|(path, _)| chosen.contains(path.as_path()));
        Ok(chosen
            .map(|(path, kind)| ((*path).clone(), *kind))
            .collect())
    }

    /// Of a repository inside, git would keep only its name. And what somebody changes in a
    /// submodule belongs to that.
    fn refuse_unfit(&self, state: &State, of: Of<'_>, what: &str) -> Result<()> {
        let is_meant = |path: &&PathBuf| match of {
            Of::All => true,
            Of::Some(some) => some.iter().any(|(one, _)| one == *path),
        };
        let nested: Vec<_> = state.nested.iter().filter(is_meant).collect();
        if !nested.is_empty() {
            return Err(Error::busy(format!(
                "nothing was {what}, because {} has a repository of its own in it, and git would keep only its name. Move it somewhere else",
                self.named(nested)
            )));
        }
        let modules: Vec<_> = state.modules.iter().filter(is_meant).collect();
        if !modules.is_empty() {
            return Err(Error::busy(format!(
                "nothing was {what}, because there are changes in submodules, and Rampe leaves those alone: {}. Commit them there with git, or put it back with `git submodule update`",
                self.named(modules)
            )));
        }
        Ok(())
    }

    /// The files of the folder for git, without a word to the index that the person has. All that
    /// was changed, or only some of it on top of the last commit. `is_new` is whether to begin from
    /// the start, and not from what git has read the last time.
    pub fn tree_of_files(
        &self,
        state: &State,
        of: Of<'_>,
        is_new: bool,
        patience: Patience<'_>,
    ) -> Result<String> {
        let admin = admin_of(self.dir(), &self.repository).ok_or_else(busy)?;
        let index = self.home.join(INDEX);
        let is_new = is_new || matches!(of, Of::Some(_)) || !index.exists();
        if is_new {
            self.clear_index()?;
            let own = admin.join("index");
            if own.exists() {
                // It knows which files have not changed.
                copy_index(&own, &index)?;
            }
        }
        let call = self.call(patience).without_hooks().apart(Apart {
            admin: &admin,
            files: self.dir(),
            index: Some(&index),
        });
        let failed = "put together what was changed";
        let update = |args: &[&str], paths: Vec<u8>| -> Result<()> {
            let args = ["update-index", "-z"]
                .iter()
                .chain(args)
                .chain(&["--stdin"]);
            call.ask(args, paths)?.or(Kind::Io, failed).map(|_| ())
        };
        let is_removed = |(_, kind): &&(PathBuf, ChangeKind)| *kind == ChangeKind::Removed;
        match of {
            Of::All => {
                if is_new {
                    // On a disk that takes `Look` and `look` for the same, git would keep the old
                    // name.
                    let removed = state.changed.iter().filter(is_removed);
                    let removed = listed(removed.map(|(path, _)| path.as_path()));
                    update(&["--force-remove"], removed)?;
                }
                call.run(["add", "--all"])?.or(Kind::Io, failed)?;
            }
            Of::Some(some) => {
                let head = state.commit.as_deref().ok_or_else(busy)?;
                call.run(["read-tree", "--reset", head])?
                    .or(Kind::Io, failed)?;
                let removed = some.iter().filter(is_removed);
                let removed = listed(removed.map(|(path, _)| path.as_path()));
                update(&["--force-remove"], removed)?;
                let there = some.iter().filter(|one| !is_removed(one));
                let there = listed(there.map(|(path, _)| path.as_path()));
                update(&["--add", "--replace"], there)?;
            }
        }
        let made = text(&call.run(["write-tree"])?.or(Kind::Io, failed)?);
        match is_commit(&made) {
            true => Ok(made),
            false => Err(busy()),
        }
    }

    pub fn clear_index(&self) -> Result<()> {
        for name in [INDEX.to_owned(), format!("{INDEX}.lock")] {
            let path = self.home.join(name);
            gone(fs::remove_file(&path), &path)?;
        }
        Ok(())
    }

    fn take_over_index(&self, of: Of<'_>, patience: Patience<'_>) -> Result<()> {
        let call = self.call(patience).without_hooks();
        let names: Vec<&OsStr> = match of {
            Of::All => vec![OsStr::new(".")],
            Of::Some(some) => some.iter().map(|(path, _)| path.as_os_str()).collect(),
        };
        for some in names.chunks(200) {
            let args = ["add", "--all", "--"].map(OsStr::new);
            let done = call.run(args.into_iter().chain(some.iter().copied()))?;
            done.or(Kind::Io, "look at the files again")?;
        }
        Ok(())
    }

    pub fn tree_of(&self, commit: &str, patience: Patience<'_>) -> Result<String> {
        let args = ["rev-parse", "--verify", &format!("{commit}^{{tree}}")];
        let answer = self.repository_call(patience).run(args)?;
        Ok(text(&answer.or(Kind::Io, "read a commit")?))
    }

    /// A commit that is no work of anybody's by itself, and needs no name of theirs.
    fn commit_tree(
        &self,
        tree: &str,
        parents: &[&str],
        message: &str,
        patience: Patience<'_>,
    ) -> Result<String> {
        let mut args = NOBODY.to_vec();
        args.extend(["commit-tree", "--no-gpg-sign"]);
        args.extend(parents.iter().flat_map(|parent| ["-p", parent]));
        args.push(tree);
        let call = self.repository_call(patience);
        let made = call.ask(args, message.as_bytes().to_vec())?;
        Ok(text(&made.or(Kind::Io, "write down the changes")?))
    }

    /// What becomes of `count` commits in `head` that were never sent. Nothing if nobody can say
    /// where the others end.
    pub fn unsent(
        &self,
        head: &str,
        count: usize,
        side: String,
        refs: &Refs,
        patience: Patience<'_>,
    ) -> Result<Option<Unsent>> {
        let Some(to) = self.sent_until(head, refs, patience)? else {
            return Ok(None);
        };
        // What has come from the branch, by `get` or by hand.
        let call = self.repository_call(patience);
        let mut came: Vec<String> = self.record.bases.last().cloned().into_iter().collect();
        if let Some(tip) = refs.remote.get(&self.record.branch) {
            let common = call.run(["merge-base", head, tip])?;
            came.extend(common.is_success().then(|| text(&common.out)));
        }
        let mut base = to.clone();
        for commit in came {
            if !self.is_ancestor(&commit, head, patience)?
                || self.is_ancestor(&commit, &base, patience)?
            {
                continue;
            }
            if self.is_ancestor(&base, &commit, patience)? {
                base = commit;
                continue;
            }
            // If somebody has put the two together by hand, only they know how.
            if let Merge::Clean(made) = merge(&call, &base, &commit, "compare commits")? {
                base = self.commit_tree(&made, &[&base, &commit], "What was sent", patience)?;
            }
        }
        let left = Left { side, to };
        Ok(Some(Unsent { left, count, base }))
    }

    /// The last commit in the line of the person's own ones that was sent or came from the branch.
    /// All after it was never sent. Nothing if there is none.
    fn sent_until(
        &self,
        head: &str,
        refs: &Refs,
        patience: Patience<'_>,
    ) -> Result<Option<String>> {
        let call = self.repository_call(patience);
        let failed = "compare commits";
        let known = self.known(refs);
        let mut args = vec!["rev-list", "--ignore-missing", head, "--not"];
        args.extend(&known);
        let unsent = text(&call.run(args)?.or(Kind::Io, failed)?);
        let unsent: BTreeSet<&str> = unsent.lines().collect();
        let line = call.run(["rev-list", "--first-parent", head])?;
        let line = text(&line.or(Kind::Io, failed)?);
        let mut line = line.lines();
        Ok(line
            .find(|commit| !unsent.contains(commit))
            .map(str::to_owned))
    }

    fn mark_discarded(&mut self, aside: Aside, patience: Patience<'_>) -> Result<Aside> {
        let now = disk::now();
        let parent = self.parent_of(&aside, patience)?;
        let about = About {
            branch: aside.branch.clone(),
            at: aside.at,
            discarded: Some(now),
            words: aside.words.clone(),
            base: (aside.base != parent).then(|| aside.base.clone()),
            commits: aside.commits,
        };
        let made = self.tree_of(&aside.commit, patience)?;
        let mut parents = vec![&*parent];
        parents.extend(about.base.as_deref());
        let commit = self.commit_tree(&made, &parents, &about.message()?, patience)?;
        // The name goes from one to the other in one step.
        self.name_aside(&aside.id, &commit, patience)?;
        Ok(Aside {
            discarded: Some(now),
            commit,
            ..aside
        })
    }

    fn parent_of(&self, aside: &Aside, patience: Patience<'_>) -> Result<String> {
        let args = ["rev-parse", "--verify", &format!("{}^1", aside.commit)];
        let answer = self.repository_call(patience).run(args)?;
        Ok(text(&answer.or(Kind::Io, "read what was set aside")?))
    }

    // Bringing it back

    fn bring_back(
        &mut self,
        id: Option<&Id>,
        before: Vec<Aside>,
        patience: Patience<'_>,
    ) -> Result<BroughtBack> {
        // Somebody has begun with the same, and it is there now.
        if let Some(Changes::Back { id: done }) = &self.finished
            && id.is_none_or(|id| id == done)
            && let Some(aside) = before.into_iter().find(|aside| aside.id == *done)
        {
            return Ok(BroughtBack::Back { aside });
        }
        let aside = self.aside(id, true, patience)?;
        let (state, side) = self.check(patience)?;
        self.refuse_unfit(&state, Of::All, "brought back")?;
        let done = self.put_back(aside, &state, &side, patience);
        if done.is_err() && self.record.moving.is_none() {
            self.clear_index()?;
        }
        done
    }

    fn put_back(
        &mut self,
        aside: Aside,
        state: &State,
        side: &Side,
        patience: Patience<'_>,
    ) -> Result<BroughtBack> {
        let head = state.commit.clone().ok_or_else(busy)?;
        let here = self.tree_of_files(state, Of::All, true, patience)?;
        // Git looks by itself for the commit that both go on from. For these it can only be the one
        // that the changes were made on, whatever has become of the branch.
        let base = self.tree_of(&aside.base, patience)?;
        let theirs = self.tree_of(&aside.commit, patience)?;
        let base = self.commit_tree(&base, &[], "Before", patience)?;
        let ours = self.commit_tree(&here, &[&base], "The folder", patience)?;
        let theirs = self.commit_tree(&theirs, &[&base], "The changes", patience)?;
        let made = match merge(
            &self.call(patience),
            &ours,
            &theirs,
            "bring the changes back",
        )? {
            Merge::Clean(made) => made,
            Merge::Conflict(files) => {
                self.clear_index()?;
                return Ok(BroughtBack::Conflict { aside, files });
            }
        };
        // Never the commit of the folder itself, also if nothing in it was changed: an older Rampe
        // that goes on with this would take the other one for a commit of the person's.
        let from = self.commit_tree(&here, &[&head], "The folder", patience)?;
        let to = self.commit_tree(&made, &[&head, &from], "With the changes", patience)?;
        let moving = Moving {
            from: Some(from),
            to,
            number: side.number(),
            base: self.record.bases.last().cloned().ok_or_else(busy)?,
            again: false,
            head: Some(head),
            changes: Some(Changes::Back {
                id: aside.id.clone(),
            }),
        };
        self.go(moving, patience)?;
        Ok(BroughtBack::Back { aside })
    }

    /// Lets git know of new files that it ignores by now, because somebody has changed that since.
    /// Otherwise nobody would hear of them, and they would never be sent. Whoever calls this has the
    /// lock of the index, and puts the new one in place. Whether there is one.
    pub fn track_ignored(
        &self,
        names: &[&Path],
        admin: &Path,
        index: &Path,
        patience: Patience<'_>,
    ) -> Result<bool> {
        if names.is_empty() {
            return Ok(false);
        }
        // It doesn't take names as they are, and one can begin with a `:`.
        let here: Vec<_> = names.iter().map(|name| Path::new(".").join(name)).collect();
        let ignored = self.call(patience).ask(
            ["--no-literal-pathspecs", "check-ignore", "-z", "--stdin"],
            listed(here.iter().map(PathBuf::as_path)),
        )?;
        // 1 is that it ignores none.
        if ignored.code() == Some(1) {
            return Ok(false);
        }
        let ignored = ignored.or(Kind::Io, "ask what it ignores")?;
        let names = ignored.split(|b| *b == 0);
        let names = names.filter_map(|name| name.strip_prefix(b"./"));
        let names: Vec<&OsStr> = names.map(OsStr::from_bytes).collect();
        copy_index(&admin.join("index"), index)?;
        let call = self.call(patience).without_hooks().apart(Apart {
            admin,
            files: self.dir(),
            index: Some(index),
        });
        for some in names.chunks(200) {
            let args = ["add", "--intent-to-add", "--force", "--"].map(OsStr::new);
            let done = call.run(args.into_iter().chain(some.iter().copied()))?;
            done.or(Kind::Io, "add files that it ignores")?;
        }
        Ok(true)
    }

    // Sending it

    fn send_aside(
        &mut self,
        id: Option<&Id>,
        sending: Sending<'_>,
        patience: Patience<'_>,
    ) -> Result<SentAside> {
        // Nobody pushes by accident what somebody has thrown away.
        let aside = self.aside(id, false, patience)?;
        let parent = self.parent_of(&aside, patience)?;
        self.refuse_large(&aside, sending.large, patience)?;
        let given = sending.message.map(str::trim).filter(|m| !m.is_empty());
        let words = match given.or(aside.words.as_deref()) {
            Some(words) => words.to_owned(),
            None => usual_message(aside.files.iter().map(|file| file.path.clone())),
        };
        check_text("the message", &words, LONGEST)?;
        let call = self.repository_call(patience);
        check_identity(&call)?;
        let made = self.tree_of(&aside.commit, patience)?;
        // Without the commits it was only those.
        let is_new = made != self.tree_of(&parent, patience)?;
        let refs = self.projects.refs(&self.project.name, patience)?;
        let already = self.pushed_before(is_new.then_some(&*made), &parent, patience)?;
        let (side, commit) = match already {
            Some(there) => there,
            None if !is_new => (Side::next(&self.record.branch, refs.names())?, parent),
            None => {
                let words = format!(
                    "{words}\n\nThis was set aside at {}, and is sent as it was then.\n",
                    aside.at.strftime("%Y-%m-%d %H:%M UTC")
                );
                // By the person, and now: whoever looks for what is new goes by that time.
                let args = ["commit-tree", "--no-gpg-sign", "-p", &parent, &made];
                let made = call.ask(args, words.into_bytes())?;
                let commit = text(&made.or(Kind::Io, "commit the changes")?);
                (Side::next(&self.record.branch, refs.names())?, commit)
            }
        };
        self.refuse_inner(&commit, patience)?;
        disk::sync_many(&self.repository, &[])?;
        let side = self.push(side, &commit, refs, Whose::Aside, patience)?;
        self.drop_aside(&aside.id, patience)?;
        Ok(SentAside {
            aside,
            side: side.name(),
            commit,
        })
    }

    /// The side branch at the remote that ends with just these files on top of `parent`, or with
    /// `parent` itself if there are none. Somebody who had pushed it can have been interrupted
    /// before they could write that down, and it needs no second one.
    fn pushed_before(
        &self,
        made: Option<&str>,
        parent: &str,
        patience: Patience<'_>,
    ) -> Result<Option<(Side, String)>> {
        let call = self.repository_call(patience);
        for (name, tip) in self.sides_there(patience)? {
            let Some(side) = Side::parse(&name, &self.record.branch) else {
                continue;
            };
            if !is_commit(&tip) {
                continue;
            }
            let is_same = match made {
                None => tip == parent,
                // One that isn't here isn't ours.
                Some(made) => {
                    let (files, before) = (format!("{tip}^{{tree}}"), format!("{tip}^1"));
                    let read = |what: &str| -> Result<String> {
                        let args = ["rev-parse", "--verify", "--quiet", what];
                        Ok(text(&call.run(args)?.out))
                    };
                    read(&files)? == made && read(&before)? == parent
                }
            };
            if is_same {
                return Ok(Some((side, tip)));
            }
        }
        Ok(None)
    }

    fn refuse_large(&self, aside: &Aside, large: bool, patience: Patience<'_>) -> Result<()> {
        if large {
            return Ok(());
        }
        let sizes = sizes(&self.repository_call(patience), aside)?.into_iter();
        let large: Vec<_> = sizes
            .filter(|(_, size)| *size > LARGE)
            .map(|(path, size)| format!("{} ({})", shown(&path), size_text(size)))
            .collect();
        match large.is_empty() {
            true => Ok(()),
            false => Err(Error::invalid(format!(
                "nothing was sent, because of files over {}: {}. Git keeps them for ever. --large sends them all the same",
                size_text(LARGE),
                large.join(", ")
            ))),
        }
    }

    /// What was set aside with commits that were never sent leaves nothing of them on the side
    /// branch before. It has what was sent of it again.
    pub fn leave_behind(&self, left: &Left, head: &str, patience: Patience<'_>) -> Result<()> {
        let reference = format!("{}{}", super::HEADS, left.side);
        // Only if nobody has gone on there since.
        let call = self.repository_call(patience).without_hooks();
        call.run(["update-ref", &reference, &left.to, head])
            .map(|_| ())
    }
}

/// The files that something set aside has, and their bytes. Not those that it only removes.
fn sizes(call: &Call<'_>, aside: &Aside) -> Result<Vec<(PathBuf, u64)>> {
    let files = differences(call, &aside.base, &aside.commit)?;
    let hash = |object: &Option<Object>| object.as_ref().map(|(_, hash)| hash.clone());
    let files: Vec<_> = files
        .iter()
        .filter_map(|file| Some((file.name.path().to_owned(), hash(&file.after)?)))
        .collect();
    let questions: String = files.iter().map(|(_, hash)| format!("{hash}\n")).collect();
    let args = ["cat-file", "--batch-check=%(objectsize)"];
    let sizes = call.ask(args, questions.into_bytes())?;
    let sizes = text(&sizes.or(Kind::Io, "read what was set aside")?);
    let sizes = sizes.lines().map(|size| size.parse().unwrap_or(0));
    Ok(files.into_iter().map(|(path, _)| path).zip(sizes).collect())
}

/// For the question whether it may go.
pub(super) fn only_here(call: &Call<'_>, aside: &Aside) -> Result<OnlyHere> {
    let sizes = sizes(call, aside)?.into_iter();
    Ok(OnlyHere {
        branch: aside.branch.clone(),
        path: some_of(aside.files.iter().map(|file| file.path.clone())),
        size: sizes.map(|(_, size)| size).sum(),
        repository: false,
        aside: Some(aside.id.clone()),
    })
}
