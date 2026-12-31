//! Changing the files of a worktree as a whole, from one commit to another.
//!
//! Git writes the new files into a directory of Rampe's own next to the worktree. There Rampe
//! looks whether all of them are what they should be, and only then they trade places with the old
//! ones, one after the other. So a git that goes on by itself, a full disk or somebody who presses
//! Ctrl-C leaves the worktree alone, and every file in it is the old one, the new one or
//! somebody's work.
//!
//! Whoever is interrupted in the middle has left a plan with what was there and what comes. The
//! next one goes on from it.
//!
//! What somebody saves meanwhile is merged into the new file. If git can't do that, it goes into a
//! directory next to the worktree, and whoever asked hears of it.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{At, Error, Kind, Result};
use crate::files as disk;
use crate::worktree::as_a_mac_reads;

use super::aside::{Of, copy_index};
use super::git::{Apart, Call, Patience, in_the_way, text};
use super::names::Side;
use super::swap::{self, Found, QUIET, found, put, trade, wait_until_quiet};
use super::tree::{ChangeKind, Changes, Moving, State, Tree, admin_of, check_place, state};
use super::{busy, gone};

/// Files that git gets in one command.
const AT_ONCE: usize = 200;

/// How often somebody can be faster with the same file.
const ATTEMPTS: usize = 20;

/// Larger files are not merged.
const LARGEST_MERGE: u64 = 20_000_000;

const PLAN: &str = "moving.json";

/// What git knows about a file: `100644`, `100755` or `120000`, and the name of what is in it.
pub(super) type Object = (String, String);

/// The name of a file as git has it. It needn't be text.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub(super) struct Name(Vec<u8>);

impl From<Name> for String {
    fn from(name: Name) -> Self {
        hex::encode(name.0)
    }
}

impl TryFrom<String> for Name {
    type Error = hex::FromHexError;

    fn try_from(text: String) -> std::result::Result<Self, Self::Error> {
        hex::decode(text).map(Name)
    }
}

impl Name {
    pub fn path(&self) -> &Path {
        Path::new(OsStr::from_bytes(&self.0))
    }
}

/// A file that the two commits don't have in the same way.
pub(super) struct Differing {
    pub name: Name,
    pub before: Option<Object>,
    pub after: Option<Object>,
}

pub(super) fn is_module(object: &Option<Object>) -> bool {
    object.as_ref().is_some_and(|object| object.0 == "160000")
}

/// What has to be done to one file. With what is in it, as in [`Found::File`].
#[derive(Debug, Serialize, Deserialize)]
struct Step {
    name: Name,
    before: Option<String>,
    after: Option<String>,
    /// It was called this, which is the same name on this disk, because it can't tell upper from
    /// lower case.
    was: Option<Name>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Plan {
    from: Option<String>,
    to: String,
    steps: Vec<Step>,
    /// All files are what they should be. Who changes one of them after that changes the new one.
    is_done: bool,
}

/// What became of a file of somebody's and the new version of it.
enum Merged {
    /// Everything new is in it already.
    Has,
    Both(Vec<u8>),
    /// Both have changed the same, or it is nothing that git merges.
    No,
}

/// What is known of the files that were taken out of the worktree.
#[derive(Default)]
struct Taken {
    /// Where they are, by step.
    files: BTreeMap<usize, Vec<PathBuf>>,
    count: usize,
    /// What Rampe has put together for a step.
    merged: BTreeMap<usize, String>,
    /// Somebody's files that are in one of those.
    done: BTreeSet<(PathBuf, String)>,
}

impl Taken {
    /// What somebody has left who was interrupted.
    fn left_in(old: &Path) -> Result<Self> {
        let mut taken = Taken::default();
        for name in disk::names(old)? {
            let step = name.split('.').next().and_then(|step| step.parse().ok());
            let files = taken.files.entry(step.ok_or_else(busy)?).or_default();
            files.push(old.join(name));
            taken.count += 1;
        }
        Ok(taken)
    }

    /// All that a step can have taken out of the worktree. If it was interrupted, the last one can
    /// still be `new`, where the new file was.
    fn of(&self, step: usize, new: PathBuf) -> Vec<PathBuf> {
        let mut files = self.files.get(&step).cloned().unwrap_or_default();
        files.push(new);
        files
    }
}

/// Git's own lock on the index of a worktree. While Rampe has it, nobody commits, switches or
/// merges there.
struct IndexLock {
    index: PathBuf,
}

/// What Rampe writes into it. Nobody else does, and it is only taken by whoever has the lock of the
/// worktree. So one that is there with this is from a Rampe that was killed.
const MARK: &[u8] = b"rampe";

impl IndexLock {
    fn path(index: &Path) -> PathBuf {
        index.with_file_name("index.lock")
    }

    fn is_ours(path: &Path) -> bool {
        disk::read_small(path, MARK.len() as u64).is_ok_and(|bytes| bytes == MARK)
    }

    fn take(admin: &Path, patience: Patience<'_>) -> Result<Self> {
        let lock = IndexLock {
            index: admin.join("index"),
        };
        let path = Self::path(&lock.index);
        // Whoever uses git in the worktree is done in a moment.
        let end = Instant::now() + patience.lock.min(Duration::from_secs(10));
        loop {
            match fs::File::create_new(&path) {
                Ok(mut file) => {
                    file.write_all(MARK).at(&path)?;
                    return Ok(lock);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    if Self::is_ours(&path) {
                        return Ok(lock);
                    }
                    if Instant::now() >= end || patience.has_stopped() {
                        return Err(Error::busy(in_the_way(&path.display().to_string())));
                    }
                }
                Err(e) => return Err(e).at(&path),
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Puts another index in place.
    fn replace(&self, by: &Path) -> Result<()> {
        let bytes = fs::read(by).at(by)?;
        disk::replace(&self.index, &bytes)
    }

    /// Removes one of a Rampe that was killed.
    fn clear(admin: &Path) {
        let path = Self::path(&admin.join("index"));
        if Self::is_ours(&path) {
            let _ = fs::remove_file(path);
        }
    }
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        if let Some(admin) = self.index.parent() {
            Self::clear(admin);
        }
    }
}

/// Where Rampe has files for a moment. On the same disk as the worktree, and not in it, where an
/// editor would look at them.
pub(super) fn stage_of(dir: &Path) -> PathBuf {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    dir.with_file_name(format!(".{name}.rampe"))
}

/// Where somebody's files go that can't stay in the worktree. No worktree gets such a name.
pub(super) fn kept_of(dir: &Path) -> PathBuf {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    dir.with_file_name(format!("{name} (kept)"))
}

/// All files that are kept next to a worktree.
pub(super) fn kept_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    walk(&kept_of(dir), &mut files);
    files.sort();
    files
}

/// Everything below a directory that is none itself.
pub(super) fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        match entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            true => walk(&entry.path(), files),
            false => files.push(entry.path()),
        }
    }
}

impl Tree<'_> {
    /// Makes the worktree what `to` says, on the side branch with that number. Whoever calls this
    /// has seen that it has no changes. Nothing is changed if a file is in the way that git
    /// doesn't know, also an ignored one.
    pub fn go(&mut self, to: Moving, patience: Patience<'_>) -> Result<()> {
        self.record.moving = Some(to.clone());
        self.save()?;
        let named = match (&to.changes, &to.from) {
            (Some(Changes::Aside { id, .. }), Some(from)) => self.name_aside(id, from, patience),
            (Some(Changes::Back { .. }), _) => self.name_changing(&to.to, patience),
            _ => Ok(()),
        };
        swap::at("named", self.dir());
        let done = named.and_then(|()| self.go_on(true, patience).map(|_| ()));
        // Whatever stopped it that early, nothing has changed in the folder. So the changes are
        // there, and nowhere else.
        if done.is_err() && to.changes.is_some() && self.record.moving.is_some() {
            let has_plan = disk::is_there(&self.home.join(PLAN)).unwrap_or(true);
            if !has_plan {
                // If that doesn't work either, the next command does it.
                let _ = self.call_off(&to, to.start(), patience);
            }
        }
        done
    }

    /// Goes on where somebody was interrupted.
    pub fn settle(&mut self, patience: Patience<'_>) -> Result<()> {
        self.forget_old(patience);
        if let Some(placing) = self.record.placing.take() {
            self.settle_file(placing)?;
            self.save()?;
        }
        if self.record.closing {
            self.reopen()?;
        }
        if check_place(self.dir(), &self.repository).is_err() {
            // There are no files that could be somebody's. Opening makes it anew.
            return Ok(());
        }
        // One that is new has nothing that anybody could take for something else.
        let is_known = |moving: &Moving| moving.from.is_some();
        let is_known = self.record.moving.as_ref().is_some_and(is_known);
        let was_there = self.finished.is_some();
        self.arrived = self.go_on(false, patience)?.filter(|_| is_known);
        self.resumed |= !was_there && self.finished.is_some();
        Ok(())
    }

    /// Does what the note says, or drops it if nothing was changed yet or somebody has gone on
    /// with git. `is_new` is that nobody has begun with it.
    pub fn go_on(&mut self, is_new: bool, patience: Patience<'_>) -> Result<Option<usize>> {
        let admin = admin_of(self.dir(), &self.repository).ok_or_else(busy)?;
        let Some(moving) = self.record.moving.clone() else {
            // Whoever was ended right after the last step has left these.
            IndexLock::clear(&admin);
            self.clear_stage()?;
            return Ok(None);
        };
        // From here on nobody else can change what git knows about the worktree. If this ends with
        // an error, they can again, because it can need them.
        let index = IndexLock::take(&admin, patience)?;
        swap::at("locked", self.dir());
        let state = state(&self.call(patience))?;
        let plan = self.read_plan(&moving)?;
        if let Some(trouble) = state.trouble(&self.record.branch, &self.home) {
            if is_new {
                self.call_off(&moving, None, patience)?;
            }
            return Err(Error::busy(format!("{}: {trouble}", self.dir().display())));
        }
        let side = Side::new(&self.record.branch, moving.number);
        let here = state.head.as_deref();
        let here = here.and_then(|head| Side::parse(head, &self.record.branch));
        let refs = self.projects.refs(&self.project.name, patience)?;
        let tip = refs.local.get(&side.name());
        let head = state.commit.as_ref();
        let stays = moving.stays();
        let is_there = head == Some(&moving.to) && here.as_ref() == Some(&side);
        let has_arrived = is_there && !stays;
        let is_before = head.is_some()
            && head == moving.start()
            && match stays {
                true => here.as_ref() == Some(&side),
                false => {
                    here.is_some() && (tip.is_none() || tip == head || tip == Some(&moving.to))
                }
            };
        if !has_arrived && !is_before {
            if is_new {
                self.call_off(&moving, None, patience)?;
                return Err(busy());
            }
            let has_begun = plan.is_some() || moving.from.is_none();
            self.let_go(moving, plan, &state, here.as_ref(), has_begun, patience)?;
            return Ok(None);
        }
        let mut plan = match plan {
            Some(plan) => plan,
            None if is_new || moving.from.is_none() => {
                match self.prepare(&moving, &admin, patience) {
                    Ok(plan) => plan,
                    Err(e) => {
                        self.clear_stage()?;
                        if moving.from.is_some() {
                            self.call_off(&moving, head, patience)?;
                        }
                        return Err(e);
                    }
                }
            }
            None => {
                // It had changed nothing.
                self.call_off(&moving, head, patience)?;
                return Ok(None);
            }
        };
        if plan.is_done && !has_arrived && !stays && self.has_an_old_one(&plan)? {
            // Somebody has used git to go somewhere else and back, and has the old files again.
            plan.is_done = false;
        }
        // It has begun, so it doesn't stop for anybody.
        let still = AtomicBool::new(false);
        let patience = Patience {
            stop: &still,
            ..patience
        };
        let needs_git = !stays && !(has_arrived && moving.from.is_some());
        let tip = needs_git.then(|| tip.map_or("", String::as_str));
        let done = self.carry_out(&mut plan, &moving, &admin, &index, tip, patience);
        done.map_err(|e| {
            Error::new(
                e.kind,
                format!(
                    "the files of `{}` in {} are not all there: {e}. The next command for it goes on",
                    self.record.branch,
                    self.dir().display()
                ),
            )
        })?;
        if let (Some(Changes::Aside { left, .. }), Some(head)) = (&moving.changes, &moving.head)
            && let Some(left) = left
        {
            self.leave_behind(left, head, patience)?;
        }
        self.record.moving = None;
        self.record.number = moving.number;
        self.got(moving.base);
        self.save()?;
        self.clear_stage()?;
        if let Some(changes) = moving.changes {
            self.clear_index()?;
            if let Changes::Back { id } = &changes {
                // Only now, because all of it is in the folder and on the disk. If this doesn't
                // work, it is in both, and nothing is lost.
                self.drop_aside(id, patience)?;
                self.drop_changing(patience)?;
            }
            self.finished = Some(changes);
        }
        Ok((!stays).then_some(plan.steps.len()))
    }

    /// Drops a change that has changed nothing yet, also for somebody who has stopped it. What
    /// would have been set aside is still in the folder.
    fn call_off(
        &mut self,
        moving: &Moving,
        head: Option<&String>,
        patience: Patience<'_>,
    ) -> Result<()> {
        let still = AtomicBool::new(false);
        let patience = Patience {
            stop: &still,
            ..patience
        };
        match &moving.changes {
            None => {}
            Some(Changes::Aside { id, .. }) => self.drop_aside(id, patience)?,
            Some(Changes::Back { .. }) => self.drop_changing(patience)?,
        }
        self.drop_note(moving, head, patience)
    }

    /// What is done now that somebody had begun before, for whoever has asked for something else.
    pub fn finished_text(&self) -> Option<String> {
        let what = match self.finished.as_ref().filter(|_| self.resumed)? {
            Changes::Aside { .. } => "setting your changes aside",
            Changes::Back { .. } => "bringing your changes back",
        };
        Some(format!("{what} was interrupted before, and is done now"))
    }

    /// Notes that the worktree has this commit of the branch.
    fn got(&mut self, base: String) {
        self.record.bases.retain(|known| *known != base);
        self.record.bases.push(base);
    }

    fn drop_note(
        &mut self,
        moving: &Moving,
        head: Option<&String>,
        patience: Patience<'_>,
    ) -> Result<()> {
        self.record.moving = None;
        if let Some(head) = head
            && self.is_ancestor(&moving.base, head, patience)?
        {
            self.got(moving.base.clone());
        }
        self.save()?;
        self.clear_index()?;
        self.clear_stage()
    }

    /// Somebody has committed or switched since, and that stays. What they have committed can have
    /// files in it that were half way, so [`send`](Tree::send) looks at those.
    fn let_go(
        &mut self,
        moving: Moving,
        plan: Option<Plan>,
        state: &State,
        here: Option<&Side>,
        has_begun: bool,
        patience: Patience<'_>,
    ) -> Result<()> {
        let known = |kind: &ChangeKind| *kind != ChangeKind::Added;
        let changed = state.changed.iter().filter(|(_, kind)| known(kind));
        let changed: Vec<_> = changed.map(|(path, _)| path).collect();
        // If nothing came from the branch, all of it is the person's. And what was set aside still
        // is.
        let stays = moving.stays();
        if !changed.is_empty() && !stays {
            return Err(Error::busy(format!(
                "getting the files of `{}` was interrupted, and somebody has used git in {} since. Rampe can't tell whose changes these are: {}. Commit them with git if they are yours, or take them back with `git restore`",
                self.record.branch,
                self.dir().display(),
                self.named(changed)
            )));
        }
        let taken = Taken::left_in(&self.stage().join("old"))?;
        for (at, step) in plan.iter().flat_map(|plan| plan.steps.iter().enumerate()) {
            for file in taken.of(at, self.new_file(step)) {
                let content = found(&file)?;
                let is_known = |one: &Option<String>| one.as_ref().is_some_and(|c| content.is(c));
                if content != Found::Nothing && !is_known(&step.before) && !is_known(&step.after) {
                    self.set_aside(&file, step.name.path())?;
                }
            }
        }
        if let Some(here) = here {
            self.record.number = here.number();
        }
        if has_begun && !stays {
            self.record.half.push(moving.clone());
        }
        if let Some(Changes::Back { .. }) = &moving.changes {
            self.drop_changing(patience)?;
        }
        self.drop_note(&moving, state.commit.as_ref(), patience)
    }

    // The plan

    fn stage(&self) -> PathBuf {
        stage_of(self.dir())
    }

    /// Where git writes the new files.
    fn new_files(&self) -> PathBuf {
        self.stage().join("new")
    }

    fn new_file(&self, step: &Step) -> PathBuf {
        self.new_files().join(step.name.path())
    }

    fn clear_stage(&self) -> Result<()> {
        let plan = self.home.join(PLAN);
        gone(fs::remove_file(&plan), &plan)?;
        let stage = self.stage();
        gone(disk::remove_tree(&stage), &stage)
    }

    fn read_plan(&self, moving: &Moving) -> Result<Option<Plan>> {
        let path = self.home.join(PLAN);
        if !disk::is_there(&path)? {
            return Ok(None);
        }
        let bytes = fs::read(&path).at(&path)?;
        let plan: Plan = serde_json::from_slice(&bytes)
            .map_err(|e| Error::new(Kind::Io, format!("{}: {e}", path.display())))?;
        Ok((plan.from == moving.from && plan.to == moving.to).then_some(plan))
    }

    fn write_plan(&self, plan: &Plan) -> Result<()> {
        let bytes = serde_json::to_vec(plan)
            .map_err(|e| Error::new(Kind::Io, format!("can't write {PLAN}: {e}")))?;
        disk::replace(&self.home.join(PLAN), &bytes)
    }

    /// Lets git write the files that are other ones in the new commit, and the index that belongs
    /// to them.
    fn write_new(&self, moving: &Moving, admin: &Path, patience: Patience<'_>) -> Result<()> {
        let (stage, files) = (self.stage(), self.new_files());
        gone(disk::remove_tree(&files), &files)?;
        fs::create_dir_all(&files).at(&files)?;
        let index = stage.join("index");
        gone(fs::remove_file(&index), &index)?;
        let now = admin.join("index");
        if moving.from.is_some() && now.exists() {
            // It knows which of the others have not changed.
            copy_index(&now, &index)?;
        }
        let apart = Apart {
            admin,
            files: &files,
            index: Some(&index),
        };
        let call = self.call(patience).without_hooks().apart(apart);
        let from = self.before(moving, patience)?;
        for args in [
            &["read-tree", "--reset", &from][..],
            &["read-tree", "-m", "-u", &from, &moving.to],
        ] {
            call.run(args)?.or(Kind::Io, "write the new files")?;
        }
        // Otherwise a computer that crashes soon after this has empty files with these names, and
        // those would be sent as the person's changes.
        disk::sync_many(&stage, &disk::tree(&stage)?)?;
        if moving.from.is_none() {
            // What git has just made for a new worktree.
            disk::sync_many(admin, &disk::tree(admin)?)?;
            disk::sync_many(self.dir(), &[self.dir().join(".git")])?;
        }
        Ok(())
    }

    /// Puts the `.gitattributes` of a commit next to its new files, those that aren't among them. Git
    /// has written the files by these: their line ends, or what a filter such as that of LFS makes
    /// of them. When it is asked about one of the files, it looks for them only in the directory.
    /// `--attr-source` would do the same, but only since 2.41, and Apple's is older.
    fn write_attributes(&self, commit: &str, patience: Patience<'_>) -> Result<()> {
        let call = self.repository_call(patience);
        let listed = call.run(["ls-tree", "-r", "-z", "--full-tree", commit])?;
        let listed = listed.or(Kind::Io, "look for the rules of the files")?;
        for line in listed.split(|b| *b == 0) {
            // `<mode> blob <hash>`, a tab and the name.
            let Some(at) = line.iter().position(|b| *b == b'\t') else {
                continue;
            };
            let (about, name) = (&line[..at], Path::new(OsStr::from_bytes(&line[at + 1..])));
            let is_file = about.starts_with(b"100");
            if !is_file || name.file_name() != Some(OsStr::new(".gitattributes")) {
                continue;
            }
            let path = self.new_files().join(name);
            if fs::symlink_metadata(&path).is_ok() {
                continue;
            }
            let about = text(about);
            let hash = about.rsplit(' ').next().unwrap_or_default();
            let rules = call.run(["cat-file", "blob", hash])?;
            let rules = rules.or(Kind::Io, "read the rules of the files")?;
            let parent = path.parent().unwrap_or(&path);
            fs::create_dir_all(parent).at(parent)?;
            fs::write(&path, rules).at(&path)?;
        }
        Ok(())
    }

    /// Makes the names of the files survive a crash too, before Rampe forgets that they changed.
    fn sync_names(&self, plan: &Plan) -> Result<()> {
        let mut dirs = BTreeSet::from([self.stage(), self.stage().join("old")]);
        for step in &plan.steps {
            let above = step.name.path().ancestors().skip(1);
            dirs.extend(above.map(|above| self.dir().join(above)));
        }
        for kept in &self.kept {
            let above = kept.ancestors();
            dirs.extend(
                above
                    .take_while(|a| Some(*a) != self.dir().parent())
                    .map(Path::to_owned),
            );
        }
        let top = self.dir().parent().unwrap_or(self.dir());
        disk::sync_many(top, &dirs.into_iter().collect::<Vec<_>>())
    }

    /// The commit before, or an empty tree for a new worktree.
    fn before(&self, moving: &Moving, patience: Patience<'_>) -> Result<String> {
        if let Some(from) = &moving.from {
            return Ok(from.clone());
        }
        // Its name depends on the kind of repository.
        let args = ["hash-object", "-w", "-t", "tree", "--stdin"];
        let answer = self.call(patience).ask(args, Vec::new())?;
        Ok(text(&answer.or(Kind::Io, "write the new files")?))
    }

    /// Everything that can go wrong before a file is touched.
    fn prepare(&self, moving: &Moving, admin: &Path, patience: Patience<'_>) -> Result<Plan> {
        self.clear_stage()?;
        self.write_new(moving, admin, patience)?;
        let differing = self.differing(moving, patience)?;
        let files = self.new_files();
        // On a full disk git ends well with files that are cut off.
        let index = self.stage().join("index");
        let apart = self.call(patience).apart(Apart {
            admin,
            files: &files,
            index: Some(&index),
        });
        let after = differing
            .iter()
            .filter_map(|file| Some((&file.name, file.after.as_ref()?)));
        self.write_attributes(&moving.to, patience)?;
        let bad = not_as_in(&apart, &files, after, &moving.to)?;
        if !bad.is_empty() {
            return Err(Error::new(
                Kind::Io,
                format!(
                    "git could not write all of the new files, so nothing was changed: {}. Is the disk full?",
                    self.named(bad)
                ),
            ));
        }
        let mut steps = self.steps(&differing)?;
        self.refuse_in_the_way(&steps, moving)?;
        for step in &mut steps {
            if step.after.is_some() {
                step.after = content_of(&files, &step.name)?;
            }
            if step.before.is_some() {
                let name = step.was.as_ref().unwrap_or(&step.name);
                step.before = content_of(self.dir(), name)?;
            }
        }
        if let Some(from) = &moving.from {
            // Git can have been told to overlook what somebody does to a file.
            let before = differing
                .iter()
                .filter_map(|file| Some((&file.name, file.before.as_ref()?)));
            let bad = not_as_in(&self.call(patience), self.dir(), before, from)?;
            // And all of it is as it was a moment ago.
            let state = state(&self.call(patience))?;
            match &moving.changes {
                None => self.refuse_changes(&state)?,
                Some(changes) => {
                    self.refuse_newer(&state, from, changes, &differing, patience)?;
                }
            }
            if !bad.is_empty() {
                return Err(Error::busy(format!(
                    "these files are not as they were committed, although git says nothing about that: {}. Somebody can have told it to overlook them, with `git update-index`",
                    self.named(bad)
                )));
            }
        }
        let plan = Plan {
            from: moving.from.clone(),
            to: moving.to.clone(),
            steps,
            is_done: false,
        };
        self.write_plan(&plan)?;
        swap::at("planned", self.dir());
        Ok(plan)
    }

    /// Fails if the files of the person's aren't those any more that were put into a commit.
    fn refuse_newer(
        &self,
        state: &State,
        from: &str,
        changes: &Changes,
        differing: &[Differing],
        patience: Patience<'_>,
    ) -> Result<()> {
        let some: Vec<_>;
        let of = match changes {
            Changes::Aside { all: false, .. } => {
                let names: BTreeSet<&Path> = differing.iter().map(|f| f.name.path()).collect();
                let changed = state.changed.iter();
                some = changed
                    .filter(|(path, _)| names.contains(path.as_path()))
                    .cloned()
                    .collect();
                Of::Some(&some)
            }
            _ => Of::All,
        };
        if self.tree_of_files(state, of, false, patience)? == self.tree_of(from, patience)? {
            return Ok(());
        }
        Err(Error::busy(format!(
            "somebody has just changed something in {}, so nothing was done there. Try again",
            self.dir().display()
        )))
    }

    fn differing(&self, moving: &Moving, patience: Patience<'_>) -> Result<Vec<Differing>> {
        let call = self.call(patience);
        let from = self.before(moving, patience)?;
        let mut files = Vec::new();
        for mut file in differences(&call, &from, &moving.to)? {
            // Submodules are left alone.
            for side in [&mut file.before, &mut file.after] {
                if is_module(side) {
                    *side = None;
                }
            }
            if file.before.is_some() || file.after.is_some() {
                files.push(file);
            }
        }
        Ok(files)
    }

    /// A step for each file, those first that only go. `Look.txt` that goes and `look.txt` that
    /// comes are one file for the usual disk of a Mac, and one step.
    fn steps(&self, files: &[Differing]) -> Result<Vec<Step>> {
        let folded = |name: &Name| as_a_mac_reads(&String::from_utf8_lossy(&name.0));
        let which = |name: &Name| {
            let meta = fs::symlink_metadata(self.dir().join(name.path())).ok()?;
            Some((meta.dev(), meta.ino()))
        };
        let going = files.iter().filter(|file| file.after.is_none());
        let going: BTreeMap<String, &Name> =
            going.map(|file| (folded(&file.name), &file.name)).collect();
        let mut joined = BTreeSet::new();
        let mut steps = Vec::new();
        for file in files.iter().filter(|file| file.after.is_some()) {
            let old = going.get(&folded(&file.name)).copied();
            let is_one = |old: &&Name| {
                file.before.is_none() && which(old).is_some() && which(old) == which(&file.name)
            };
            let was = old.filter(is_one);
            joined.extend(was);
            steps.push(Step {
                name: file.name.clone(),
                before: (file.before.is_some() || was.is_some()).then(String::new),
                after: Some(String::new()),
                was: was.cloned(),
            });
        }
        let gone = files.iter().filter(|file| file.after.is_none());
        let gone = gone.filter(|file| !joined.contains(&file.name));
        let gone = gone.map(|file| Step {
            name: file.name.clone(),
            before: Some(String::new()),
            after: None,
            was: None,
        });
        Ok(gone.chain(steps).collect())
    }

    /// Fails if something is where a new file comes, and it isn't one that goes.
    fn refuse_in_the_way(&self, steps: &[Step], moving: &Moving) -> Result<()> {
        let goes = steps.iter().filter(|step| step.before.is_some());
        let goes: BTreeSet<&Path> = goes
            .map(|step| step.was.as_ref().unwrap_or(&step.name).path())
            .collect();
        let mut found = BTreeSet::new();
        for step in steps.iter().filter(|step| step.before.is_none()) {
            let name = step.name.path();
            for above in name.ancestors() {
                if above.as_os_str().is_empty() || goes.contains(above) {
                    continue;
                }
                let path = self.dir().join(above);
                match fs::symlink_metadata(&path) {
                    Ok(meta) if !meta.is_dir() => {
                        found.insert(above.to_owned());
                    }
                    Ok(_) if above == name => {
                        let mut files = Vec::new();
                        walk(&path, &mut files);
                        let inside = files.iter().map(|file| self.inside(file));
                        found.extend(inside.filter(|f| !goes.contains(f)).map(Path::to_owned));
                    }
                    _ => {}
                }
            }
        }
        if found.is_empty() {
            return Ok(());
        }
        let what = match moving.stays() {
            true => "this brings",
            false => "the new commits bring",
        };
        Err(Error::busy(format!(
            "{what} files where others are that git ignores or doesn't know: {}. Nothing was changed. Move them somewhere else, and try again",
            self.named(&found)
        )))
    }

    // The files

    fn carry_out(
        &mut self,
        plan: &mut Plan,
        moving: &Moving,
        admin: &Path,
        index: &IndexLock,
        tip: Option<&str>,
        patience: Patience<'_>,
    ) -> Result<()> {
        let old = self.stage().join("old");
        let mut taken = Taken::left_in(&old)?;
        if !plan.is_done {
            fs::create_dir_all(&old).at(&old)?;
            if !self.has_all_new(plan, &mut taken)? {
                self.write_new(moving, admin, patience)?;
            }
            for (at, step) in plan.steps.iter().enumerate() {
                match step.after.is_some() {
                    true => self.bring(at, step, moving, &mut taken, patience)?,
                    false => self.take_away(at, step, &mut taken)?,
                }
            }
            self.make_modules(moving, patience)?;
            self.sync_names(plan)?;
            plan.is_done = true;
            self.write_plan(plan)?;
        }
        swap::at("changed", self.dir());
        if let Some(tip) = tip {
            let new = self.stage().join("index");
            let apart = Apart {
                admin,
                files: self.dir(),
                index: Some(&new),
            };
            // So that git needn't read the new files at every look. It ends badly if somebody has
            // changed one, and that is no error.
            let call = self.call(patience).apart(apart);
            call.run(["update-index", "-q", "--refresh"])?;
            index.replace(&new)?;
            let reference = Side::new(&self.record.branch, moving.number).reference();
            let call = self.call(patience);
            for args in [
                // Only from where it was when Rampe looked. Without a name that means nowhere.
                &["update-ref", &reference, &moving.to, tip][..],
                &["symbolic-ref", "HEAD", &reference],
            ] {
                call.run(args)?.or(Kind::Io, "go to the new commit")?;
            }
        }
        if moving.stays() {
            self.finish_index(plan, moving, admin, index, patience)?;
        }
        // Somebody can have had an old file open and still be at it.
        std::thread::sleep(QUIET);
        for (at, step) in plan.steps.iter().enumerate() {
            self.look_after(at, step, moving, &mut taken, patience)?;
        }
        self.sync_names(plan)
    }

    /// What git's index says once only files have changed. What the person has in it for other files
    /// stays.
    fn finish_index(
        &self,
        plan: &Plan,
        moving: &Moving,
        admin: &Path,
        index: &IndexLock,
        patience: Patience<'_>,
    ) -> Result<()> {
        let mut new = self.stage().join("index");
        match &moving.changes {
            // The one that git has made with the files is what it has to be.
            None | Some(Changes::Aside { all: true, .. }) => {}
            Some(Changes::Aside { .. }) => {
                new = self.stage().join("index of some");
                copy_index(&admin.join("index"), &new)?;
                let mut lines = Vec::new();
                for file in self.differing(moving, patience)? {
                    let nothing = || ("0".to_owned(), "0".repeat(moving.to.len()));
                    let (mode, hash) = file.after.unwrap_or_else(nothing);
                    lines.extend(format!("{mode} {hash}\t").into_bytes());
                    lines.extend(&file.name.0);
                    lines.push(0);
                }
                let call = self.call(patience).without_hooks().apart(Apart {
                    admin,
                    files: self.dir(),
                    index: Some(&new),
                });
                let done = call.ask(["update-index", "-z", "--index-info"], lines)?;
                done.or(Kind::Io, "write down which files it knows")?;
            }
            Some(Changes::Back { .. }) => {
                new = self.stage().join("index of some");
                let steps = plan.steps.iter();
                let added = steps.filter(|step| step.before.is_none() && step.after.is_some());
                let added: Vec<_> = added.map(|step| step.name.path()).collect();
                if !self.track_ignored(&added, admin, &new, patience)? {
                    return Ok(());
                }
            }
        }
        let call = self.call(patience).without_hooks().apart(Apart {
            admin,
            files: self.dir(),
            index: Some(&new),
        });
        call.run(["update-index", "-q", "--refresh"])?;
        index.replace(&new)
    }

    /// Whether a file is as it was before.
    fn has_an_old_one(&self, plan: &Plan) -> Result<bool> {
        for step in &plan.steps {
            let now = self.found(step.was.as_ref().unwrap_or(&step.name))?;
            let is_old = match &step.before {
                Some(before) => now.is(before),
                None => now == Found::Nothing,
            };
            if is_old {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether git's new files are there for all that is still to be done. Who was interrupted
    /// while two files traded places has left the old one there.
    fn has_all_new(&self, plan: &Plan, taken: &mut Taken) -> Result<bool> {
        let mut has_all = self.stage().join("index").exists();
        for (at, step) in plan.steps.iter().enumerate() {
            let Some(after) = &step.after else { continue };
            let new = self.new_file(step);
            let content = found(&new)?;
            if content.is(after) {
                continue;
            }
            if content != Found::Nothing {
                fs::rename(&new, self.keep(at, taken)).at(&new)?;
            }
            has_all = has_all && self.found(&step.name)?.is(after);
        }
        Ok(has_all)
    }

    /// What is in the worktree under this name. Nothing if a link leads to it.
    fn found(&self, name: &Name) -> Result<Found> {
        let mut above = PathBuf::new();
        let parent = name.path().parent().unwrap_or(Path::new(""));
        for part in parent.components() {
            above.push(part);
            let meta = fs::symlink_metadata(self.dir().join(&above));
            if !meta.is_ok_and(|meta| meta.is_dir()) {
                return Ok(Found::Nothing);
            }
        }
        found(&self.dir().join(name.path()))
    }

    /// Puts the new version of a file in its place.
    fn bring(
        &mut self,
        at: usize,
        step: &Step,
        moving: &Moving,
        taken: &mut Taken,
        patience: Patience<'_>,
    ) -> Result<()> {
        let new = self.new_file(step);
        let here = self.dir().join(step.name.path());
        let after = step.after.as_deref().unwrap_or_default();
        for _ in 0..ATTEMPTS {
            let now = self.found(&step.name)?;
            swap::at("before", &here);
            if step.was.is_some() && now != Found::Nothing && !has_this_name(&here) {
                let keep = self.keep(at, taken);
                fs::rename(&here, &keep).at(&here)?;
                put(&keep, &here)?;
                continue;
            }
            match &now {
                now if now.is(after) => return Ok(()),
                Found::Nothing => {
                    self.clear_the_way(step.name.path())?;
                    let parent = here.parent().unwrap_or(self.dir());
                    fs::create_dir_all(parent).at(parent)?;
                    if put(&new, &here)? {
                        return Ok(());
                    }
                }
                Found::File(content) if Some(content) == step.before.as_ref() => {
                    if trade(&new, &here, &self.keep(at, taken))? {
                        return Ok(());
                    }
                }
                // Somebody's own that can't be merged goes to where they find it, once the new one
                // has its place. It is never missing in between, where the disk can trade them: a
                // commit by hand would take that for a deletion.
                Found::File(content) if content.starts_with("l:") => {
                    if trade(&new, &here, &self.keep(at, taken))? {
                        return Ok(());
                    }
                }
                Found::File(content) => {
                    wait_until_quiet(&here);
                    let mine = self.stage().join("mine");
                    let _ = fs::copy(&here, &mine);
                    if found(&here)? != now || !found(&mine)?.is(content) {
                        continue;
                    }
                    match self.merge(step, &mine, None, moving, patience)? {
                        Merged::Has => return Ok(()),
                        Merged::Both(bytes) => {
                            let keep = self.put_merged(at, step, &bytes, content, taken)?;
                            if let Some(keep) = keep {
                                taken.done.insert((keep, content.clone()));
                                return Ok(());
                            }
                        }
                        Merged::No => {
                            if trade(&new, &here, &self.keep(at, taken))? {
                                return Ok(());
                            }
                        }
                    }
                }
                Found::Other => {
                    // Directories that nothing is in are nobody's work.
                    disk::remove_empty(&here);
                    if found(&here)? != Found::Nothing {
                        self.set_aside(&here, step.name.path())?;
                    }
                }
            }
        }
        Err(Error::busy(format!(
            "somebody writes {} again and again",
            here.display()
        )))
    }

    fn take_away(&mut self, at: usize, step: &Step, taken: &mut Taken) -> Result<()> {
        let here = self.dir().join(step.name.path());
        swap::at("before", &here);
        if !matches!(self.found(&step.name)?, Found::File(_)) {
            return Ok(());
        }
        let keep = self.keep(at, taken);
        if let Err(e) = fs::rename(&here, &keep)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e).at(&here);
        }
        let above = here.ancestors().skip(1);
        for dir in above.take_while(|dir| *dir != self.dir()) {
            if fs::remove_dir(dir).is_err() {
                break;
            }
        }
        Ok(())
    }

    /// A free name for something that a step takes out of the worktree.
    fn keep(&self, at: usize, taken: &mut Taken) -> PathBuf {
        let old = self.stage().join("old");
        loop {
            taken.count += 1;
            let path = old.join(format!("{at}.{}", taken.count));
            if fs::symlink_metadata(&path).is_err() {
                taken.files.entry(at).or_default().push(path.clone());
                return path;
            }
        }
    }

    /// Looks once more at what a step took out of the worktree. If somebody has saved into it, that
    /// goes into the new file, or to where the person finds it.
    fn look_after(
        &mut self,
        at: usize,
        step: &Step,
        moving: &Moving,
        taken: &mut Taken,
        patience: Patience<'_>,
    ) -> Result<()> {
        let here = self.dir().join(step.name.path());
        let is_known = |content: &Found| {
            let mut known = step.before.iter().chain(&step.after);
            known.any(|one| content.is(one))
        };
        for _ in 0..ATTEMPTS {
            swap::at("after", &here);
            let mut left = Vec::new();
            for file in taken.of(at, self.new_file(step)) {
                let content = found(&file)?;
                let Found::File(name) = &content else {
                    continue;
                };
                if is_known(&content) || taken.done.contains(&(file.clone(), name.clone())) {
                    gone(fs::remove_file(&file), &file)?;
                } else {
                    left.push((file, name.clone()));
                }
            }
            if left.is_empty() {
                return Ok(());
            }
            for (file, content) in left {
                wait_until_quiet(&file);
                if !found(&file)?.is(&content) {
                    continue;
                }
                let now = self.found(&step.name)?;
                if now.is(&content) {
                    taken.done.insert((file, content));
                    continue;
                }
                // Whatever is there is what Rampe has put there. Something of somebody's can be in
                // that already, from another file that they have saved.
                let merged = taken.merged.get(&at).filter(|merged| now.is(merged));
                let is_ours =
                    merged.is_some() || step.after.as_ref().is_some_and(|after| now.is(after));
                let merged = merged.map(String::as_str);
                let bytes = match self.merge(step, &file, merged, moving, patience)? {
                    // It was done before an interruption.
                    Merged::Both(bytes) if fs::read(&here).is_ok_and(|now| now == bytes) => {
                        taken.done.insert((file, content));
                        continue;
                    }
                    Merged::Both(bytes) if is_ours => bytes,
                    Merged::Has if is_ours => fs::read(&file).at(&file)?,
                    _ => {
                        self.set_aside(&file, step.name.path())?;
                        continue;
                    }
                };
                let keep = self.put_merged(at, step, &bytes, &content, taken)?;
                if let Some(keep) = keep {
                    if let Found::File(before) = now {
                        taken.done.insert((keep, before));
                    }
                    taken.done.insert((file, content));
                }
            }
        }
        Err(Error::busy(format!(
            "somebody writes {} again and again",
            here.display()
        )))
    }

    /// Merges a file of somebody's, which was made from the old version, with the new one. Or with
    /// what is in the worktree, if that is what was `merged` before.
    fn merge(
        &self,
        step: &Step,
        mine: &Path,
        merged: Option<&str>,
        moving: &Moving,
        patience: Patience<'_>,
    ) -> Result<Merged> {
        let (Some(before), Some(after), Some(from)) = (&step.before, &step.after, &moving.from)
        else {
            return Ok(Merged::No);
        };
        let is_link = |content: &str| content.starts_with("l:");
        let meta = fs::symlink_metadata(mine).at(mine)?;
        if is_link(before) || is_link(after) || !meta.is_file() || meta.len() > LARGEST_MERGE {
            return Ok(Merged::No);
        }
        let call = self.call(patience);
        // Somebody can have said that lines mean nothing in it.
        let args = ["check-attr", "-z", "merge", "--"].map(OsStr::new);
        let said = call.run(args.into_iter().chain([step.name.path().as_os_str()]))?;
        let said = said.or(Kind::Io, "ask how to merge a file")?;
        let how = said.split(|b| *b == 0).nth(2).unwrap_or_default();
        if !matches!(how, b"unspecified" | b"set" | b"text") {
            return Ok(Merged::No);
        }
        let was = step.was.as_ref().unwrap_or(&step.name);
        let stage = self.stage();
        let mut files = Vec::new();
        for (file, commit, name, content) in [
            ("base", from, was, before),
            ("theirs", &moving.to, &step.name, after),
        ] {
            let object = [commit.as_bytes(), b":", &name.0].concat();
            let args = ["cat-file", "--filters"].map(OsStr::new);
            let answer = call.run(args.into_iter().chain([OsStr::from_bytes(&object)]))?;
            let path = stage.join(file);
            fs::write(&path, answer.out).at(&path)?;
            // The part before the hash says whether it is a program.
            if !found(&path)?.is(&content.replacen("x:", "f:", 1)) {
                return Ok(Merged::No);
            }
            files.push(path);
        }
        if let Some(merged) = merged {
            let theirs = stage.join("theirs");
            fs::copy(self.dir().join(step.name.path()), &theirs).at(&theirs)?;
            if !found(&theirs)?.is(merged) {
                return Ok(Merged::No);
            }
        }
        let args = ["merge-file", "-p", "--"].map(OsStr::new);
        let args = args
            .into_iter()
            .chain([mine.as_os_str()])
            .chain(files.iter().map(|path| path.as_os_str()));
        let answer = call.run(args)?;
        for file in files {
            fs::remove_file(&file).at(&file)?;
        }
        if answer.code() != Some(0) {
            return Ok(Merged::No);
        }
        Ok(match answer.out == fs::read(mine).at(mine)? {
            true => Merged::Has,
            false => Merged::Both(answer.out),
        })
    }

    /// Puts what was merged with `mine` in the place of what is there. Where that is now, or
    /// nothing if there was no file any more.
    fn put_merged(
        &self,
        at: usize,
        step: &Step,
        bytes: &[u8],
        mine: &str,
        taken: &mut Taken,
    ) -> Result<Option<PathBuf>> {
        let here = self.dir().join(step.name.path());
        // Nobody may take one that is cut off for a file of somebody's.
        let half = self.stage().join("merged");
        disk::write_synced(&half, bytes)?;
        let is_program = |content: &Option<String>| content.as_deref().map(|c| c.starts_with("x:"));
        let is_program = is_program(&step.after) == Some(true)
            || (mine.starts_with("x:") && is_program(&step.before) == Some(false));
        let mode = if is_program { 0o755 } else { 0o644 };
        fs::set_permissions(&half, fs::Permissions::from_mode(mode)).at(&half)?;
        let content = found(&half)?;
        let new = self.keep(at, taken);
        fs::rename(&half, &new).at(&new)?;
        swap::at("merged", &here);
        let keep = self.keep(at, taken);
        if !trade(&new, &here, &keep)? {
            gone(fs::remove_file(&new), &new)?;
            return Ok(None);
        }
        if let Found::File(content) = content {
            taken.merged.insert(at, content);
        }
        Ok(Some(keep))
    }

    /// Whatever is a file, or leads somewhere else, where a directory has to be.
    fn clear_the_way(&mut self, name: &Path) -> Result<()> {
        let mut above = PathBuf::new();
        for part in name.parent().unwrap_or(Path::new("")).components() {
            above.push(part);
            let path = self.dir().join(&above);
            if fs::symlink_metadata(&path).is_ok_and(|meta| !meta.is_dir()) {
                self.set_aside(&path, &above)?;
            }
        }
        Ok(())
    }

    /// Moves something of somebody's next to the worktree, under the name that it had there.
    pub fn set_aside(&mut self, path: &Path, name: &Path) -> Result<()> {
        wait_until_quiet(path);
        let top = kept_of(self.dir());
        for number in 1.. {
            // The first ones have the names that they had. Those after them go into a directory
            // with a number.
            let to = match number {
                1 => top.join(name),
                n => top.join(n.to_string()).join(name),
            };
            let parent = to.parent().unwrap_or(&top);
            match fs::create_dir_all(parent) {
                Err(e) if number > 1000 => return Err(e).at(parent),
                Err(_) => continue,
                Ok(()) => {}
            }
            if fs::symlink_metadata(path).is_err() {
                // Whoever saved it has removed it again.
                break;
            }
            if put(path, &to)? {
                self.kept.push(to);
                break;
            }
        }
        Ok(())
    }

    /// Git has a directory for each submodule, also if nobody has set it up.
    fn make_modules(&self, moving: &Moving, patience: Patience<'_>) -> Result<()> {
        let from = self.before(moving, patience)?;
        for file in differences(&self.call(patience), &from, &moving.to)? {
            let path = self.dir().join(file.name.path());
            // If something else is there, git says so.
            match (is_module(&file.before), is_module(&file.after)) {
                (_, true) => drop(fs::create_dir_all(&path)),
                (true, false) => drop(fs::remove_dir(&path)),
                _ => {}
            }
        }
        Ok(())
    }
}

/// Whether a file has this name, also where another case is the same.
fn has_this_name(path: &Path) -> bool {
    let entries = path.parent().and_then(|dir| fs::read_dir(dir).ok());
    let mut names = entries.into_iter().flatten().flatten();
    names.any(|entry| Some(entry.file_name().as_os_str()) == path.file_name())
}

fn content_of(dir: &Path, name: &Name) -> Result<Option<String>> {
    match found(&dir.join(name.path()))? {
        Found::File(content) => Ok(Some(content)),
        // What was just looked at.
        _ => Err(busy()),
    }
}

/// All that two commits don't have in the same way.
pub(super) fn differences(call: &Call<'_>, from: &str, to: &str) -> Result<Vec<Differing>> {
    let args = ["diff-tree", "-r", "-z", "--no-renames", "--raw"];
    let args = args.into_iter().chain(["--no-abbrev", from, to]);
    let out = call.run(args)?.or(Kind::Io, "compare two commits")?;
    let parts: Vec<&[u8]> = out.split(|b| *b == 0).collect();
    let mut files = Vec::new();
    for &[about, name] in parts.as_chunks::<2>().0 {
        // `:<mode> <mode> <hash> <hash> <letter>`
        let about = String::from_utf8_lossy(about);
        let about: Vec<_> = about.trim_start_matches(':').split(' ').collect();
        let [mode, new_mode, hash, new_hash, _] = about[..] else {
            return Err(Error::new(
                Kind::Io,
                "git compares in a way that this Rampe doesn't know",
            ));
        };
        let object =
            |mode: &str, hash: &str| (mode != "000000").then(|| (mode.to_owned(), hash.to_owned()));
        files.push(Differing {
            name: Name(name.to_owned()),
            before: object(mode, hash),
            after: object(new_mode, new_hash),
        });
    }
    Ok(files)
}

/// What git calls the content of these files in a directory. None for one that isn't there.
pub(super) fn hashes(call: &Call<'_>, dir: &Path, names: &[&Path]) -> Result<Vec<Option<String>>> {
    let mut found = vec![None; names.len()];
    let mut plain = Vec::new();
    for (at, name) in names.iter().enumerate() {
        let path = dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_symlink() => {
                let target = fs::read_link(&path).at(&path)?;
                let target = target.as_os_str().as_bytes().to_vec();
                let answer = call.ask(["hash-object", "--stdin"], target)?;
                found[at] = Some(text(&answer.or(Kind::Io, "read a link")?));
            }
            Ok(meta) if meta.is_file() => plain.push(at),
            _ => {}
        }
    }
    for some in plain.chunks(AT_ONCE) {
        let args = ["hash-object", "--"].map(OsStr::new).into_iter();
        let answer = call.run(args.chain(some.iter().map(|at| names[*at].as_os_str())))?;
        let out = text(&answer.or(Kind::Io, "read the files")?);
        for (at, hash) in some.iter().zip(out.lines()) {
            found[*at] = Some(hash.to_owned());
        }
    }
    Ok(found)
}

/// The files that are not what a commit has.
fn not_as_in<'n>(
    call: &Call<'_>,
    dir: &Path,
    files: impl Iterator<Item = (&'n Name, &'n Object)>,
    commit: &str,
) -> Result<Vec<PathBuf>> {
    let files: Vec<_> = files.collect();
    let names: Vec<&Path> = files.iter().map(|(name, _)| name.path()).collect();
    let mut bad = Vec::new();
    for ((name, (_, wanted)), hash) in files.iter().zip(hashes(call, dir, &names)?) {
        if hash.as_ref() == Some(wanted) {
            continue;
        }
        // Some would be another one if somebody committed them, such as one with line ends that
        // git would change. Then it has to be byte for byte what git writes for it.
        let mut object = OsString::from(format!("{commit}:"));
        object.push(name.path());
        let args = ["cat-file", "--filters"].map(OsStr::new);
        let answer = call.run(args.into_iter().chain([object.as_os_str()]))?;
        let path = dir.join(name.path());
        let is_it = hash.is_some()
            && answer.is_success()
            && fs::read(&path).is_ok_and(|bytes| bytes == answer.out);
        if !is_it {
            bad.push(name.path().to_owned());
        }
    }
    Ok(bad)
}
