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
use crate::git::OF_ANOTHER_REPOSITORY;
use crate::login::SearchPath;

use super::address::{PROTOCOLS, masked};

/// How long git may take to end after it was asked to. It removes its own lock files then.
const STOP_TIME: Duration = Duration::from_secs(5);

/// How long to wait for the rest of the output when git has ended but something it started, such
/// as a shared connection of ssh, still holds the pipe.
const DRAIN_TIME: Duration = Duration::from_secs(1);

/// Characters of what git says that go into an error.
const LONGEST_WORDS: usize = 4000;

/// How long somebody waits, and what makes them stop.
#[derive(Clone, Copy)]
pub struct Patience<'a> {
    /// Whoever sets it wants the work to end.
    pub stop: &'a AtomicBool,
    /// For another Rampe that is at work in the same place.
    pub lock: Duration,
    /// For each time that git asks the remote.
    pub network: Duration,
    /// For each thing that git does here. Getting files with LFS is one, and they come from
    /// somewhere else too.
    pub local: Duration,
}

impl<'a> Patience<'a> {
    /// That of somebody who has asked for something and waits for it.
    pub fn of_a_person(stop: &'a AtomicBool) -> Self {
        Patience {
            stop,
            lock: Duration::from_secs(30),
            network: Duration::from_secs(10 * 60),
            local: Duration::from_secs(60 * 60),
        }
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
}

impl Answer {
    pub fn code(&self) -> Option<i32> {
        self.status.code()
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
        Error::new(kind, format!("git could not {what}: {words}"))
    }
}

/// Text that git printed, without the end of its last line.
pub(super) fn text(out: &[u8]) -> String {
    String::from_utf8_lossy(out).trim_end().to_owned()
}

pub(super) struct Git {
    program: Option<PathBuf>,
    path: SearchPath,
}

/// One command in one place.
pub(super) struct Call<'a> {
    git: &'a Git,
    patience: Patience<'a>,
    /// What it holds as its input for as long as it runs. So a lock outlives a Rampe that was
    /// killed until git has ended too.
    held: Option<&'a File>,
    place: Place<'a>,
}

#[derive(Clone, Copy)]
enum Place<'a> {
    Nowhere,
    /// Named and not looked for, which also works where a person has told git to use no bare
    /// repository that it only finds.
    Repository(&'a Path),
    Tree(&'a Path),
}

impl Git {
    pub fn new(path: SearchPath) -> Self {
        let is_program = |file: &PathBuf| {
            std::fs::metadata(file)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        };
        let mut found = std::env::split_paths(path.dirs()).map(|dir| dir.join("git"));
        let program = found.find(is_program);
        Git { program, path }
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

    pub fn holding(self, lock: &'a File) -> Self {
        let held = Some(lock);
        Call { held, ..self }
    }

    fn command(&self) -> Result<Command> {
        let Some(program) = &self.git.program else {
            let hint = match cfg!(target_os = "macos") {
                true => ". `xcode-select --install` brings it",
                false => "",
            };
            return Err(Error::unavailable(format!(
                "projects need git, and there is none in the PATH{hint}"
            )));
        };
        let mut git = Command::new(program);
        for name in OF_ANOTHER_REPOSITORY {
            git.env_remove(name);
        }
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("RAMPE_") {
                git.env_remove(name);
            }
        }
        match self.place {
            Place::Nowhere => git.current_dir("/"),
            Place::Repository(dir) => git.current_dir(dir).arg("--git-dir").arg(dir),
            Place::Tree(dir) => git.current_dir(dir),
        };
        git.args(["--no-pager", "--literal-pathspecs"])
            // Somebody can have switched off that git tells of new files. Then they would be lost.
            .args(["-c", "status.showUntrackedFiles=all"])
            // Slower than this for a minute is not coming.
            .args(["-c", "http.lowSpeedLimit=1", "-c", "http.lowSpeedTime=60"])
            .env("PATH", self.git.path.dirs())
            .env("GIT_ALLOW_PROTOCOL", PROTOCOLS)
            // Reading must not be in the way of an editor that uses git at the same time.
            .env("GIT_OPTIONAL_LOCKS", "0")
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
        self.finish(command, None, self.patience.local)
    }

    /// With text for its input. Only for what changes nothing, because it holds no lock.
    pub fn ask<S: AsRef<OsStr>>(
        &self,
        args: impl IntoIterator<Item = S>,
        input: Vec<u8>,
    ) -> Result<Answer> {
        let mut command = self.command()?;
        command.args(args);
        self.finish(command, Some(input), self.patience.local)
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
        self.finish(command, None, self.patience.network)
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

    fn finish(
        &self,
        mut command: Command,
        input: Option<Vec<u8>>,
        limit: Duration,
    ) -> Result<Answer> {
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
        let end = Instant::now() + limit;
        let mut asked: Option<(Instant, Error)> = None;
        let mut pause = Duration::from_micros(500);
        let status = loop {
            // Signals are sent only between this check and the next, when the process id can't
            // have been given to another process yet.
            if let Some(status) = child.try_wait().map_err(failed)? {
                break status;
            }
            match &asked {
                None => {
                    let why = match self.patience.has_stopped() {
                        true => Some(stopped()),
                        false => (Instant::now() > end).then(|| too_slow(limit)),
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
        let words = words.map(Heard::all).unwrap_or_default();
        Ok(Answer {
            status,
            out,
            words: readable(&words),
        })
    }
}

fn stopped() -> Error {
    Error::unreachable("it was stopped before it was done")
}

fn too_slow(limit: Duration) -> Error {
    Error::unreachable(format!(
        "git was stopped, because it had come to no end after {} seconds",
        limit.as_secs()
    ))
}

/// What git says to a person. Its hints are about commands that nobody has typed here.
fn readable(words: &[u8]) -> String {
    let words = String::from_utf8_lossy(words);
    let lines = words.lines().filter(|line| !line.starts_with("hint:"));
    // Progress is written over itself.
    let lines: Vec<_> = lines
        .filter_map(|line| line.rsplit('\r').find(|part| !part.trim().is_empty()))
        .collect();
    let words = masked(lines.join("\n").trim());
    match words.char_indices().rev().nth(LONGEST_WORDS) {
        // The end says why.
        Some((start, _)) => format!("…{}", &words[start..]),
        None => words,
    }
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
}
