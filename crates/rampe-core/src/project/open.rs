//! Opening a branch: its worktree, the files that git doesn't have, and the program that the
//! manifest names.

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
use crate::run::Outcome;

use super::git::Patience;
use super::names::{Side, is_side};
use super::tree::{Record, Tree};
use super::{Projects, Refs, gone, not_a_branch};

/// Held by the program for as long as it exists, as its standard input.
pub(super) const RUNNING: &str = "running";

/// What the program prints, and what it printed the time before.
pub(super) const LOG: &str = "open.log";
pub(super) const LOG_BEFORE: &str = "open.log.before";

/// The one manifest that counts for a worktree.
const MANIFEST: &str = "rampe.toml";

/// What somebody who opens a branch hears meanwhile.
pub struct Offered<'a> {
    /// Gets a line when something begins that can take a while.
    pub tell: &'a dyn Fn(&str),
    /// Whether to go on with a download.
    pub go_on: &'a dyn Fn() -> ControlFlow<()>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Opening {
    /// Also if no release has the files that fit.
    pub anyway: bool,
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
        opening: Opening,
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
        let done = tree.make_ready(opening, offered, patience);
        let (launch, more) = tree.telling(done)?;
        remarks.extend(more);
        if patience.has_stopped() {
            return Err(Error::unreachable(
                "it was stopped before the program started",
            ));
        }
        let mut opened = tree.start(&launch, running)?;
        opened.remarks = remarks;
        Ok(opened)
    }
}

impl Tree<'_> {
    /// Everything that has to be there before the program starts.
    fn make_ready(
        &mut self,
        opening: Opening,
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
        let state = self.state_to_open(patience)?;
        let (manifest, launch) = self.manifest()?;
        remarks.extend(self.place_files(&manifest, &state, opening.anyway, offered, patience)?);
        if !self.kept.is_empty() {
            remarks.push(super::tree::kept_text(&self.kept));
        }
        Ok((launch, remarks))
    }

    /// What was sent for this branch from here or by others and isn't in it, for somebody who gets
    /// a new worktree and misses their changes.
    fn sent_elsewhere(&self, refs: &Refs, patience: Patience<'_>) -> Result<Option<String>> {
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

    fn start_running(&self) -> Result<File> {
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
    fn state_to_open(&self, patience: Patience<'_>) -> Result<super::tree::State> {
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
        let target = Target::current();
        let unavailable = |what: &str| {
            Error::unavailable(format!(
                "the {MANIFEST} of this branch {what}. Its files are in {}",
                self.dir().display()
            ))
        };
        let checkout = manifest.checkout.as_ref();
        let checkout =
            checkout.ok_or_else(|| unavailable("has no [checkout], which says how to open it"))?;
        let launch = checkout.open.get(&target).cloned();
        let launch = launch.ok_or_else(|| {
            unavailable(&format!(
                "has no [checkout.open.{target}], so it can't be opened here"
            ))
        })?;
        Ok((manifest, launch))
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
