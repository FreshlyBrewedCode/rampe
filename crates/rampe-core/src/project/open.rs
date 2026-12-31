//! Opening a branch: its worktree, the files that git doesn't have, and the program that the
//! manifest names.

use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::ops::ControlFlow;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::error::{At, Error, Kind, Result};
use crate::files as disk;
use crate::git::OF_ANOTHER_REPOSITORY;
use crate::manifest::Manifest;
use crate::model::{Id, Launch, Target, arguments};
use crate::release::Release;
use crate::run::Outcome;

use super::files::Opens;
use super::git::{Call, Patience, text};
use super::names::{Side, is_side};
use super::tree::{Record, Tree, Worktree};
use super::{Projects, Refs, gone, is_commit, not_a_branch};

/// Held by the program for as long as it exists, as its standard input.
pub(super) const RUNNING: &str = "running";

/// What the program prints, and what it printed the time before.
pub(super) const LOG: &str = "open.log";
pub(super) const LOG_BEFORE: &str = "open.log.before";

/// The one manifest that counts for a worktree.
const MANIFEST: &str = "rampe.toml";

/// Bytes of a manifest that is read only for its label.
const LONGEST_MANIFEST: u64 = 1024 * 1024;

/// The app's own words for opening a branch, or why it can't be opened here: what is wrong with
/// its `rampe.toml`, for a sentence that begins with the branch.
pub type HowToOpen = std::result::Result<String, String>;

/// What somebody who opens a branch hears meanwhile.
pub struct Offered<'a> {
    /// Gets a line when something begins that can take a while.
    pub tell: &'a dyn Fn(&str),
    /// Whether to go on with a download.
    pub go_on: &'a dyn Fn() -> ControlFlow<()>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Opening<'a> {
    /// Also if no release has the files that fit.
    pub anyway: bool,
    /// For a release that brings something in: sets changes aside that weren't sent, and doesn't
    /// fail because of them. See [`Getting::aside`](super::Getting::aside).
    pub aside: bool,
    /// What the person has typed about them.
    pub words: Option<&'a str>,
}

/// A worktree with its program running. The program goes on if this is dropped: it is an editor,
/// and there can be something in it that nobody has saved.
pub struct Opened {
    child: Child,
    dir: PathBuf,
    log: PathBuf,
    remarks: Vec<String>,
    // The program has it too.
    _running: File,
}

impl Projects {
    /// Opens a branch in its worktree and makes that if there is none. One that is there is opened
    /// as it is, whatever is new on the branch.
    pub fn open(
        &self,
        name: &Id,
        branch: &str,
        opening: Opening<'_>,
        offered: &Offered<'_>,
        patience: Patience<'_>,
    ) -> Result<Opened> {
        let project = self.get(name)?;
        if is_side(branch) {
            return Err(Error::invalid(format!(
                "`{}` is a side branch that Rampe made for somebody's changes. Open the branch that they are for",
                branch.escape_debug()
            )));
        }
        let mut remarks = Vec::new();
        self.finish_closing(&project, branch, patience)?;
        let known = Record::read(&self.tree_home(name, branch))?;
        (offered.tell)("asking the repository what is new");
        // An editor should not have to wait for a network that isn't there.
        let limit = match known.is_some() {
            true => Some(Duration::from_secs(20)),
            false => None,
        };
        match self.fetch_for(name, branch, limit, patience) {
            Err(e) if e.kind == Kind::Unreachable && known.is_some() && !patience.has_stopped() => {
                remarks.push(format!("opened as it was, without asking what is new: {e}"));
            }
            // It is about new commits, and those don't come in here.
            Err(e) if e.kind == Kind::Unavailable && known.is_some() => remarks.push(e.message),
            other => other?,
        }
        let is_new = Record::read(&self.tree_home(name, branch))?.is_none();
        let mut tree = match is_new {
            false => self.hold_tree(&project, branch, patience)?,
            true => {
                let refs = self.refs(name, patience)?;
                let tip = refs.remote.get(branch);
                let tip = tip.ok_or_else(|| not_a_branch(&project, branch))?;
                let tree = Tree::plan(self, &project, branch, tip, &refs, patience)?;
                remarks.extend(tree.sent_elsewhere(&refs, patience)?);
                tree
            }
        };
        let running = tree.start_running()?;
        if is_new || !tree.dir().is_dir() {
            (offered.tell)(&format!("making {}", tree.dir().display()));
        }
        tree.open(running, opening, None, offered, remarks, patience)
    }
}

impl Projects {
    /// How these commits say that they are opened, for whoever shows branches that have no
    /// worktree yet. [`open`](Projects::open) goes by the files of the worktree. Nothing about a
    /// commit that isn't here.
    pub fn how_to_open(
        &self,
        name: &Id,
        commits: &[&str],
        patience: Patience<'_>,
    ) -> Result<BTreeMap<String, HowToOpen>> {
        let manifests = self.manifests(name, commits, patience)?.into_iter();
        let how = |manifest: std::result::Result<Manifest, String>| how(&manifest?);
        let all = manifests.map(|(commit, manifest)| (commit, how(manifest)));
        Ok(all.collect())
    }

    /// The same about a worktree, by its files as they are now.
    pub fn how_to_open_tree(&self, tree: &Worktree) -> HowToOpen {
        let path = tree.dir.join(MANIFEST);
        match disk::read_small(&path, LONGEST_MANIFEST) {
            Ok(bytes) => how(&parse(Some(&String::from_utf8_lossy(&bytes)))?),
            Err(_) if !path.exists() => how(&parse(None)?),
            Err(e) => Err(format!("has a {MANIFEST} that can't be read: {e}")),
        }
    }
}

/// What a commit has as its manifest, or what is wrong with that.
type Found = std::result::Result<Manifest, String>;

/// The manifests of these commits. Nothing about one that isn't here.
pub(super) fn manifests(call: &Call<'_>, commits: &[&str]) -> Result<BTreeMap<String, Found>> {
    let commits: Vec<_> = commits.iter().copied().filter(|c| is_commit(c)).collect();
    if commits.is_empty() {
        return Ok(BTreeMap::new());
    }
    let questions = commits.iter();
    let questions: String = questions
        .map(|commit| format!("{commit}^{{commit}}\n{commit}:{MANIFEST}\n"))
        .collect();
    let args = [
        "cat-file",
        "--batch-check=%(objectname) %(objecttype) %(objectsize)",
    ];
    let out = call.ask(args, questions.into_bytes())?;
    let out = text(&out.or(Kind::Io, "look for the manifests")?);
    let lines: Vec<&str> = out.lines().collect();
    let object = |line: &str, wanted: &str| {
        let mut parts = line.split(' ');
        let (id, kind) = (parts.next()?, parts.next()?);
        let size: u64 = parts.next()?.parse().ok()?;
        (kind == wanted && is_commit(id)).then(|| (id.to_owned(), size))
    };
    // Most branches have the same one.
    let mut manifests: BTreeMap<String, Found> = BTreeMap::new();
    let mut found = BTreeMap::new();
    for (commit, answers) in commits.iter().zip(lines.chunks(2)) {
        let [is_here, manifest] = answers else {
            continue;
        };
        if object(is_here, "commit").is_none() {
            continue;
        }
        let manifest = match object(manifest, "blob") {
            None => parse(None),
            Some((_, size)) if size > LONGEST_MANIFEST => {
                Err(format!("has a {MANIFEST} that is far too long"))
            }
            Some((id, _)) => match manifests.get(&id) {
                Some(manifest) => manifest.clone(),
                None => {
                    let read = call.run(["cat-file", "blob", &id])?;
                    let read = read.or(Kind::Io, "read a manifest")?;
                    let manifest = parse(Some(&String::from_utf8_lossy(&read)));
                    manifests.insert(id, manifest.clone());
                    manifest
                }
            },
        };
        found.insert((*commit).to_owned(), manifest);
    }
    Ok(found)
}

fn parse(manifest: Option<&str>) -> Found {
    let manifest = manifest
        .ok_or_else(|| format!("has no {MANIFEST} at its top, which says how to open it"))?;
    Manifest::parse(manifest).map_err(|e| format!("has a {MANIFEST} that can't be read: {e}"))
}

/// What a manifest says about opening its branch here.
pub(super) fn how(manifest: &Manifest) -> HowToOpen {
    launch(manifest).map_err(|what| format!("has a {MANIFEST} that {what}"))?;
    let label = manifest.checkout.as_ref().map(|c| c.label.clone());
    Ok(label.unwrap_or_default())
}

/// What to start on this computer, or what the manifest lacks for that.
fn launch(manifest: &Manifest) -> std::result::Result<Launch, String> {
    let target = Target::current();
    let checkout = manifest.checkout.as_ref();
    let checkout = checkout.ok_or("has no [checkout], which says how to open it")?;
    let launch = checkout.open.get(&target).cloned();
    launch.ok_or_else(|| format!("has no [checkout.open.{target}], so it can't be opened here"))
}

impl Tree<'_> {
    /// Starts the program, once everything is there that it needs. `running` is the proof that
    /// nobody else has. `release` is the one that is opened, if it is one.
    pub(super) fn open(
        &mut self,
        running: File,
        opening: Opening<'_>,
        release: Option<&Release>,
        offered: &Offered<'_>,
        mut remarks: Vec<String>,
        patience: Patience<'_>,
    ) -> Result<Opened> {
        let done = self.make_ready(opening, release, offered, patience);
        let opened = done.and_then(|(launch, more)| {
            remarks.extend(more);
            if patience.has_stopped() {
                return Err(Error::unreachable(
                    "it was stopped before the program started",
                ));
            }
            self.start(&launch, running)
        });
        let opened = self.telling(opened);
        let mut opened = opened.map_err(|e| self.with_aside(e, true))?;
        opened.remarks = remarks;
        Ok(opened)
    }

    /// Everything that has to be there before the program starts.
    fn make_ready(
        &mut self,
        opening: Opening<'_>,
        release: Option<&Release>,
        offered: &Offered<'_>,
        patience: Patience<'_>,
    ) -> Result<(Launch, Vec<String>)> {
        let mut remarks = Vec::new();
        // Closing it can have been interrupted while it had another name.
        self.settle(patience)?;
        self.make(patience)?;
        if let Some(count) = self.arrived.filter(|count| *count > 0) {
            remarks.push(format!(
                "getting its new commits was interrupted before, and their {count} files are here now"
            ));
        }
        remarks.extend(self.finished_text());
        let state = self.state_to_open(patience)?;
        let (manifest, launch) = self.manifest()?;
        let anyway = opening.anyway;
        let files = self.place_files(&manifest, &state, anyway, release, offered, patience);
        remarks.extend(files?);
        if !self.kept.is_empty() {
            remarks.push(super::tree::kept_text(&self.kept));
        }
        Ok((launch, remarks))
    }

    /// What was sent for this branch from here or by others and isn't in it, for somebody who gets
    /// a new worktree and misses their changes.
    pub(super) fn sent_elsewhere(
        &self,
        refs: &Refs,
        patience: Patience<'_>,
    ) -> Result<Option<String>> {
        let mut found = Vec::new();
        for (name, commit) in &refs.remote {
            let is_ours = Side::parse(name, &self.record.branch).is_some();
            if is_ours && refs.sent.contains_key(name) && self.own(commit, refs, patience)?.0 > 0 {
                found.push(name.as_str());
            }
        }
        Ok((!found.is_empty()).then(|| {
            format!(
                "what you sent before is not in it, because nobody has taken it over into `{}` yet: {}",
                self.record.branch,
                found.join(", ")
            )
        }))
    }

    pub(super) fn start_running(&self) -> Result<File> {
        let path = self.home.join(RUNNING);
        let file = disk::lock_file(&path)?;
        // Whoever only asks whether it runs holds the lock for a moment.
        for _ in 0..20 {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
                Err(TryLockError::Error(e)) => return Err(e).at(&path),
            }
        }
        Err(Error::busy(format!(
            "`{}` is open already, in {}",
            self.record.branch,
            self.dir().display()
        )))
    }

    /// Also one that somebody is changing with git. An editor can help with that.
    pub(super) fn state_to_open(&self, patience: Patience<'_>) -> Result<super::tree::State> {
        super::tree::state(&self.call(patience))
    }

    fn manifest(&self) -> Result<(Manifest, Launch)> {
        let manifest = Manifest::read(&self.dir().join(MANIFEST)).map_err(|e| match e.kind {
            Kind::NotFound => Error::unavailable(format!(
                "this branch has no {MANIFEST} at its top, which says how to open it. Its files are in {}",
                self.dir().display()
            )),
            _ => e,
        })?;
        let launch = launch(&manifest).map_err(|what| {
            Error::unavailable(format!(
                "the {MANIFEST} of this branch {what}. Its files are in {}",
                self.dir().display()
            ))
        })?;
        Ok((manifest, launch))
    }

    /// Whether a commit could be opened in this folder, as far as that can be known before it is
    /// there. What nobody can be sure about is not refused.
    pub(super) fn check_opens(
        &self,
        commit: &str,
        opens: Opens<'_>,
        patience: Patience<'_>,
    ) -> Result<()> {
        let name = &self.project.name;
        let found = self.projects.manifests(name, &[commit], patience)?;
        let Some(manifest) = found.into_values().next() else {
            return Ok(());
        };
        let bad = |what: String| Error::unavailable(format!("this branch {what}"));
        let manifest = manifest.map_err(bad)?;
        let launch = launch(&manifest);
        let launch = launch.map_err(|what| bad(format!("has a {MANIFEST} that {what}")))?;
        self.check_program(commit, &launch, patience)?;
        self.check_files(&manifest, commit, opens, patience)
    }

    fn check_program(&self, commit: &str, launch: &Launch, patience: Patience<'_>) -> Result<()> {
        let program = &launch.command.program;
        let bad = |what: &str| {
            Err(Error::unavailable(format!(
                "`{program}` in this branch {what}, so nothing would be started"
            )))
        };
        let call = self.repository_call(patience);
        let listed = call.run(["ls-tree", "-z", commit, "--", program.as_str()])?;
        let listed = text(&listed.or(Kind::Io, "look for the program")?);
        match listed.split(' ').next() {
            Some("100644") => return bad("is not executable"),
            Some("") | None => {}
            _ => return Ok(()),
        }
        // It can be behind a link to another directory, or a file that git doesn't have.
        let question = format!("{commit}:{program}\n");
        let args = ["cat-file", "--batch-check", "--follow-symlinks"];
        let found = text(&call.ask(args, question.into_bytes())?.out);
        let tracked = self
            .call(patience)
            .run(["ls-files", "-z", "--", program.as_str()])?;
        let is_own = tracked.out.is_empty() && self.dir().join(program.as_str()).exists();
        match found.ends_with(" missing") && !is_own {
            true => bad("isn't there"),
            false => Ok(()),
        }
    }

    /// The file in the worktree that the manifest names.
    fn program(&self, launch: &Launch) -> Result<PathBuf> {
        let name = &launch.command.program;
        let program = self.dir().join(name.as_str());
        let bad = |what: &str| {
            Err(Error::unavailable(format!(
                "`{name}` in {} {what}, so nothing was started",
                self.dir().display()
            )))
        };
        let Ok(real) = fs::canonicalize(&program) else {
            return bad("isn't there");
        };
        if !real.starts_with(self.dir()) {
            return bad("is a link to somewhere else");
        }
        let meta = fs::metadata(&real).at(&real)?;
        match meta.permissions().mode() {
            _ if !meta.is_file() => bad("is no file"),
            mode if mode & 0o111 == 0 => bad("is not executable"),
            _ => Ok(program),
        }
    }

    fn start(&self, launch: &Launch, running: File) -> Result<Opened> {
        let program = self.program(launch)?;
        let path = self.projects.git.path();
        let log = self.home.join(LOG);
        let before = self.home.join(LOG_BEFORE);
        gone(fs::rename(&log, &before), &log)?;
        let mut file = File::options()
            .append(true)
            .create_new(true)
            .open(&log)
            .at(&log)?;
        let args = &launch.command.args;
        let shown = [&[launch.command.program.to_string()][..], args].concat();
        let first = format!("[rampe: {}]\n{}", arguments(&shown), path.line());
        file.write_all(first.as_bytes()).at(&log)?;
        let mut command = Command::new(program);
        command.args(args).current_dir(self.dir());
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("RAMPE_") {
                command.env_remove(name);
            }
        }
        for name in OF_ANOTHER_REPOSITORY {
            command.env_remove(name);
        }
        let failed = |e: io::Error| {
            Error::unavailable(format!(
                "{} could not be started: {e}",
                launch.command.program
            ))
        };
        command
            .env("PATH", path.dirs())
            // Straight into the file and not through Rampe. An editor that can't print any more
            // because Rampe is gone would end, with everything that nobody has saved.
            .stdout(file.try_clone().map_err(failed)?)
            .stderr(file)
            .stdin(Stdio::from(running.try_clone().map_err(failed)?))
            // Ctrl-C is for Rampe.
            .process_group(0);
        let child = command.spawn().map_err(failed)?;
        Ok(Opened {
            child,
            dir: self.dir().to_owned(),
            log,
            remarks: Vec::new(),
            _running: running,
        })
    }
}

impl Opened {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the program prints to, while it does.
    pub fn log(&self) -> &Path {
        &self.log
    }

    /// What a person should know about how it was opened.
    pub fn remarks(&self) -> &[String] {
        &self.remarks
    }

    /// Waits for the program to end. If `stop` is set it goes on alone, and the outcome is that it
    /// is still running: whoever wants an editor to end closes it.
    pub fn wait(mut self, stop: &AtomicBool) -> Result<Outcome> {
        loop {
            let ended = self.child.try_wait();
            let ended = ended
                .map_err(|e| Error::new(Kind::Io, format!("lost track of the program: {e}")))?;
            if let Some(status) = ended {
                return Ok(match (status.code(), status.signal()) {
                    (Some(code), _) => Outcome::Exited { code },
                    (None, signal) => Outcome::Killed {
                        signal: signal.unwrap_or_default(),
                    },
                });
            }
            if stop.load(Ordering::Relaxed) {
                return Ok(Outcome::Running);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
