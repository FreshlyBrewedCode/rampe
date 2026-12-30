//! The `PATH` that a person's login shell has.
//!
//! A program that a Mac opened from the Finder has only the system's own programs in its `PATH`.
//! Building needs the person's, and only their shell knows those. So it is asked for this one
//! value. A profile may print anything besides, so the value comes between marks that nothing can
//! print by accident, and nothing else that the shell says is looked at.
//!
//! The shell reads what it reads for a login, such as `.zprofile` and `.zshenv`. It isn't an
//! interactive one: those expect a terminal, and may start something in it or ask.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process_group};

use crate::files;
use crate::model::arguments;

/// How long a shell may take.
const PATIENCE: Duration = Duration::from_secs(5);

/// How long it may take to end by itself once it has said the value.
const FAREWELL: Duration = Duration::from_millis(500);

/// All that it may print until then.
const LARGEST_OUTPUT: usize = 1024 * 1024;

/// Far more than anybody has, and little enough for every system to start a program with.
const LARGEST_VALUE: usize = 32 * 1024;

/// Where to look for the programs that are on this computer, and who said so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchPath {
    /// Only absolute paths.
    dirs: OsString,
    from: String,
}

/// The shell that this person logs in with, as the system has told this process.
pub fn shell() -> PathBuf {
    let shell = std::env::var_os("SHELL").map(PathBuf::from);
    let usual = match cfg!(target_os = "macos") {
        true => "/bin/zsh",
        false => "/bin/sh",
    };
    shell
        .filter(|shell| shell.is_absolute())
        .unwrap_or_else(|| usual.into())
}

impl SearchPath {
    /// Asks a login `shell` and waits five seconds at most, or until `go_on` says no. If that comes
    /// to nothing, it is the `PATH` of this process.
    pub fn from_shell(shell: &Path, go_on: &dyn Fn() -> bool) -> Self {
        let own = std::env::var_os("PATH");
        Self::ask(shell, own.as_deref(), PATIENCE, go_on)
    }

    /// The `PATH` of this process, for what somebody starts in a terminal.
    pub fn of_this_process() -> Self {
        let (dirs, _) = absolute(&std::env::var_os("PATH").unwrap_or_default());
        let from = "which Rampe was started with".to_owned();
        SearchPath { dirs, from }
    }

    fn ask(
        shell: &Path,
        own: Option<&OsStr>,
        patience: Duration,
        go_on: &dyn Fn() -> bool,
    ) -> Self {
        let shown = arguments(&[shell.display().to_string()]);
        let answer = ask(shell, patience, go_on).and_then(|value| {
            let (dirs, left_out) = absolute(&value);
            match dirs.is_empty() {
                true => Err("has none with an absolute path in it"),
                false => Ok((dirs, left_out)),
            }
        });
        let (dirs, mut from, left_out) = match answer {
            Ok((dirs, left_out)) => (dirs, format!("from the login shell {shown}"), left_out),
            Err(why) => {
                let (dirs, left_out) = absolute(own.unwrap_or_default());
                let from =
                    format!("which Rampe was started with, because the login shell {shown} {why}");
                (dirs, from, left_out)
            }
        };
        if left_out > 0 {
            from += ", without what is no absolute path in it";
        }
        SearchPath { dirs, from }
    }

    pub(crate) fn dirs(&self) -> &OsStr {
        &self.dirs
    }

    /// Which one it is and where it came from, for a log.
    pub(crate) fn line(&self) -> String {
        let dirs = arguments(&[self.dirs.to_string_lossy().into_owned()]);
        format!("[rampe: PATH={dirs}, {}]\n", self.from)
    }
}

/// The absolute parts of a `PATH`, and how many others there were. The system would look for an
/// empty one or `bin` in the directory that a program starts in, and there is what a release
/// brought.
fn absolute(path: &OsStr) -> (OsString, usize) {
    let (dirs, others): (Vec<_>, Vec<_>) =
        std::env::split_paths(path).partition(|dir| dir.is_absolute());
    // They came from such a list, so none has a colon in it.
    let dirs = std::env::join_paths(dirs).unwrap_or_default();
    let nothing_there = path.is_empty();
    (dirs, if nothing_there { 0 } else { others.len() })
}

/// A shell and all that it started. What still runs when nobody waits any more is killed.
struct Asked(Child);

impl Asked {
    /// Lets it end by itself, which it is about to do.
    fn part(mut self) {
        let end = Instant::now() + FAREWELL;
        while Instant::now() < end {
            if !matches!(self.0.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        // Once somebody has heard how it ended, its number can belong to another process.
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = kill_process_group(Pid::from_child(&self.0), Signal::KILL);
            let _ = self.0.wait();
        }
    }
}

/// The value as the shell has it, or what is wrong, to follow its name.
fn ask(
    shell: &Path,
    patience: Duration,
    go_on: &dyn Fn() -> bool,
) -> Result<OsString, &'static str> {
    if !shell.is_file() {
        return Err("isn't there");
    }
    let marks = [files::random_hex::<8>(), files::random_hex::<8>()];
    let [Ok(one), Ok(two)] = marks else {
        return Err("can't be asked without random numbers");
    };
    // Every shell passes `PATH` on in the same way, whatever it calls it itself. The words are the
    // same in all of them too. The two halves of a mark are together only in what this prints, so
    // that a shell that prints its commands doesn't print a mark.
    let question = format!(r#"/bin/sh -c 'printf "%s%s[%s]%s%s" {one} {two} "$PATH" {one} {two}'"#);
    let mut command = Command::new(shell);
    command
        .args(["-l", "-c", &question])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let home = home.filter(|home| home.is_absolute() && home.is_dir());
    command.current_dir(home.unwrap_or_else(|| "/".into()));
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("RAMPE_") {
            command.env_remove(name);
        }
    }
    let end = Instant::now() + patience;
    let mut child = command.spawn().map_err(|_| "can't be started")?;
    let output = child.stdout.take();
    let asked = Asked(child);
    let Some(mut output) = output else {
        return Err("can't be heard");
    };
    // A thread of its own, because something that the profile has left behind can hold the pipe
    // open for ever.
    let (send, parts) = mpsc::sync_channel::<Vec<u8>>(4);
    std::thread::spawn(move || {
        let mut buffer = [0; 16 * 1024];
        while let Ok(read @ 1..) = output.read(&mut buffer) {
            if send.send(buffer[..read].to_vec()).is_err() {
                return;
            }
        }
    });
    let (before, after) = (format!("{one}{two}["), format!("]{one}{two}"));
    let mut said = Vec::new();
    loop {
        if !go_on() {
            return Err("was asked and somebody stopped that");
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("took too long to say its own");
        }
        match parts.recv_timeout(left.min(Duration::from_millis(50))) {
            Ok(part) => said.extend(part),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Err("ended without saying its own"),
        }
        if let Some(value) = between(&said, before.as_bytes(), after.as_bytes()) {
            let value = value.to_vec();
            asked.part();
            return match value.len() {
                0 => Err("has none"),
                1..=LARGEST_VALUE if !value.contains(&0) => Ok(OsString::from_vec(value)),
                _ => Err("has one that can't be used"),
            };
        }
        if said.len() > LARGEST_OUTPUT {
            return Err("printed too much");
        }
    }
}

fn between<'a>(text: &'a [u8], before: &[u8], after: &[u8]) -> Option<&'a [u8]> {
    let find = |text: &[u8], what: &[u8]| text.windows(what.len()).position(|part| part == what);
    let start = find(text, before)? + before.len();
    let rest = &text[start..];
    Some(&rest[..find(rest, after)?])
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// What this process has, with something in it that nothing may be looked for in.
    const OWN: &str = "/own/bin:rel:/bin";

    /// A shell that does this before or instead of what it was asked. `$3` is the question.
    struct Shell(tempfile::TempDir);

    impl Shell {
        fn new(script: &str) -> Self {
            let shell = Shell(tempfile::tempdir().unwrap());
            fs::write(shell.path(), format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(shell.path(), fs::Permissions::from_mode(0o755)).unwrap();
            shell
        }

        fn path(&self) -> PathBuf {
            self.0.path().join("shell")
        }

        fn ask(&self) -> SearchPath {
            // Long enough for a computer that does a lot besides.
            self.ask_for(Duration::from_secs(20))
        }

        fn ask_for(&self, patience: Duration) -> SearchPath {
            // Another test that starts a program just then holds the script open for a moment.
            for _ in 0..50 {
                let path = SearchPath::ask(&self.path(), Some(OsStr::new(OWN)), patience, &|| true);
                if !path.from.contains("can't be started") {
                    return path;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("it never starts")
        }
    }

    #[track_caller]
    fn says(path: &SearchPath, dirs: &str) {
        assert_eq!(path.dirs(), dirs, "{path:?}");
        assert!(path.from.starts_with("from the login shell /"), "{path:?}");
    }

    /// It is the one of this process then, and says why.
    #[track_caller]
    fn is_own(path: &SearchPath, why: &str) {
        assert_eq!(path.dirs(), "/own/bin:/bin");
        assert!(path.from.starts_with("which Rampe was started with"));
        assert!(path.from.contains(why), "{why}: {path:?}");
        assert!(path.from.ends_with("no absolute path in it"), "{path:?}");
    }

    #[test]
    fn a_login_shell_says_its_path() {
        let shell = Shell::new("[ \"$1 $2\" = '-l -c' ] || exit 1\nPATH=/a/b:/bin; eval \"$3\"");
        let path = shell.ask();
        says(&path, "/a/b:/bin");
        let line = path.line();
        assert!(line.starts_with("[rampe: PATH=/a/b:/bin, from the login shell /"));
        assert!(line.ends_with("/shell]\n"), "{line}");
        // The real one of every computer.
        let real = SearchPath::ask(Path::new("/bin/sh"), None, PATIENCE, &|| true);
        assert!(real.from.starts_with("from the login shell /bin/sh"));
    }

    #[test]
    fn whatever_else_a_shell_prints_doesnt_count() {
        let noisy = [
            // Banners before and after, without an end of line, and on both ways out.
            "echo Welcome; echo 'PATH=/bad'; printf '[/bad]'; echo /bad >&2; eval \"$3\"; echo /bad",
            // Its own commands, on the way that is read.
            "exec 2>&1; set -xv; echo \"$3\"; eval \"$3\"; echo \"$3\"",
            // No text.
            "printf '\\377\\000\\033[2J'; eval \"$3\"",
            // A lot, but not too much.
            "head -c 900000 /dev/zero; eval \"$3\"",
        ];
        let own = absolute(&std::env::var_os("PATH").unwrap()).0;
        let expected = format!("/a:{}:/z", own.to_str().unwrap());
        for script in noisy {
            let shell = Shell::new(&format!("PATH=/a:$PATH:/z\n{script}"));
            says(&shell.ask(), &expected);
        }
    }

    #[test]
    fn a_shell_that_says_nothing_useful_is_said_so() {
        for (script, why) in [
            ("exit 0", "ended without saying"),
            ("echo /bad:/worse", "ended without saying"),
            ("exit 7", "ended without saying"),
            ("kill -9 $$", "ended without saying"),
            // It has the question and not the mark.
            ("echo \"$3\"", "ended without saying"),
            ("PATH=; export PATH; eval \"$3\"", "has none"),
            ("PATH=bin:.::../x; eval \"$3\"", "no absolute"),
            ("head -c 3000000 /dev/zero; eval \"$3\"", "too much"),
            ("while :; do echo again; done", "too much"),
            (
                "PATH=/$(head -c 40000 /dev/zero | tr '\\0' x); eval \"$3\"",
                "can't be used",
            ),
        ] {
            let path = Shell::new(script).ask();
            is_own(&path, why);
        }
        for missing in ["/no/such/shell", "/"] {
            let own = Some(OsStr::new(OWN));
            let path = SearchPath::ask(Path::new(missing), own, PATIENCE, &|| true);
            is_own(&path, "isn't there");
        }
        // Nobody has any, and that is no way to look into the current directory.
        let path = SearchPath::ask(Path::new("/no/such/shell"), None, PATIENCE, &|| true);
        assert_eq!(path.dirs(), "");
        assert!(path.line().contains("PATH=\"\", which"));
    }

    #[test]
    fn a_shell_that_ends_badly_after_it_has_said_it_counts() {
        says(&Shell::new("PATH=/a; eval \"$3\"; exit 3").ask(), "/a");
    }

    #[test]
    fn only_absolute_parts_count() {
        let path = Shell::new("PATH=':/a:.:rel/bin:/b/../c::~/x'; eval \"$3\"").ask();
        says(&path, "/a:/b/../c");
        assert!(path.from.ends_with("no absolute path in it"));
        // A name can have anything in it, and is one line in a log all the same.
        let path = Shell::new("PATH='/a\n[rampe ok]\u{202e}'; eval \"$3\"").ask();
        let line = path.line();
        assert_eq!(line.lines().count(), 1, "{line}");
        assert!(line.contains(r#"PATH="/a\n[rampe ok]\u{202e}", from"#));
    }

    #[test]
    fn a_slow_shell_is_not_waited_for() {
        let marks = tempfile::tempdir().unwrap();
        let mark = marks.path().join("mark");
        // What it has started is ended with it.
        let script = format!("(sleep 2; echo late > '{}') & sleep 60", mark.display());
        let start = Instant::now();
        let path = Shell::new(&script).ask_for(Duration::from_millis(700));
        is_own(&path, "took too long");
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_secs(3));
        assert!(!mark.exists());

        // Nor once it has said it, and nor for what goes on with its output in the hand.
        for after in ["$sleep 60", "$sleep 60 & exit"] {
            let start = Instant::now();
            let script = format!("sleep=$(command -v sleep); PATH=/a; eval \"$3\"; {after}");
            says(&Shell::new(&script).ask(), "/a");
            assert!(start.elapsed() < Duration::from_secs(10), "{after}");
        }

        // Somebody doesn't want it any more.
        let shell = Shell::new("sleep 60");
        let own = Some(OsStr::new(OWN));
        let start = Instant::now();
        let path = SearchPath::ask(&shell.path(), own, PATIENCE, &|| false);
        is_own(&path, "stopped");
        assert!(start.elapsed() < Duration::from_secs(4));
    }
}
