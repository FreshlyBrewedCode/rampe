//! Git as a person has it.
//!
//! [`git.rs`](crate::git) asks about a repository that somebody else may have set up, and lets it
//! start nothing. Here it is the other way round. The repository is one that a person has added,
//! which is their trust in it, and its configuration is only what Rampe and they have written. So
//! git runs with everything that they have set up: a credential helper that knows how to log in,
//! ssh with their keys, the filters and hooks of LFS without which large files would be missing,
//! their name and their ignore rules.
//!
//! What it may not do is ask. Nobody sees a question of a program that a window started, so
//! whoever asks gets no answer, and what takes too long is ended.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process_group};

use crate::error::{Error, Kind, Result};
use crate::files as disk;
use crate::git::OF_ANOTHER_REPOSITORY;
use crate::login::SearchPath;
use crate::model::{Id, arguments};

use super::address::{PROTOCOLS, masked};
use super::{Projects, Settings};

/// The first one that can merge without a worktree.
const OLDEST: (u32, u32) = (2, 38);

/// How long a git that doesn't work is left alone. On a Mac without Apple's tools, `git` is a
/// program that opens a window about them each time.
const REST: Duration = Duration::from_secs(60);

/// How long git may take to say which version it is.
const TRY_TIME: Duration = Duration::from_secs(20);

/// How long git may take to end after it was asked to. It removes its own lock files then.
const STOP_TIME: Duration = Duration::from_secs(5);

/// How long to wait for the rest of the output when git has ended but something it started, such
/// as a shared connection of ssh, still holds the pipe.
const DRAIN_TIME: Duration = Duration::from_secs(1);

/// Characters of what git says that go into an error.
const LONGEST_WORDS: usize = 4000;

/// What a repository is called that git knows only for one command.
pub(super) const REMOTE_BY_NAME: &str = "rampe-asks-here";

/// How long somebody waits, and what makes them stop.
#[derive(Clone, Copy)]
pub struct Patience<'a> {
    /// Whoever sets it wants the work to end.
    pub stop: &'a AtomicBool,
    /// For another Rampe that is at work in the same place.
    pub lock: Duration,
    /// The longest that git hears nothing from the remote. As long as something comes or goes, it
    /// may take what it needs.
    pub network: Duration,
    /// For each thing that git does here. Getting files with LFS is one, and they come from
    /// somewhere else too.
    pub local: Duration,
    /// Gets a line whenever git has come further with the remote, such as `Receiving objects:  45%
    /// (450/1000), 12.00 MiB | 3.00 MiB/s`.
    pub progress: Option<&'a (dyn Fn(&str) + Sync)>,
}

impl<'a> Patience<'a> {
    /// That of somebody who has asked for something and waits for it.
    pub fn of_a_person(stop: &'a AtomicBool) -> Self {
        Patience {
            stop,
            lock: Duration::from_secs(30),
            network: Duration::from_secs(2 * 60),
            local: Duration::from_secs(60 * 60),
            progress: None,
        }
    }

    /// The same for somebody who sees how far it is.
    pub fn telling(self, progress: &'a (dyn Fn(&str) + Sync)) -> Self {
        let progress = Some(progress);
        Patience { progress, ..self }
    }

    pub(super) fn has_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// How git ended, and what it said.
pub(super) struct Answer {
    status: ExitStatus,
    pub out: Vec<u8>,
    /// Without logins.
    words: String,
    /// What a person can do about it.
    advice: Option<String>,
    /// The clone is broken.
    is_damaged: bool,
}

impl Answer {
    pub fn code(&self) -> Option<i32> {
        self.status.code()
    }

    pub fn is_success(&self) -> bool {
        self.status.success()
    }

    /// What it printed, or an error with its own words after ours.
    pub fn or(self, kind: Kind, what: &str) -> Result<Vec<u8>> {
        match self.status.success() {
            true => Ok(self.out),
            false => Err(self.error(kind, what)),
        }
    }

    pub fn error(&self, kind: Kind, what: &str) -> Error {
        let words = match self.words.is_empty() {
            true => format!("it ended with {}", self.status),
            false => self.words.clone(),
        };
        let advice = self.advice.as_ref().map(|advice| format!("{advice}\n"));
        let advice = advice.unwrap_or_default();
        // Nobody has to wait for the network then.
        let kind = if self.is_damaged { Kind::Io } else { kind };
        Error::new(kind, format!("{advice}git could not {what}: {words}"))
    }
}

/// Text that git printed, without the end of its last line.
pub(super) fn text(out: &[u8]) -> String {
    String::from_utf8_lossy(out).trim_end().to_owned()
}

pub(super) struct Git {
    program: Option<PathBuf>,
    path: SearchPath,
    /// When it was tried, and what was wrong.
    tried: Mutex<Option<(Instant, Option<Error>)>>,
}

/// One command in one place.
pub(super) struct Call<'a> {
    git: &'a Git,
    patience: Patience<'a>,
    /// What it holds as its input for as long as it runs. So a lock outlives a Rampe that was
    /// killed until git has ended too.
    held: Option<&'a File>,
    place: Place<'a>,
    /// The longest for something over the network, also if it gets on.
    at_most: Option<Duration>,
    /// Whether it may write down what it has found out about the files.
    refreshes: bool,
    /// Whether it starts the programs that a person has set up for when something changes.
    has_hooks: bool,
    /// The address of [`REMOTE_BY_NAME`].
    remote: Option<&'a str>,
}

#[derive(Clone, Copy)]
enum Place<'a> {
    Nowhere,
    /// Named and not looked for, which also works where a person has told git to use no bare
    /// repository that it only finds.
    Repository(&'a Path),
    Tree(&'a Path),
    Apart(Apart<'a>),
}

/// What git knows about a worktree, together with files that are somewhere else.
#[derive(Clone, Copy)]
pub(super) struct Apart<'a> {
    /// The directory in the clone that is about the worktree.
    pub admin: &'a Path,
    pub files: &'a Path,
    /// In place of the index of the worktree.
    pub index: Option<&'a Path>,
}

impl Git {
    pub fn new(path: SearchPath) -> Self {
        let is_program = |file: &PathBuf| {
            std::fs::metadata(file)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        };
        let mut found = std::env::split_paths(path.dirs()).map(|dir| dir.join("git"));
        let program = found.find(is_program);
        Git {
            program,
            path,
            tried: Mutex::new(None),
        }
    }

    /// Git, if it works.
    fn program(&self) -> Result<&Path> {
        let program = self.program.as_deref().ok_or_else(|| {
            Error::unavailable(format!(
                "projects need git, and there is none in the PATH{}",
                how_to_install("")
            ))
        })?;
        let mut tried = self.tried.lock().unwrap_or_else(PoisonError::into_inner);
        match &*tried {
            Some((_, None)) => return Ok(program),
            Some((at, Some(e))) if at.elapsed() < REST => return Err(e.clone()),
            _ => {}
        }
        let is_apples = cfg!(target_os = "macos") && program == Path::new("/usr/bin/git");
        let tools = is_apples.then_some(Path::new("/usr/bin/xcode-select"));
        let wrong = try_out(program, tools, self.path.dirs(), TRY_TIME).err();
        *tried = Some((Instant::now(), wrong.clone()));
        wrong.map_or(Ok(program), Err)
    }

    pub fn path(&self) -> &SearchPath {
        &self.path
    }

    pub fn nowhere<'a>(&'a self, patience: Patience<'a>) -> Call<'a> {
        Call {
            git: self,
            patience,
            held: None,
            place: Place::Nowhere,
            at_most: None,
            refreshes: false,
            has_hooks: true,
            remote: None,
        }
    }
}

impl<'a> Call<'a> {
    pub fn in_repository(self, dir: &'a Path) -> Self {
        let place = Place::Repository(dir);
        Call { place, ..self }
    }

    /// In a worktree, whose `.git` somebody has looked at before.
    pub fn in_tree(self, dir: &'a Path) -> Self {
        let place = Place::Tree(dir);
        Call { place, ..self }
    }

    pub fn apart(self, apart: Apart<'a>) -> Self {
        let place = Place::Apart(apart);
        Call { place, ..self }
    }

    pub fn holding(self, lock: &'a File) -> Self {
        let held = Some(lock);
        Call { held, ..self }
    }

    pub fn at_most(self, limit: Option<Duration>) -> Self {
        Call {
            at_most: limit,
            ..self
        }
    }

    pub fn refreshing(self) -> Self {
        Call {
            refreshes: true,
            ..self
        }
    }

    /// For what is only between Rampe and the clone.
    pub fn without_hooks(self) -> Self {
        Call {
            has_hooks: false,
            ..self
        }
    }

    /// Knows a repository by [`REMOTE_BY_NAME`]. Its address can have a login in it, so it goes
    /// where no other user of the computer sees it.
    pub fn with_remote(self, url: &'a str) -> Self {
        let remote = Some(url);
        Call { remote, ..self }
    }

    /// Where the files are.
    pub fn dir(&self) -> Option<&'a Path> {
        match self.place {
            Place::Tree(dir) => Some(dir),
            Place::Apart(apart) => Some(apart.files),
            _ => None,
        }
    }

    fn command(&self) -> Result<Command> {
        let mut git = Command::new(self.git.program()?);
        for name in OF_ANOTHER_REPOSITORY {
            git.env_remove(name);
        }
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("RAMPE_") {
                git.env_remove(name);
            }
        }
        if let Some(url) = self.remote {
            // After those that the person has set in the same way.
            let count = std::env::var("GIT_CONFIG_COUNT").ok();
            let count: usize = count.and_then(|count| count.parse().ok()).unwrap_or(0);
            git.env("GIT_CONFIG_COUNT", (count + 1).to_string())
                .env(
                    format!("GIT_CONFIG_KEY_{count}"),
                    format!("remote.{REMOTE_BY_NAME}.url"),
                )
                .env(format!("GIT_CONFIG_VALUE_{count}"), url);
        }
        match self.place {
            Place::Nowhere => git.current_dir("/"),
            Place::Repository(dir) => git.current_dir(dir).arg("--git-dir").arg(dir),
            Place::Tree(dir) => git.current_dir(dir),
            Place::Apart(apart) => {
                if let Some(index) = apart.index {
                    git.env("GIT_INDEX_FILE", index);
                }
                git.current_dir(apart.files)
                    .arg("--git-dir")
                    .arg(apart.admin)
                    .arg("--work-tree")
                    .arg(apart.files)
                    // Nobody watches these files, and there is no submodule among them.
                    .args(["-c", "core.fsmonitor=false", "-c", "core.splitIndex=false"])
                    .args(["-c", "submodule.recurse=false"])
            }
        };
        git.args(["--no-pager", "--literal-pathspecs"])
            // Git would tidy up in the background, while the next command already works in the
            // same clone. Version 2.54.0 loses commits that way. The clone is set up like this
            // too, for whoever uses git in a worktree.
            .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
            // Somebody can have switched off that git tells of new files. Then they would be lost.
            .args(["-c", "status.showUntrackedFiles=all"])
            .args(
                (!self.has_hooks)
                    .then_some(["-c", "core.hooksPath=/dev/null"])
                    .into_iter()
                    .flatten(),
            )
            // Slower than this for a minute is not coming.
            .args(["-c", "http.lowSpeedLimit=1", "-c", "http.lowSpeedTime=60"])
            .env("PATH", self.git.path.dirs())
            // What it says is looked at here, and is in the language of whoever uses it otherwise.
            .env("LANGUAGE", "en")
            .env("GIT_ALLOW_PROTOCOL", PROTOCOLS)
            // Reading must not be in the way of an editor that uses git at the same time.
            .env("GIT_OPTIONAL_LOCKS", if self.refreshes { "1" } else { "0" })
            // All the ways to ask somebody. An empty program is none, and nobody looks further.
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "")
            .env("SSH_ASKPASS_REQUIRE", "never")
            .env("GCM_INTERACTIVE", "never")
            .env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", "true")
            .env("GIT_MERGE_AUTOEDIT", "no")
            // So that all of it can be ended.
            .process_group(0);
        Ok(git)
    }

    /// For work in the repository or the worktree.
    pub fn run<S: AsRef<OsStr>>(&self, args: impl IntoIterator<Item = S>) -> Result<Answer> {
        let mut command = self.command()?;
        command.args(args);
        self.finish(command, None, Limit::All(self.patience.local))
    }

    /// With text for its input. Only for what changes nothing, because it holds no lock.
    pub fn ask<S: AsRef<OsStr>>(
        &self,
        args: impl IntoIterator<Item = S>,
        input: Vec<u8>,
    ) -> Result<Answer> {
        let mut command = self.command()?;
        command.args(args);
        self.finish(command, Some(input), Limit::All(self.patience.local))
    }

    /// For what asks the remote.
    pub fn over_network<S: AsRef<OsStr>>(
        &self,
        args: impl IntoIterator<Item = S>,
    ) -> Result<Answer> {
        let ssh = self.ssh()?;
        let mut command = self.command()?;
        command.args(args);
        if let Some(ssh) = ssh {
            command.env("GIT_SSH_COMMAND", ssh);
        }
        // Otherwise it says nothing without a terminal.
        command.env("GIT_LFS_FORCE_PROGRESS", "1");
        let mut answer = self.finish(command, None, Limit::Silence(self.patience.network))?;
        if !answer.is_success() && answer.advice.is_none() {
            let url = self.run(["config", "--get", "remote.origin.url"])?;
            answer.advice = about_login(&answer.words, &text(&url.out));
        }
        Ok(answer)
    }

    /// The person's own ssh, told not to ask for a password or whether a host is the right one,
    /// and to notice when nobody answers. Something else than ssh would not know these options.
    fn ssh(&self) -> Result<Option<String>> {
        let own = match std::env::var("GIT_SSH_COMMAND") {
            Ok(command) if !command.trim().is_empty() => Some(command),
            _ => {
                let answer = self.run(["config", "--get", "core.sshCommand"])?;
                let command = text(&answer.out);
                (answer.status.success() && !command.is_empty()).then_some(command)
            }
        };
        if own.is_none() && std::env::var_os("GIT_SSH").is_some() {
            return Ok(None);
        }
        Ok(without_questions(own.as_deref().unwrap_or("ssh")))
    }

    fn finish(&self, mut command: Command, input: Option<Vec<u8>>, limit: Limit) -> Result<Answer> {
        let failed = |e: io::Error| Error::new(Kind::Io, format!("git could not be started: {e}"));
        if self.patience.has_stopped() {
            return Err(stopped());
        }
        command.stdin(match (&input, self.held) {
            (Some(_), _) => Stdio::piped(),
            (None, Some(lock)) => Stdio::from(lock.try_clone().map_err(failed)?),
            (None, None) => Stdio::null(),
        });
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().map_err(failed)?;
        drop(command);
        if let (Some(input), Some(mut pipe)) = (input, child.stdin.take()) {
            // Git says why if it doesn't want to hear all of it.
            std::thread::spawn(move || pipe.write_all(&input));
        }
        let out = child.stdout.take().map(Heard::new);
        let words = child.stderr.take().map(Heard::new);
        let group = Pid::from_child(&child);
        let start = Instant::now();
        let mut heard = (0, start);
        let mut told = String::new();
        let mut asked: Option<(Instant, Error)> = None;
        let mut pause = Duration::from_micros(500);
        let status = loop {
            // Signals are sent only between this check and the next, when the process id can't
            // have been given to another process yet.
            if let Some(status) = child.try_wait().map_err(failed)? {
                break status;
            }
            if let Limit::Silence(_) = limit {
                let size = |pipe: &Option<Heard>| pipe.as_ref().map_or(0, Heard::len);
                let size = size(&out) + size(&words);
                if size != heard.0 {
                    heard = (size, Instant::now());
                    let line = words.as_ref().and_then(Heard::progress);
                    if let (Some(tell), Some(line)) = (self.patience.progress, line)
                        && line != told
                    {
                        tell(&line);
                        told = line;
                    }
                }
            }
            match &asked {
                None => {
                    let why = match self.patience.has_stopped() {
                        true => Some(stopped()),
                        false => self.too_long(limit, start.elapsed(), heard.1.elapsed()),
                    };
                    if let Some(why) = why {
                        let _ = kill_process_group(group, Signal::TERM);
                        asked = Some((Instant::now(), why));
                    }
                }
                Some((since, _)) if since.elapsed() > STOP_TIME => {
                    let _ = kill_process_group(group, Signal::KILL);
                }
                Some(_) => {}
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(20));
        };
        // It can have ended well just before it heard of that.
        if let Some((_, why)) = asked.filter(|_| !status.success()) {
            return Err(why);
        }
        let out = out.map(Heard::all).unwrap_or_default();
        let words = readable(&words.map(Heard::all).unwrap_or_default());
        let is_damaged =
            !status.success() && is_damage(&words) && self.is_about_the_clone(&words, limit);
        let damage = is_damaged.then(|| self.about_damage()).flatten();
        Ok(Answer {
            status,
            out,
            advice: damage.or_else(|| about_lock(&words)),
            is_damaged,
            words,
        })
    }

    /// The clone that this is about. None for a repository that isn't Rampe's.
    fn repository(&self) -> Option<PathBuf> {
        let admin = match self.place {
            Place::Nowhere => return None,
            Place::Repository(dir) => return Some(dir.to_owned()),
            Place::Apart(apart) => apart.admin.to_owned(),
            // `gitdir: <clone>/worktrees/<name>`
            Place::Tree(dir) => {
                let said = std::fs::read_to_string(dir.join(".git")).ok()?;
                PathBuf::from(said.strip_prefix("gitdir: ")?.trim_end())
            }
        };
        admin.ancestors().nth(2).map(Path::to_owned)
    }

    /// Whether git speaks of something here. If it has asked the remote, that can be what is
    /// broken.
    fn is_about_the_clone(&self, words: &str, limit: Limit) -> bool {
        let (Limit::Silence(_), Some(clone)) = (limit, self.repository()) else {
            return true;
        };
        let real = std::fs::canonicalize(&clone).unwrap_or_else(|_| clone.clone());
        let is_named = |dir: &Path| words.contains(&*dir.to_string_lossy());
        let call = self.git.nowhere(self.patience);
        is_named(&clone)
            || is_named(&real)
            || call
                .in_repository(&clone)
                .run(["rev-list", "--quiet", "--objects", "--all"])
                .is_ok_and(|answer| is_damage(&answer.words))
    }

    /// What a person does when git can't read any more what it has written down.
    pub fn about_damage(&self) -> Option<String> {
        let clone = self.repository()?;
        let home = clone.parent()?;
        let name: Id = home.file_name()?.to_str()?.parse().ok()?;
        let settings = std::fs::read_to_string(home.join("project.toml")).ok()?;
        let Settings { url, dir, .. } = toml::from_str(&settings).ok()?;
        let mut add = ["rampe", "project", "add", url.as_str()]
            .map(str::to_owned)
            .to_vec();
        if !url.name().is_ok_and(|usual| usual == name) {
            add.extend(["--name".to_owned(), name.to_string()]);
        }
        if !Projects::usual_dir(&name).is_ok_and(|usual| usual == dir) {
            add.extend(["--dir".to_owned(), dir.display().to_string()]);
        }
        let mut names = disk::names(&dir).unwrap_or_default().into_iter();
        let half = match names.any(|name| name.starts_with('.') && name.ends_with(".rampe")) {
            true => " Rampe was at work there, so some can be in one that ends with `.rampe`.",
            false => "",
        };
        Some(format!(
            "git can't read any more what it has written down about `{name}`, as it happens when a computer goes off in the middle of something. Your files are all there, in the folders in {}.{half} To go on, give {} another name and run\n  {}\nThen open your branch again. That makes a new folder next to the old one. Copy into it what you have changed.",
            dir.display(),
            home.display(),
            arguments(&add)
        ))
    }

    /// Why it is time to end it.
    fn too_long(&self, limit: Limit, all: Duration, silent: Duration) -> Option<Error> {
        let what = match (limit, self.at_most) {
            (Limit::All(limit), _) if all > limit => {
                format!("it had come to no end after {} seconds", limit.as_secs())
            }
            (Limit::Silence(limit), _) if silent > limit => {
                format!("nothing was heard for {} seconds", limit.as_secs())
            }
            (Limit::Silence(_), Some(limit)) if all > limit => {
                format!("it was not done after {} seconds", limit.as_secs())
            }
            _ => return None,
        };
        let error = format!("git was stopped, because {what}");
        Some(Error::unreachable(error))
    }
}

/// What ends git by itself.
#[derive(Clone, Copy)]
enum Limit {
    All(Duration),
    /// Since it has printed something. It prints how far it is.
    Silence(Duration),
}

fn how_to_install(words: &str) -> &'static str {
    match cfg!(target_os = "macos") || words.contains("xcode-select") {
        true => ". `xcode-select --install` in a terminal brings it",
        false => "",
    }
}

/// Whether this is a git that projects can use. `tools` tells for the one that comes with a Mac
/// whether there is anything behind it, and opens no window about that.
fn try_out(program: &Path, tools: Option<&Path>, path: &OsStr, limit: Duration) -> Result<()> {
    let wrong = |why: &str| {
        let hint = how_to_install(why);
        Err(Error::unavailable(format!(
            "projects need git, and {} doesn't work{hint}{}{}",
            program.display(),
            if why.is_empty() { "" } else { ". It says: " },
            why
        )))
    };
    let run = |program: &Path, arg: &str| {
        let mut command = Command::new(program);
        command.arg(arg).env("PATH", path).stdin(Stdio::null());
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.process_group(0).spawn()?;
        let end = Instant::now() + limit;
        while child.try_wait()?.is_none() {
            if Instant::now() > end {
                let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
                let _ = child.wait();
                let seconds = limit.as_secs();
                let why = format!("nothing for {seconds} seconds, so it was stopped");
                return Err(io::Error::new(io::ErrorKind::TimedOut, why));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        child.wait_with_output()
    };
    if let Some(tools) = tools
        && !run(tools, "-p").is_ok_and(|output| output.status.success())
    {
        return wrong("");
    }
    let output = match run(program, "version") {
        Ok(output) => output,
        Err(e) => return wrong(&e.to_string()),
    };
    if !output.status.success() {
        return wrong(&readable(&output.stderr));
    }
    let said = text(&output.stdout);
    let mut numbers = said.trim_start_matches("git version ").split('.');
    let mut number = || numbers.next()?.parse::<u32>().ok();
    match (number(), number()) {
        (Some(major), Some(minor)) if (major, minor) < OLDEST => Err(Error::unavailable(format!(
            "projects need git {}.{} or newer, and {} is {major}.{minor}",
            OLDEST.0,
            OLDEST.1,
            program.display()
        ))),
        _ => Ok(()),
    }
}

/// Git makes a file with this name while it changes something, and leaves it if it is killed.
/// Nothing tells whose it is, so it is the person who removes it.
fn about_lock(words: &str) -> Option<String> {
    let (_, name) = words.split_once("Unable to create '")?;
    let (name, _) = name.split_once(".lock': File exists")?;
    Some(in_the_way(&format!("{name}.lock")))
}

pub(super) fn in_the_way(lock: &str) -> String {
    format!(
        "{lock} is in the way. A git that is at work there has made it, or one that was ended before it was done. If no git is at work there and this doesn't go away, delete that file and try again."
    )
}

/// Whether git says that something isn't as it has written it down.
fn is_damage(words: &str) -> bool {
    let has = |line: &str, parts: &[&str]| parts.iter().all(|part| line.contains(part));
    // The remote says so about itself.
    let mut lines = words.lines().filter(|line| !line.starts_with("remote: "));
    lines.any(|line| {
        has(line, &["object file ", " is empty"])
            || has(line, &["object ", " is corrupt"])
            || [
                "bad object ",
                "bad tree object ",
                "missing object ",
                "unable to read tree",
                "reference broken",
                "could not parse HEAD",
                "not a git repository",
                "index file smaller than expected",
                "index file corrupt",
            ]
            .iter()
            .any(|part| line.contains(part))
    })
}

/// Git can only use a login that it has already.
fn about_login(words: &str, url: &str) -> Option<String> {
    let has = |parts: &[&str]| parts.iter().any(|part| words.contains(part));
    let what = if has(&["Host key verification failed"]) {
        "ssh on this computer doesn't know the server yet, or it is another one than before"
    } else if has(&[
        "could not read Username",
        "could not read Password",
        "Authentication failed",
        "Permission denied (",
    ]) {
        "git on this computer has no login that works for this repository"
    } else {
        return None;
    };
    Some(format!(
        "{what}. Run this once in a terminal, where git can ask you, and then try again:\n  git ls-remote {}",
        masked(url)
    ))
}

fn stopped() -> Error {
    Error::unreachable("it was stopped before it was done")
}

/// What git says to a person. Its hints are about commands that nobody has typed here.
fn readable(words: &[u8]) -> String {
    let words = String::from_utf8_lossy(words);
    // Nor is what went well of interest when something didn't.
    let starts = ["hint:", "From ", "To ", " * [", " - [", "   "];
    let lines = words.lines();
    let lines = lines.filter(|line| !starts.iter().any(|start| line.starts_with(start)));
    // Progress is written over itself.
    let lines: Vec<_> = lines
        .filter_map(|line| line.rsplit('\r').find(|part| !part.trim().is_empty()))
        .filter(|line| !is_progress(line))
        .collect();
    let words = masked(lines.join("\n").trim());
    match words.char_indices().rev().nth(LONGEST_WORDS) {
        // The end says why.
        Some((start, _)) => format!("…{}", &words[start..]),
        None => words,
    }
}

/// `Receiving objects:  45% (450/1000)` or `Enumerating objects: 7, done.`
fn is_progress(line: &str) -> bool {
    let line = line.trim_end().trim_start_matches("remote: ");
    if (line.starts_with("Total ") && line.contains(" (delta "))
        || line.starts_with("Delta compression using ")
    {
        return true;
    }
    let Some((_, rest)) = line.split_once(": ") else {
        return false;
    };
    let rest = rest.trim_start();
    let after = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    after.len() < rest.len()
        && (after.is_empty() || after.starts_with("% (") || after.ends_with(", done."))
}

fn without_questions(command: &str) -> Option<String> {
    let first = command.trim_start();
    let first = match first.chars().next() {
        Some(quote @ ('"' | '\'')) => first[1..].split(quote).next(),
        _ => first.split_whitespace().next(),
    };
    let is_ssh = Path::new(first?).file_name() == Some(OsStr::new("ssh"));
    is_ssh.then(|| {
        format!(
            "{command} -o BatchMode=yes -o ConnectTimeout=20 -o ServerAliveInterval=15 -o ServerAliveCountMax=4"
        )
    })
}

/// What comes out of a pipe, read by a thread so that neither of two pipes gets full.
struct Heard {
    bytes: Arc<Mutex<Vec<u8>>>,
    ended: mpsc::Receiver<()>,
}

impl Heard {
    fn new(mut pipe: impl Read + Send + 'static) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let (end, ended) = mpsc::channel();
        let heard = bytes.clone();
        std::thread::spawn(move || {
            let mut buffer = [0; 16 * 1024];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => heard
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .extend(&buffer[..read]),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = end.send(());
        });
        Heard { bytes, ended }
    }

    fn len(&self) -> usize {
        let bytes = self.bytes.lock();
        bytes.unwrap_or_else(PoisonError::into_inner).len()
    }

    /// How far git was when it said that last.
    fn progress(&self) -> Option<String> {
        let bytes = self.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        let end = &bytes[bytes.len().saturating_sub(400)..];
        let end = String::from_utf8_lossy(end);
        let (whole, _) = end.rsplit_once(['\r', '\n'])?;
        let line = whole
            .rsplit(['\r', '\n'])
            .find(|line| !line.trim().is_empty())?;
        is_progress(line).then(|| line.trim_start_matches("remote: ").trim().to_owned())
    }

    fn all(self) -> Vec<u8> {
        let _ = self.ended.recv_timeout(DRAIN_TIME);
        std::mem::take(&mut self.bytes.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ssh_gets_options_for_ssh() {
        for command in [
            "ssh",
            "/usr/bin/ssh -i ~/.ssh/key",
            "\"/a b/ssh\" -v",
            "'/a b/ssh'",
        ] {
            let command = without_questions(command).unwrap();
            assert!(command.contains(" -o BatchMode=yes"), "{command}");
        }
        for command in ["plink -batch", "/opt/ssh/wrapper", "", "sshx"] {
            assert_eq!(without_questions(command), None, "{command}");
        }
    }

    #[test]
    fn words_are_for_people() {
        let words =
            b"Receiving: 1%\rReceiving: 100%\nhint: use git pull\nfatal: 'https://a:b@c/d'\n";
        assert_eq!(readable(words), "Receiving: 100%\nfatal: 'https://…@c/d'");
        let long = readable("x".repeat(100_000).as_bytes());
        assert!(long.chars().count() < LONGEST_WORDS + 10);
    }

    #[test]
    fn only_a_git_that_works_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let program = |name: &str, script: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let path = std::env::var_os("PATH").unwrap_or_default();
        let try_out = |git: &Path, tools: Option<&Path>| {
            let limit = Duration::from_secs(1);
            try_out(git, tools, &path, limit).map_err(|e| e.message)
        };
        let good = program("good", "echo 'git version 2.39.5 (Apple Git-154)'");
        assert_eq!(try_out(&good, None), Ok(()));
        let old = program("old", "echo git version 2.30.1");
        assert!(try_out(&old, None).unwrap_err().contains("2.38 or newer"));
        let stub = program("stub", "echo 'xcode-select: note: no tools' >&2; exit 1");
        let error = try_out(&stub, None).unwrap_err();
        assert!(error.contains("`xcode-select --install`") && error.contains("no tools"));
        // With what Apple has for that, it isn't even started.
        let mark = dir.path().join("mark");
        let window = program("window", &format!("touch '{}'", mark.display()));
        let (no, yes) = (program("no", "exit 2"), program("yes", "test \"$1\" = -p"));
        assert!(try_out(&window, Some(&no)).is_err());
        assert!(!mark.exists());
        assert_eq!(try_out(&good, Some(&yes)), Ok(()));
        // One that hangs is not waited for.
        let hangs = program("hangs", "sleep 60");
        assert!(try_out(&hangs, None).unwrap_err().contains("stopped"));
    }

    #[test]
    fn progress_is_not_an_error() {
        for line in [
            "Receiving objects:  45% (450/1000), 12.00 MiB | 3.00 MiB/s",
            "remote: Counting objects: 100% (3/3), done.",
            "Enumerating objects: 7, done.",
            "remote: Enumerating objects: 7",
            "remote: Total 1 (delta 0), reused 0 (delta 0), pack-reused 0 (from 0)        ",
        ] {
            assert!(is_progress(line), "{line}");
        }
        for line in [
            "fatal: could not read Username for 'https://example.com': terminal prompts disabled",
            "error: RPC failed; HTTP 408 curl 22",
            "remote: error: File x is 120.00 MB",
            "error: 5 files are missing",
        ] {
            assert!(!is_progress(line), "{line}");
        }
        let said = "Writing objects:  50% (1/2)\rWriting objects: 100% (2/2), done.\n\
                    To /srv/x\n ! [rejected] a -> b\nerror: failed\n";
        assert_eq!(
            readable(said.as_bytes()),
            "! [rejected] a -> b\nerror: failed"
        );
    }

    #[test]
    fn some_errors_say_what_to_do() {
        let lock = about_lock("fatal: Unable to create '/a b/index.lock': File exists.\n\nx");
        assert!(lock.unwrap().starts_with("/a b/index.lock is in the way"));
        assert_eq!(
            about_lock("fatal: Unable to create '/x.lock': Permission denied"),
            None
        );
        let url = "https://me:hunter2@example.com/x";
        let login = about_login("fatal: could not read Username for 'x'", url).unwrap();
        assert!(login.contains("git ls-remote https://") && !login.contains("hunter2"));
        assert_eq!(about_login("fatal: couldn't find remote ref x", url), None);
        for damage in [
            "error: object file /x/objects/14/5a is empty",
            "fatal: loose object 145a (stored in /x/objects/14/5a) is corrupt",
            "fatal: bad object HEAD",
            "fatal: missing object 145a for refs/heads/x",
            "fatal: cannot lock ref 'HEAD': unable to resolve reference 'x': reference broken",
            "fatal: /x/index: index file smaller than expected",
            "fatal: not a git repository: (null)",
        ] {
            assert!(is_damage(damage), "{damage}");
        }
        for other in [
            "remote: fatal: bad object HEAD",
            "fatal: '/x' does not appear to be a git repository",
            "error: pathspec 'object' did not match",
            "error: failed to push some refs to 'https://example.com/x'",
        ] {
            assert!(!is_damage(other), "{other}");
        }
    }
}
