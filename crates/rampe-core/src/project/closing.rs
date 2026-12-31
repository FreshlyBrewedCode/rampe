//! Removing a worktree.
//!
//! First Rampe looks whether anything in it would be lost. Then the whole directory gets another
//! name in one step, where no program finds it any more, and Rampe looks again. What somebody has
//! saved in between brings it back. So nothing is ever removed that nobody has looked at, and what
//! is in the old place after that is new.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::{At, Error, Kind, Result};
use crate::files as disk;
use crate::model::{Id, size_text};

use super::aside::{self, Aside};
use super::files::hash_of;
use super::git::{Apart, Call, Patience, text};
use super::moving::{hashes, kept_files, stage_of};
use super::names::Side;
use super::swap::{self, QUIET, put};
use super::tree::{Record, State, Tree, admin_of, check_place, some_of, state};
use super::{Project, Projects, busy, gone, not_open};

/// What came of closing a worktree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Closed {
    pub branch: String,
    pub dir: PathBuf,
    /// Not if the directory was gone before. Somebody can have moved it somewhere else.
    pub was_there: bool,
    /// What was only here and what went with it. A directory with nothing else in it is one name.
    pub ignored: Vec<String>,
    /// What somebody has saved in the same place since. It is still there.
    pub saved_since: Vec<String>,
    /// Files of the person's next to it, see [`Worktree::kept`](super::Worktree::kept).
    pub kept: Vec<PathBuf>,
    /// What was set aside and went with it.
    pub aside: Vec<Aside>,
}

/// Something in a worktree that isn't sent and goes when it is closed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct OnlyHere {
    pub branch: String,
    /// A directory with nothing else in it is one name.
    pub path: String,
    pub size: u64,
    /// It is a repository of its own, whose commits are all at its own remote. Otherwise it is
    /// something that git ignores.
    pub repository: bool,
    /// It is something that was set aside or discarded and never sent, and this is its id. It isn't
    /// in the worktree, and `path` has the names of some of its files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aside: Option<Id>,
}

/// What a person has said may go.
#[derive(Clone, Copy, Debug)]
pub enum Agreed<'a> {
    /// These, which they were shown.
    To(&'a [OnlyHere]),
    /// Whatever it is.
    ToAll,
}

impl Agreed<'_> {
    fn allows(&self, one: &OnlyHere) -> bool {
        match self {
            Agreed::ToAll => true,
            Agreed::To(some) => some
                .iter()
                .any(|a| (&a.branch, &a.path, &a.aside) == (&one.branch, &one.path, &one.aside)),
        }
    }

    /// Fails if something would go that nobody has agreed to.
    pub(super) fn check(&self, tree: &Tree<'_>, all: &[OnlyHere]) -> Result<()> {
        let named = |some: &[&OnlyHere]| tree.named(some.iter().map(|one| &one.path));
        self.check_as(
            &format!("`{}` was not closed", tree.record.branch),
            all,
            named,
        )
    }

    fn check_as(
        &self,
        what: &str,
        all: &[OnlyHere],
        named: impl Fn(&[&OnlyHere]) -> String,
    ) -> Result<()> {
        let new: Vec<_> = all.iter().filter(|one| !self.allows(one)).collect();
        if new.is_empty() {
            return Ok(());
        }
        Err(Error::busy(format!(
            "{what}, because something would go with it that nobody has agreed to: {}",
            by_kind(&new, named)
        )))
    }
}

/// `drawing.psd (60 MB), out (1.2 GB)`, for a question.
pub fn described(all: &[OnlyHere]) -> String {
    let one = |one: &OnlyHere| format!("{} ({})", one.path, size_text(one.size));
    all.iter().map(one).collect::<Vec<_>>().join(", ")
}

/// What goes with a worktree and why it wasn't sent, for a question. With names and sizes.
pub fn going_text(all: &[OnlyHere]) -> String {
    let sizes = |some: &[&OnlyHere]| {
        let some: Vec<_> = some.iter().map(|one| (*one).clone()).collect();
        described(&some)
    };
    by_kind(&all.iter().collect::<Vec<_>>(), sizes)
}

fn by_kind(all: &[&OnlyHere], named: impl Fn(&[&OnlyHere]) -> String) -> String {
    let (aside, others): (Vec<_>, Vec<&OnlyHere>) =
        all.iter().copied().partition(|one| one.aside.is_some());
    let (repositories, ignored): (Vec<_>, Vec<_>) =
        others.into_iter().partition(|one| one.repository);
    let mut texts = Vec::new();
    if !ignored.is_empty() {
        let names = named(&ignored);
        texts.push(format!(
            "git ignores this, so it was never sent and is only here: {names}"
        ));
    }
    if !repositories.is_empty() {
        let names = named(&repositories);
        texts.push(match repositories.len() {
            1 => format!(
                "this is a repository of its own, whose commits are all at its own remote: {names}"
            ),
            _ => format!(
                "these are repositories of their own, whose commits are all at their own remotes: {names}"
            ),
        });
    }
    if !aside.is_empty() {
        let names = named(&aside);
        texts.push(format!(
            "this was set aside or discarded and never sent, so it is only here: {names}"
        ));
    }
    texts.join(". And ")
}

impl Projects {
    /// What git ignores in a worktree and Rampe hasn't put there. It isn't sent.
    pub fn only_here(
        &self,
        name: &Id,
        branch: &str,
        patience: Patience<'_>,
    ) -> Result<Vec<OnlyHere>> {
        let project = self.get(name)?;
        let record = Record::read(&self.tree_home(name, branch))?;
        let record = record.ok_or_else(|| not_open(&project, branch))?;
        if check_place(&record.dir, &self.repository(name)).is_err() {
            return Ok(Vec::new());
        }
        let call = self.git.nowhere(patience).in_tree(&record.dir);
        ignored(&call, &record.dir, &record)
    }

    /// Whether a worktree can be closed, or all of a project can be removed. Fails for the same
    /// reasons as that does. Returns what would go and is nowhere else, for a question.
    pub fn before_closing(
        &self,
        name: &Id,
        branch: Option<&str>,
        patience: Patience<'_>,
    ) -> Result<Vec<OnlyHere>> {
        let project = self.get(name)?;
        let branches = match branch {
            Some(branch) => vec![branch.to_owned()],
            None => self.open_branches(name)?,
        };
        let mut all = Vec::new();
        for branch in branches {
            // Nobody has to be asked about one that is as good as closed.
            let record = Record::read(&self.tree_home(name, &branch))?;
            if !record.is_some_and(|record| record.closed) {
                let mut tree = self.hold_tree(&project, &branch, patience)?;
                all.extend(tree.check_closable(patience)?);
            }
        }
        if branch.is_none() {
            all.extend(self.rest(name, patience)?);
        }
        Ok(all)
    }

    /// The same for a folder whose changes somebody wants to discard and then close it: what goes
    /// besides them. So a question can name all of it at once, before anything is done. Whoever
    /// agrees has the changes discarded with [`set_aside`](Projects::set_aside) first.
    pub fn before_discarding_and_closing(
        &self,
        name: &Id,
        branch: &str,
        patience: Patience<'_>,
    ) -> Result<Vec<OnlyHere>> {
        let project = self.get(name)?;
        let mut tree = self.hold_tree(&project, branch, patience)?;
        tree.check_closable_but(true, patience)
    }

    /// What only goes with all of a project: what was discarded and can still be brought back, and
    /// what was set aside in a folder that an older Rampe has removed.
    fn rest(&self, name: &Id, patience: Patience<'_>) -> Result<Vec<OnlyHere>> {
        let open = self.open_branches(name)?;
        let all = self.asides(name, patience)?.into_iter();
        let all = all.filter(|one| one.discarded.is_some() || !open.contains(&one.branch));
        let repository = self.repository(name);
        let call = self.git.nowhere(patience).in_repository(&repository);
        all.map(|one| aside::only_here(&call, &one)).collect()
    }

    pub(super) fn check_rest(
        &self,
        name: &Id,
        agreed: Agreed<'_>,
        patience: Patience<'_>,
    ) -> Result<()> {
        let named = |some: &[&OnlyHere]| some_of(some.iter().map(|one| one.path.clone()));
        let what = format!("`{name}` was not removed");
        agreed.check_as(&what, &self.rest(name, patience)?, named)
    }

    /// Removes the worktree of a branch, if all that was made in it was sent and somebody has
    /// agreed to what [`before_closing`](Projects::before_closing) says. The side branch stays,
    /// here and at the remote.
    pub fn close(
        &self,
        name: &Id,
        branch: &str,
        agreed: Agreed<'_>,
        patience: Patience<'_>,
    ) -> Result<Closed> {
        let project = self.get(name)?;
        if let Some(closed) = self.finish_closing(&project, branch, patience)? {
            return Ok(closed);
        }
        let mut tree = self.hold_tree(&project, branch, patience)?;
        let done = tree
            .check_closable(patience)
            .and_then(|all| agreed.check(&tree, &all))
            .and_then(|()| tree.close(agreed, patience));
        tree.telling(done)
    }

    /// Ends what somebody has begun who had looked at everything already.
    pub(super) fn finish_closing(
        &self,
        project: &Project,
        branch: &str,
        patience: Patience<'_>,
    ) -> Result<Option<Closed>> {
        let is_closed = |record: Option<Record>| record.is_some_and(|record| record.closed);
        if !is_closed(Record::read(&self.tree_home(&project.name, branch))?) {
            return Ok(None);
        }
        let mut tree = self.take_tree(project, branch, patience)?;
        match tree.record.closed {
            true => tree.remove(Vec::new(), patience).map(Some),
            false => Ok(None),
        }
    }
}

impl Tree<'_> {
    /// How the clone looks at the files of this worktree in another place.
    fn call_apart<'b>(
        &'b self,
        admin: &'b Path,
        files: &'b Path,
        patience: Patience<'b>,
    ) -> Call<'b> {
        self.call(patience).apart(Apart {
            admin,
            files,
            index: None,
        })
    }

    /// Fails if the directory isn't the worktree that Rampe made, and says what to do about it.
    pub fn check_place(&self, patience: Patience<'_>) -> Result<()> {
        let Err(what) = check_place(self.dir(), &self.repository) else {
            return Ok(());
        };
        let open = format!(
            "`rampe project open {} {}` makes it anew",
            self.project.name, self.record.branch
        );
        if self.is_untouched()? {
            return Err(Error::unavailable(format!("{what}. {open}")));
        }
        // Somebody has removed the `.git` in it, and the files can still be somebody's.
        let new = match self.admin() {
            Some(admin) => {
                let call = self.call_apart(&admin, self.dir(), patience);
                let state = state(&call)?;
                let is_there =
                    |path: &&PathBuf| fs::symlink_metadata(self.dir().join(path)).is_ok();
                let mut new: Vec<PathBuf> = state.all().filter(is_there).cloned().collect();
                let ignored = ignored(&call, self.dir(), &self.record)?;
                new.extend(ignored.into_iter().map(|one| one.path.into()));
                new
            }
            None => vec![self.dir().to_owned()],
        };
        let what = match new.is_empty() {
            true => {
                format!("{what}. Every file in it is as it was committed, so remove the folder")
            }
            false => format!(
                "{what}. This in it is in no commit: {}. Move it somewhere else, and then remove the folder",
                self.named(new)
            ),
        };
        Err(Error::unavailable(format!("{what}. {open}")))
    }

    /// Fails while there is something in it that was never sent. Returns what goes and is nowhere
    /// else.
    pub fn check_closable(&mut self, patience: Patience<'_>) -> Result<Vec<OnlyHere>> {
        self.check_closable_but(false, patience)
    }

    /// The same, and `discarding` if changes are no reason to fail, because they go before that.
    fn check_closable_but(
        &mut self,
        discarding: bool,
        patience: Patience<'_>,
    ) -> Result<Vec<OnlyHere>> {
        self.refuse_running()?;
        if self.record.closing {
            self.settle(patience)?;
        }
        self.refuse_moved()?;
        let branch = self.record.branch.clone();
        let name = self.project.name.clone();
        let refuse = |what: String| {
            Err(Error::busy(format!(
                "`{branch}` can't be closed, {what}. `rampe project send {name} {branch}` sends it"
            )))
        };
        if check_place(self.dir(), &self.repository).is_err() {
            // Somebody has removed the files. Their commits are still in the clone.
            if !self.is_untouched()? {
                self.check_place(patience)?;
            }
            let refs = self.projects.refs(&self.project.name, patience)?;
            let name = Side::new(&branch, self.record.number).name();
            let commit = refs.local.get(&name).cloned();
            let unsent = |commit: String| self.unsent_work(&commit, &refs, patience);
            let unsent = commit.map_or(Ok(0), unsent)?;
            return match unsent {
                0 => self.asides_here(patience),
                n => refuse(format!(
                    "its files are gone, and {n} commits were never sent"
                )),
            };
        }
        self.settle(patience)?;
        let refs = self.projects.refs(&self.project.name, patience)?;
        let (state, _) = self.check(patience)?;
        self.refuse_modules(&state)?;
        if !discarding && state.all().next().is_some() {
            let what = self.named(state.all());
            return Err(Error::busy(format!(
                "`{branch}` can't be closed, it has changes that were not sent: {what}. `rampe project send {name} {branch}` sends it, and `rampe project discard {name} {branch}` throws it away"
            )));
        }
        let head = state.commit.unwrap_or_default();
        match self.unsent_work(&head, &refs, patience)? {
            0 => {}
            1 => return refuse("a commit in it was never sent".to_owned()),
            n => return refuse(format!("{n} commits in it were never sent")),
        }
        self.refuse_submodules(patience)?;
        self.refuse_overlooked(patience)?;
        let mut all = ignored(&self.call(patience), self.dir(), &self.record)?;
        let is_below = |path: &Path| all.iter().any(|one| path.starts_with(&one.path));
        let repositories = self.repositories(patience)?;
        let more: Vec<_> = repositories
            .iter()
            .map(|dir| self.inside(dir))
            .filter(|dir| !is_below(dir))
            .map(|dir| OnlyHere {
                branch: branch.clone(),
                path: dir.to_string_lossy().into_owned(),
                size: disk::size(&self.dir().join(dir)),
                repository: true,
                aside: None,
            })
            .collect();
        all.extend(more);
        all.extend(self.asides_here(patience)?);
        Ok(all)
    }

    /// What was set aside and goes with the worktree. What was discarded stays in the clone, where
    /// it can be brought back for as long as was promised, so nobody has to be asked about it.
    fn asides_here(&self, patience: Patience<'_>) -> Result<Vec<OnlyHere>> {
        let call = self.repository_call(patience);
        let all = self.asides(patience)?.into_iter();
        let all = all.filter(|aside| aside.discarded.is_none());
        all.map(|one| aside::only_here(&call, &one)).collect()
    }

    /// The repositories inside of this one, if everything in them is at their own remotes. Fails
    /// for one that has more: nobody else has it, also if this one has its files.
    fn repositories(&self, patience: Patience<'_>) -> Result<Vec<PathBuf>> {
        let mut found = Vec::new();
        find_repositories(self.dir(), true, &mut found).at(self.dir())?;
        let mut bad = Vec::new();
        for dir in &found {
            let call = self.projects.git.nowhere(patience).in_tree(dir);
            let is_empty = |args: &[&str], nothing: &str| -> Result<bool> {
                let answer = call.run(args)?;
                Ok(answer.is_success() && text(&answer.out) == nothing)
            };
            let new = ["rev-list", "--count", "--all", "--not", "--remotes"];
            let is_known = dir.join(".git").exists()
                && is_empty(&["status", "--porcelain", "--untracked-files=all"], "")?
                && is_empty(&new, "0")?
                // A commit that is on no branch.
                && is_empty(&["rev-list", "--count", "HEAD", "--not", "--remotes"], "0")?;
            if !is_known {
                bad.push(self.inside(dir));
            }
        }
        if bad.is_empty() {
            return Ok(found);
        }
        Err(Error::busy(format!(
            "`{}` can't be closed, there are repositories in it that would be removed with what only they have: {}. Move them somewhere else first",
            self.record.branch,
            self.named(bad)
        )))
    }

    /// Somebody can have told git to say nothing of what they do to a file, and then nobody hears
    /// that it was never sent.
    fn refuse_overlooked(&self, patience: Patience<'_>) -> Result<()> {
        let call = self.call(patience);
        let listed = call.run(["ls-files", "-v", "-z"])?;
        let listed = listed.or(Kind::Io, "list its files")?;
        // `H name`. In lower case, or with an `S`, it is one of those.
        let names = listed.split(|b| *b == 0).filter_map(|line| match line {
            [b'S' | b'a'..=b'z', b' ', name @ ..] => Some(Path::new(OsStr::from_bytes(name))),
            _ => None,
        });
        let names: Vec<_> = names.collect();
        let mut changed = Vec::new();
        for (name, hash) in names.iter().zip(hashes(&call, self.dir(), &names)?) {
            let object = [b"HEAD:", name.as_os_str().as_bytes()].concat();
            let args = ["rev-parse", "--verify", "--quiet"].map(OsStr::new);
            let sent = call.run(args.into_iter().chain([OsStr::from_bytes(&object)]))?;
            if hash.is_some_and(|hash| hash != text(&sent.out)) {
                changed.push(name);
            }
        }
        if changed.is_empty() {
            return Ok(());
        }
        Err(Error::busy(format!(
            "`{}` can't be closed, there are changes that git was told to overlook, so they were never sent: {}. `git update-index --no-skip-worktree FILE` in that folder, and the same with `--no-assume-unchanged`, let it see them again",
            self.record.branch,
            self.named(changed)
        )))
    }

    /// Git itself removes no worktree with submodules, because what is in them can be nowhere else.
    fn refuse_submodules(&self, patience: Patience<'_>) -> Result<()> {
        let listed = self.call(patience).run(["ls-files", "-z", "--stage"])?;
        let listed = listed.or(Kind::Io, "list its files")?;
        let modules = listed.split(|b| *b == 0);
        let modules = modules.filter(|line| line.starts_with(b"160000 "));
        let modules = modules.filter_map(|line| line.splitn(2, |b| *b == b'\t').nth(1));
        let modules = modules.map(|name| Path::new(OsStr::from_bytes(name)));
        let modules: Vec<_> = modules
            .filter(|name| self.dir().join(name).join(".git").exists())
            .collect();
        let admin = admin_of(self.dir(), &self.repository);
        if modules.is_empty() && !admin.is_some_and(|admin| admin.join("modules").exists()) {
            return Ok(());
        }
        let modules = match modules.is_empty() {
            true => "submodules".to_owned(),
            false => format!("submodules ({})", self.named(modules)),
        };
        Err(Error::busy(format!(
            "`{}` can't be closed, somebody has set up {modules} in it, and Rampe doesn't look into those. Save what you changed there, remove the folder {} yourself, and close it again",
            self.record.branch,
            self.dir().display()
        )))
    }

    /// Removes it. Whoever calls this has asked [`check_closable`](Tree::check_closable).
    pub fn close(&mut self, agreed: Agreed<'_>, patience: Patience<'_>) -> Result<Closed> {
        let refs = self.projects.refs(&self.project.name, patience)?;
        let going = self.asides_here(patience)?;
        agreed.check(self, &going)?;
        self.record.going = going.into_iter().filter_map(|one| one.aside).collect();
        let Some(admin) = admin_of(self.dir(), &self.repository) else {
            self.save()?;
            return self.remove(Vec::new(), patience);
        };
        // Somebody can have saved something since all of it was looked at.
        let (before, _) = self.check(patience)?;
        let head = before.commit.as_deref().unwrap_or_default();
        if before.all().next().is_some() || self.unsent_work(head, &refs, patience)? > 0 {
            return Err(self.just_changed(&before));
        }
        let closing = self.closing();
        self.record.closing = true;
        self.save()?;
        let stage = stage_of(self.dir());
        fs::create_dir_all(&stage).at(&stage)?;
        swap::at("closing", self.dir());
        let moved = fs::rename(self.dir(), &closing).at(self.dir());
        let looked = moved.and_then(|()| {
            swap::at("away", self.dir());
            // Somebody can still be at a file that they have opened before.
            std::thread::sleep(QUIET);
            self.look_once_more(&admin, &before, agreed, patience)
        });
        let ignored = match looked {
            Ok(ignored) => ignored,
            Err(e) => {
                self.reopen()?;
                return Err(e);
            }
        };
        self.record.closed = true;
        self.save()?;
        swap::at("closed", self.dir());
        self.remove(ignored, patience)
    }

    /// Where the worktree is while it is being closed.
    fn closing(&self) -> PathBuf {
        stage_of(self.dir()).join("closing")
    }

    fn just_changed(&self, state: &State) -> Error {
        let what = match state.all().next() {
            Some(_) => self.named(state.all()),
            None => "there is another commit".to_owned(),
        };
        Error::busy(format!(
            "`{}` was not closed, because somebody has just changed something in it: {what}",
            self.record.branch
        ))
    }

    fn look_once_more(
        &self,
        admin: &Path,
        before: &State,
        agreed: Agreed<'_>,
        patience: Patience<'_>,
    ) -> Result<Vec<OnlyHere>> {
        let closing = self.closing();
        let call = self.call_apart(admin, &closing, patience);
        let now = state(&call)?;
        if now != *before {
            return Err(self.just_changed(&now));
        }
        let ignored = ignored(&call, &closing, &self.record)?;
        agreed.check(self, &ignored)?;
        Ok(ignored)
    }

    /// Takes back what an interrupted [`close`](Tree::close) has done.
    pub fn reopen(&mut self) -> Result<()> {
        let closing = self.closing();
        if closing.exists() {
            let dir = self.dir().to_owned();
            // Empty directories are no work of anybody's.
            disk::remove_empty(&dir);
            if fs::symlink_metadata(&dir).is_ok() {
                // A program has saved something in its old place.
                let name = PathBuf::from(dir.file_name().unwrap_or_default());
                self.set_aside(&dir, &name)?;
            }
            if !put(&closing, &dir)? {
                return Err(busy());
            }
            let _ = fs::remove_dir(stage_of(&dir));
        }
        self.record.closing = false;
        self.save()
    }

    /// Removes what Rampe has looked at, and forgets it.
    fn remove(&mut self, ignored: Vec<OnlyHere>, patience: Patience<'_>) -> Result<Closed> {
        // All of it is there, came from there or is a merge of that. Nobody can tell once the
        // record is gone. Not any sooner: `send` would take the merge for sent.
        let refs = self.projects.refs(&self.project.name, patience)?;
        for (name, commit) in &refs.local {
            if let Some(side) = Side::parse(name, &self.record.branch)
                && refs.sent.get(name) != Some(commit)
                && self.unsent_work(commit, &refs, patience)? == 0
            {
                self.note_sent(&side, commit, patience)?;
            }
        }
        let is_going = |aside: &Aside| self.record.going.contains(&aside.id);
        let aside = self.asides(patience)?.into_iter().filter(is_going);
        let aside: Vec<_> = aside.collect();
        for one in &aside {
            self.drop_aside(&one.id, patience)?;
        }
        self.drop_changing(patience)?;
        self.clear_index()?;
        let was_there = self.record.closed;
        let stage = stage_of(self.dir());
        gone(disk::remove_tree(&stage), &stage)?;
        self.forget()?;
        if !was_there {
            // Nobody has put anything into it.
            let dot = self.dir().join(".git");
            gone(fs::remove_file(&dot), &dot)?;
            let _ = fs::remove_dir(self.dir());
        }
        Record::remove(&self.home)?;
        let mut since = Vec::new();
        super::moving::walk(self.dir(), &mut since);
        let since = since.iter().map(|path| self.inside(path));
        Ok(Closed {
            branch: self.record.branch.clone(),
            dir: self.record.dir.clone(),
            was_there,
            ignored: ignored.into_iter().map(|one| one.path).collect(),
            saved_since: since.map(|p| p.to_string_lossy().into_owned()).collect(),
            kept: kept_files(self.dir()),
            aside,
        })
    }
}

/// What git ignores in a worktree, whose files are in `dir`, without what Rampe has put there.
fn ignored(call: &Call<'_>, dir: &Path, record: &Record) -> Result<Vec<OnlyHere>> {
    let args = ["ls-files", "-z", "--others", "--ignored"];
    let args = args.into_iter().chain(["--exclude-standard"]);
    let args = args.chain(["--directory", "--no-empty-directory"]);
    let out = call.run(args)?.or(Kind::Io, "list what it ignores")?;
    let placed: BTreeSet<PathBuf> = record
        .placed
        .iter()
        .filter(|(to, placed)| {
            let hash = hash_of(&dir.join(to));
            hash.is_ok_and(|hash| hash.as_ref() == Some(&placed.sha256))
        })
        .map(|(to, _)| dir.join(to))
        .collect();
    let mut all = Vec::new();
    for name in out.split(|b| *b == 0).filter(|name| !name.is_empty()) {
        let name = Path::new(OsStr::from_bytes(name));
        let (mut count, mut size) = (0, 0);
        measure(&dir.join(name), &placed, &mut count, &mut size);
        if count > 0 {
            all.push(OnlyHere {
                branch: record.branch.clone(),
                path: name.to_string_lossy().into_owned(),
                size,
                repository: false,
                aside: None,
            });
        }
    }
    Ok(all)
}

/// Counts the files below a path and their bytes, without some.
fn measure(path: &Path, without: &BTreeSet<PathBuf>, count: &mut usize, size: &mut u64) {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            for entry in fs::read_dir(path).into_iter().flatten().flatten() {
                measure(&entry.path(), without, count, size);
            }
        }
        Ok(_) if without.contains(path) => {}
        Ok(meta) => {
            *count += 1;
            *size += if meta.is_file() { meta.len() } else { 0 };
        }
        Err(_) => {}
    }
}

/// The directories below `path` that git takes for a repository. Not `path` itself if `is_top`.
fn find_repositories(path: &Path, is_top: bool, found: &mut Vec<PathBuf>) -> io::Result<()> {
    let is_dir = |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    let has = |name: &str| path.join(name).exists();
    let is_bare = has("HEAD") && is_dir(&path.join("objects")) && is_dir(&path.join("refs"));
    if !is_top && (has(".git") || is_bare) {
        found.push(path.to_owned());
        if is_bare {
            return Ok(());
        }
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && entry.file_name() != ".git" {
            find_repositories(&entry.path(), false, found)?;
        }
    }
    Ok(())
}
