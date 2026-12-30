//! Asking git about the repository around a manifest.
//!
//! Reading a repository can run programs: its configuration names some that git starts to find out
//! what changed, to convert files or to check a signature. Publishing only wants to know, so
//! nothing that a repository says is started here. What the person configured for all of their
//! repositories, such as the filter of Git LFS, still is.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::error::{Error, Result};
use crate::model::{Commit, PlainPath, is_commit};

/// They say which repository is meant or what is in it, and are set where a hook of another one
/// publishes. With `GIT_CONFIG`, `git config` reads that file and `git status` doesn't, so the
/// filters of the repository would not be found. What says how git looks for the repository, or
/// adds to the person's own configuration, stays.
pub(crate) const OF_ANOTHER_REPOSITORY: [&str; 15] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_ATTR_SOURCE",
    "GIT_COMMON_DIR",
    "GIT_CONFIG",
    "GIT_DIR",
    "GIT_GRAFT_FILE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_NAMESPACE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_REFERENCE_BACKEND",
    "GIT_REPLACE_REF_BASE",
    "GIT_SHALLOW_FILE",
    "GIT_WORK_TREE",
];

/// Values for `--config-env`, which takes a setting whatever is in its name.
const NOTHING: &str = "RAMPE_GIT_NOTHING";
const FALSE: &str = "RAMPE_GIT_FALSE";

fn command(dir: &Path) -> Command {
    let mut git = Command::new("git");
    for name in OF_ANOTHER_REPOSITORY {
        git.env_remove(name);
    }
    git.arg("-C")
        .arg(dir)
        .arg("--no-pager")
        // Asked for changed files, and by `ls-files` too.
        .args(["-c", "core.fsmonitor=false"])
        // No command in here runs a hook, as long as none writes the index. In case one does.
        .args(["-c", "core.hooksPath=/dev/null"])
        // `git log` would start `gpg.program`.
        .args(["-c", "log.showSignature=false"])
        // Reading leaves the index as it is.
        .env("GIT_OPTIONAL_LOCKS", "0")
        // A partial clone would get what is missing through `core.sshCommand` or a helper. The
        // second is for a git that doesn't know the first.
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "none")
        .env("GIT_TERMINAL_PROMPT", "0")
        // `git replace` puts another commit in the place of one, on this computer only. The record
        // names the real one.
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env(NOTHING, "")
        .env(FALSE, "false")
        .stdin(Stdio::null());
    git
}

fn succeeded(command: &mut Command) -> Option<Vec<u8>> {
    let output = command.output().ok()?;
    output.status.success().then_some(output.stdout)
}

/// What git prints, or nothing if this isn't a repository or git isn't installed.
fn text(dir: &Path, args: &[&str]) -> Option<String> {
    let output = succeeded(command(dir).args(args))?;
    Some(String::from_utf8_lossy(&output).trim().to_owned())
}

/// The commit that the working tree is based on now.
pub(crate) fn head(dir: &Path) -> Option<String> {
    text(dir, &["rev-parse", "HEAD"])
}

/// Where the repository is. `None` if there is none, or no commit in it yet.
pub(crate) fn commit(dir: &Path) -> Option<Commit> {
    let id = head(dir)?;
    Some(Commit {
        id,
        dirty: !changes(dir)?.is_empty(),
    })
}

/// The files that are not as the commit has them, and those that git doesn't know.
pub(crate) fn changes(dir: &Path) -> Option<Vec<PathBuf>> {
    let (changed, unknown) = status(dir)?;
    Some([changed, unknown].concat())
}

/// The same, those that git doesn't know apart. The paths start at the top of the repository, and
/// a directory without any file that git knows is one of them.
pub(crate) fn status(dir: &Path) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut status = command(dir);
    status.args(without_filters(dir)?);
    let args = ["status", "--porcelain", "-z", "--no-renames"];
    let changes = succeeded(status.args(args).arg("--untracked-files=normal"))?;
    let (mut changed, mut unknown) = (Vec::new(), Vec::new());
    // `XY name`
    for entry in changes.split(|b| *b == 0) {
        let Some(name) = entry.get(3..) else { continue };
        let kind = match entry.starts_with(b"??") {
            true => &mut unknown,
            false => &mut changed,
        };
        kind.push(PathBuf::from(OsStr::from_bytes(name)));
    }
    Some((changed, unknown))
}

/// Where the directory is in its repository.
pub(crate) fn prefix(dir: &Path) -> Option<PathBuf> {
    text(dir, &["rev-parse", "--show-prefix"]).map(PathBuf::from)
}

/// Whether the directory is the top of its working tree.
pub(crate) fn is_top(dir: &Path) -> bool {
    prefix(dir).is_some_and(|prefix| prefix.as_os_str().is_empty())
}

/// The branch that the working tree is on. `None` if it is on none.
pub(crate) fn branch(dir: &Path) -> Option<String> {
    let head = text(dir, &["symbolic-ref", "--quiet", "HEAD"])?;
    Some(head.strip_prefix("refs/heads/")?.to_owned())
}

/// The commit of a branch here.
pub(crate) fn tip(dir: &Path, branch: &str) -> Option<String> {
    let name = format!("refs/heads/{branch}");
    text(dir, &["rev-parse", "--verify", "--quiet", &name])
}

pub(crate) fn remotes(dir: &Path) -> Vec<String> {
    let remotes = text(dir, &["remote"]).unwrap_or_default();
    remotes.lines().map(str::to_owned).collect()
}

/// As it is written down there, and not as other settings change it.
pub(crate) fn setting(dir: &Path, name: &str) -> Option<String> {
    text(dir, &["config", "--get", name])
}

/// Whether `of` goes on from `commit`. `None` if it isn't here.
pub(crate) fn is_ancestor(dir: &Path, commit: &str, of: &str) -> Option<bool> {
    let mut git = command(dir);
    git.args(["merge-base", "--is-ancestor", commit, of]);
    match git.output().ok()?.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// Whether a commit is on a branch of a remote, by what the last push or fetch has left here.
pub(crate) fn is_at_remote(dir: &Path, remote: &str, commit: &str) -> bool {
    let place = format!("refs/remotes/{remote}/");
    let args = ["for-each-ref", "--count=1", "--contains", commit, &place];
    text(dir, &args).is_some_and(|found| !found.is_empty())
}

/// What commits have at some paths, as git calls it.
pub(crate) type Content = Vec<Option<String>>;

/// For `git cat-file --batch-check` with [`CONTENTS`], from the top of the repository.
pub(crate) fn ask_contents(commits: &[&str], paths: &[PlainPath]) -> String {
    let mut questions = String::new();
    for commit in commits {
        questions += &format!("{commit}^{{commit}}\n");
        for path in paths {
            questions += &format!("{commit}:{path}\n");
        }
    }
    questions
}

pub(crate) const CONTENTS: [&str; 2] = ["cat-file", "--batch-check=%(objectname) %(objecttype)"];

/// Reads the answer. It has nothing for a commit that isn't here.
pub(crate) fn read_contents(
    answer: &str,
    commits: &[&str],
    paths: &[PlainPath],
) -> BTreeMap<String, Content> {
    let answers: Content = answer
        .lines()
        .map(|line| {
            let (object, kind) = line.split_once(' ')?;
            let is_known = is_commit(object) && matches!(kind, "blob" | "tree" | "commit");
            is_known.then(|| object.to_owned())
        })
        .collect();
    let each = answers.chunks(paths.len() + 1).zip(commits);
    let known = each.filter(|(answers, _)| answers[0].is_some());
    known
        .map(|(answers, commit)| ((*commit).to_owned(), answers[1..].to_vec()))
        .collect()
}

/// What each of these commits has at some paths. They have to be whole ids.
pub(crate) fn contents(
    dir: &Path,
    commits: &[&str],
    paths: &[PlainPath],
) -> Option<BTreeMap<String, Content>> {
    let mut git = command(dir);
    git.args(CONTENTS).stdin(Stdio::piped());
    git.stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = git.spawn().ok()?;
    let mut input = child.stdin.take()?;
    let questions = ask_contents(commits, paths);
    // On its own, because git answers while it still reads.
    let writing = std::thread::spawn(move || input.write_all(questions.as_bytes()));
    let output = child.wait_with_output().ok()?;
    writing.join().ok()?.ok()?;
    let answer = String::from_utf8_lossy(&output.stdout);
    let is_whole = output.status.success();
    is_whole.then(|| read_contents(&answer, commits, paths))
}

/// A file of a commit, if that is here and has it.
pub(crate) fn file_at(dir: &Path, commit: &str, name: &str) -> Option<String> {
    let file = succeeded(command(dir).args(["cat-file", "blob", &format!("{commit}:{name}")]))?;
    String::from_utf8(file).ok()
}

/// The first line of a commit's message.
pub(crate) fn subject(dir: &Path, commit: &Commit) -> Option<String> {
    text(dir, &["log", "-1", "--format=%s", &commit.id])
}

/// To tell whether a file changed, `git status` sends it through the filter that its attributes
/// name, and the configuration says which program that is. This switches off those that the
/// repository's own configuration names, and gives a name back to whatever it has outside.
fn without_filters(dir: &Path) -> Option<Vec<OsString>> {
    let args = ["config", "-z", "--show-scope", "--get-regexp", r"^filter\."];
    let output = command(dir).args(args).output().ok()?;
    // 1 means that there are none.
    if !matches!(output.status.code(), Some(0 | 1)) {
        return None;
    }
    let mut own = BTreeMap::new();
    let mut parts = output.stdout.split(|b| *b == 0);
    while let (Some(scope), Some(setting)) = (parts.next(), parts.next()) {
        let (name, value) = match setting.iter().position(|b| *b == b'\n') {
            Some(end) => (&setting[..end], Some(&setting[end + 1..])),
            None => (setting, None),
        };
        // From the outermost to the innermost, so the last one from outside is what counts there.
        let outside = own.entry(name).or_insert((false, None));
        match scope {
            b"local" | b"worktree" => outside.0 = true,
            _ => outside.1 = Some(value),
        }
    }
    let mut args = Vec::new();
    for (name, (is_own, outside)) in own {
        if !is_own {
            continue;
        }
        let setting = match outside {
            Some(Some(value)) if !name.contains(&b'=') => {
                args.push("-c".into());
                [name, b"=", value].concat()
            }
            _ => {
                args.push("--config-env".into());
                let value = match name.ends_with(b".required") {
                    true => FALSE,
                    false => NOTHING,
                };
                [name, b"=", value.as_bytes()].concat()
            }
        };
        args.push(OsString::from_vec(setting));
    }
    Some(args)
}

/// What git knows about the files of a directory. Names are as git has them, whatever is in them.
#[derive(Debug, Default)]
pub(crate) struct Files {
    /// Where the directory is in its repository, empty at the top. The others start there.
    pub dir: PathBuf,
    pub tracked: Vec<PathBuf>,
    /// Neither tracked nor ignored. A repository in the repository is one name with a `/`.
    pub unknown: Vec<PathBuf>,
    pub submodules: Vec<PathBuf>,
    /// Those that a sparse checkout leaves out, and those that git was told not to look at.
    pub unwatched: Vec<PathBuf>,
}

/// All files in `dir` and below it, which is in a working tree.
pub(crate) fn files(dir: &Path) -> Result<Files> {
    let run = |args: &[&str]| -> Result<Vec<u8>> {
        let output = command(dir).args(args).output();
        let output = output.map_err(|e| {
            Error::invalid(format!(
                "[source] publishes the files that git tracks, and git could not be started: {e}"
            ))
        })?;
        let Output { status, stdout, .. } = &output;
        match status.success() {
            true => Ok(stdout.clone()),
            false => Err(Error::invalid(format!(
                "[source] publishes the files that git tracks, and git finds none for {}: {}",
                dir.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ))),
        }
    };
    let place = run(&["rev-parse", "--is-inside-work-tree", "--show-prefix"])?;
    let mut below = match place.strip_prefix(b"true\n") {
        Some(below) => below.strip_suffix(b"\n").unwrap_or(below),
        None => {
            return Err(Error::invalid(format!(
                "[source] publishes the files that git tracks, and {} is in no working tree",
                dir.display()
            )));
        }
    };
    below = below.strip_suffix(b"/").unwrap_or(below);
    // One question, so that the answers are about the same moment.
    let args = ["ls-files", "-z", "-v", "--stage", "--cached", "--others"];
    let mut files = parse(&run(&[&args[..], &["--exclude-standard"]].concat())?)?;
    files.dir = PathBuf::from(OsStr::from_bytes(below));
    Ok(files)
}

/// Reads entries such as `? new.txt` and `H 100644 <id> 0<tab>src/main.rs`, each ended by a zero.
fn parse(listing: &[u8]) -> Result<Files> {
    let strange = || Error::invalid("git lists the files in a way that this Rampe doesn't know");
    let path = |bytes: &[u8]| PathBuf::from(OsStr::from_bytes(bytes));
    let mut files = Files::default();
    let mut rest = listing;
    while !rest.is_empty() {
        let end = rest.iter().position(|b| *b == 0).ok_or_else(strange)?;
        let entry = &rest[..end];
        rest = &rest[end + 1..];
        if let Some(name) = entry.strip_prefix(b"? ") {
            files.unknown.push(path(name));
            continue;
        }
        let tab = entry.iter().position(|b| *b == b'\t').ok_or_else(strange)?;
        let name = path(&entry[tab + 1..]);
        let known: Vec<_> = entry[..tab].split(|b| *b == b' ').collect();
        let [&[tag], mode, _, _] = known[..] else {
            return Err(strange());
        };
        match (mode, tag) {
            (b"160000", _) => files.submodules.push(name),
            (_, b'S') => files.unwatched.push(name),
            (_, tag) if tag.is_ascii_lowercase() => files.unwatched.push(name),
            (b"100644" | b"100755" | b"120000", _) => files.tracked.push(name),
            _ => return Err(strange()),
        }
    }
    // While a merge isn't finished, a file is listed once for each side.
    for list in [&mut files.tracked, &mut files.submodules] {
        list.dedup();
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_taken_as_they_are() {
        let id = "0123456789012345678901234567890123456789";
        let entry = |tag: &str, mode: &str, name: &str| format!("{tag} {mode} {id} 0\t{name}\0");
        let listing = [
            "? new\n? H 100644\0".to_owned(),
            "? nested/\0".to_owned(),
            entry("H", "100644", "a\tb \"c\"\n? d"),
            entry("M", "100755", "both"),
            entry("M", "100755", "both"),
            entry("H", "120000", "link"),
            entry("H", "160000", "module"),
            entry("S", "100644", "sparse"),
            entry("h", "100644", "assumed"),
        ];
        let files = parse(listing.concat().as_bytes()).unwrap();
        let names = |paths: &[PathBuf]| -> Vec<String> {
            paths.iter().map(|p| p.display().to_string()).collect()
        };
        assert_eq!(names(&files.unknown), ["new\n? H 100644", "nested/"]);
        assert_eq!(names(&files.tracked), ["a\tb \"c\"\n? d", "both", "link"]);
        assert_eq!(names(&files.submodules), ["module"]);
        assert_eq!(names(&files.unwatched), ["sparse", "assumed"]);
        for bad in [
            "H 100644 x 0\tname",
            "name\0",
            "H 040000 x 0\tname\0",
            "H 100644 0\tname\0",
            "HH 100644 x 0\tname\0",
            "\0",
        ] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad:?}");
        }
    }
}
