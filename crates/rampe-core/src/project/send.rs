//! Sending what a person has changed: committing it and pushing the side branch.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::{Error, Kind, Result};
use crate::model::{Id, check_text, printable, size_text};

use super::git::{Call, Patience, text};
use super::names::Side;
use super::tree::{ChangeKind, State, Tree, shown, some_of};
use super::{Projects, Refs, SENT, is_commit};

/// Files with more bytes than this are only sent if somebody says so. Git keeps every version of
/// them for ever, and many servers refuse them.
pub const LARGE: u64 = 50_000_000;

/// Bytes of a message.
const LONGEST: usize = 64 * 1024;

/// How often a number that somebody else has taken is given up for the next.
const ATTEMPTS: usize = 20;

#[derive(Clone, Copy, Debug, Default)]
pub struct Sending<'a> {
    /// The person's words. The names of the files if not given.
    pub message: Option<&'a str>,
    /// Also files over [`LARGE`].
    pub large: bool,
}

/// What came of sending.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Sent {
    pub project: Id,
    pub branch: String,
    /// Where it is now, here and at the remote.
    pub side: String,
    pub commit: String,
    /// Files in the commit that this made. None if there was nothing to commit.
    pub files: usize,
    /// Whether anything went out. Not if all of it was there already.
    pub pushed: bool,
    /// The person's words went nowhere, because there was nothing new to commit with them.
    pub message_unused: bool,
    /// What they should know besides, such as new files that somebody else had begun to get.
    pub remarks: Vec<String>,
    /// Files of the person's that this has put next to the worktree, see
    /// [`Worktree::kept`](super::Worktree::kept).
    pub kept: Vec<PathBuf>,
}

impl Projects {
    /// Commits everything that isn't ignored in a worktree and pushes its side branch. If the
    /// remote can't be reached, the commit is there and the next one takes it along.
    pub fn send(
        &self,
        name: &Id,
        branch: &str,
        sending: Sending<'_>,
        patience: Patience<'_>,
    ) -> Result<Sent> {
        self.send_as(name, branch, sending, true, patience)
    }

    /// Without `is_asked` nobody hears of a remark, so what needs one isn't sent.
    pub(super) fn send_as(
        &self,
        name: &Id,
        branch: &str,
        sending: Sending<'_>,
        is_asked: bool,
        patience: Patience<'_>,
    ) -> Result<Sent> {
        let project = self.get(name)?;
        let mut tree = self.hold_tree(&project, branch, patience)?;
        let done = tree
            .settle(patience)
            .and_then(|_| tree.send(sending, is_asked, patience));
        tree.telling(done)
    }
}

impl Tree<'_> {
    fn send(
        &mut self,
        sending: Sending<'_>,
        is_asked: bool,
        patience: Patience<'_>,
    ) -> Result<Sent> {
        let (state, side) = self.check(patience)?;
        self.refuse_modules(&state)?;
        let mut head = state.commit.clone().ok_or_else(super::busy)?;
        let mut files = 0;
        let refs = self.projects.refs(&self.project.name, patience)?;
        self.refuse_half(&head, "sent", patience)?;
        self.refuse_inner(&head, patience)?;
        let old = self.old_again(&state, &refs, patience)?;
        let mut remarks = self.record.unsaid.clone();
        if let Some(count) = self.arrived.filter(|count| *count > 0) {
            remarks.push(format!(
                "getting the new commits of `{}` was interrupted before, and its {count} files are here now",
                self.record.branch
            ));
        }
        if !old.is_empty() {
            let words = format!(
                "nothing is left of what the branch has changed last in {}. If a program still had an old version open and has saved that, close the file there, take back what is missing and send again",
                self.named(old.keys())
            );
            if !is_asked {
                return Err(Error::busy(format!(
                    "this isn't sent by itself, because {words}. If it is meant so, send it"
                )));
            }
            let noticed = old
                .iter()
                .map(|(path, object)| (shown(path), object.clone()));
            self.record.noticed.extend(noticed);
            remarks.push(words);
        }
        if remarks != self.record.unsaid {
            self.record.unsaid.clone_from(&remarks);
            self.save()?;
        }
        let words = sending.message.map(str::trim).filter(|m| !m.is_empty());
        if !state.changed.is_empty() || !state.nested.is_empty() {
            self.check_sendable(&state, sending.large)?;
            let usual;
            let message = match words {
                Some(message) => message,
                None => {
                    usual = usual_message(&state);
                    &usual
                }
            };
            check_text("the message", message, LONGEST)?;
            let call = self.call(patience);
            check_identity(&call)?;
            // Only the case of their names has changed, and this disk takes them for the same. Git
            // would keep the old ones.
            let is_there = |path: &Path| fs::symlink_metadata(self.dir().join(path)).is_ok();
            let renamed = state.changed.iter().map(|(path, kind)| (path, *kind));
            let renamed: Vec<_> = renamed
                .filter(|(path, kind)| *kind == ChangeKind::Removed && is_there(path))
                .map(|(path, _)| path.as_os_str())
                .collect();
            for names in renamed.chunks(200) {
                let args = ["update-index", "--force-remove", "--"].map(OsStr::new);
                let done = call.run(args.into_iter().chain(names.iter().copied()))?;
                done.or(Kind::Io, "rename the files")?;
            }
            call.run(["add", "--all"])?
                .or(Kind::Io, "add the changes")?;
            // Such as a file whose line ends git changes back.
            let same = call.run(["diff", "--cached", "--quiet", "--no-ext-diff"])?;
            if same.code() != Some(0) {
                // Signing can ask for a password. And what is sent is what somebody has made so
                // far, not what a check of theirs thinks of it.
                let args = ["commit", "--quiet", "--no-gpg-sign", "--no-verify"];
                let args = args
                    .into_iter()
                    .chain(["--cleanup=whitespace", "-m", message]);
                call.run(args)?.or(Kind::Io, "commit the changes")?;
                files = state.changed.len();
                let now = call.run(["rev-parse", "--verify", "HEAD"])?;
                head = text(&now.or(Kind::Io, "read the new commit")?);
            }
        }
        let (_, unsent) = self.own(&head, &refs, patience)?;
        let (side, pushed) = match unsent {
            0 => (side, false),
            _ => {
                let pushed = self.push(side, &head, refs, patience);
                let side = pushed.map_err(|e| match files {
                    0 => e,
                    _ => Error::new(
                        e.kind,
                        format!("the changes are committed here and not sent yet: {e}"),
                    ),
                })?;
                (side, true)
            }
        };
        self.record.half.clear();
        if is_asked {
            self.record.unsaid.clear();
        }
        self.save()?;
        Ok(Sent {
            project: self.project.name.clone(),
            branch: self.record.branch.clone(),
            side: side.name(),
            commit: head,
            files,
            pushed,
            message_unused: words.is_some() && files == 0,
            remarks,
            kept: self.kept.clone(),
        })
    }

    fn check_sendable(&self, state: &State, large: bool) -> Result<()> {
        if !state.nested.is_empty() {
            return Err(Error::invalid(format!(
                "{} has a repository of its own in it, and git would send only its name. Move it somewhere else",
                self.named(&state.nested)
            )));
        }
        if large {
            return Ok(());
        }
        let size = |path: &Path| fs::symlink_metadata(self.dir().join(path)).map_or(0, |m| m.len());
        let sizes = state.changed.iter().map(|(path, _)| (path, size(path)));
        let large: Vec<_> = sizes
            .filter(|(_, size)| *size > LARGE)
            .map(|(path, size)| format!("{} ({})", shown(path), size_text(size)))
            .collect();
        match large.is_empty() {
            true => Ok(()),
            false => Err(Error::invalid(format!(
                "nothing was sent, because of files over {}: {}. Git keeps them for ever. --large sends them all the same. A file that you add to `.gitignore` is not sent and stays on this computer only, until the folder is closed",
                size_text(LARGE),
                large.join(", ")
            ))),
        }
    }

    /// Pushes this commit to the side branch, or to the next one that is free. This is the only
    /// place that pushes.
    fn push(
        &mut self,
        mut side: Side,
        head: &str,
        mut refs: Refs,
        patience: Patience<'_>,
    ) -> Result<Side> {
        let mut there = self.sides_there(patience)?;
        for _ in 0..ATTEMPTS {
            let name = side.name();
            let tip = there.get(&name).cloned();
            if tip.as_deref() == Some(head) {
                self.note_sent(&side, head, patience)?;
                return Ok(side);
            }
            let is_free = match &tip {
                Some(tip) => self.is_ours(tip, head, &side, &refs, patience)?,
                // Somebody can have made `rampe/a/1/x`.
                None => !there
                    .keys()
                    .any(|other| other.starts_with(&format!("{name}/"))),
            };
            if !is_free {
                refs.remote.extend(std::mem::take(&mut there));
                side = self.renumber(&refs, head, patience)?;
                there = self.sides_there(patience)?;
                refs.local.insert(side.name(), head.to_owned());
                continue;
            }
            let args = [
                "push",
                "--progress",
                "--no-force",
                "--no-force-with-lease",
                "--no-follow-tags",
                "--no-signed",
                "--recurse-submodules=no",
                "origin",
            ];
            // The commit is a hash, so nothing can make this start with the `+` of a force.
            let refspec = format!("{head}:{}", side.reference());
            if !is_commit(head) {
                return Err(super::busy());
            }
            let args = args.into_iter().chain([refspec.as_str()]);
            let pushed = self.call(patience).over_network(args)?;
            // Whatever git says, it was sent if it is there. If something else is, somebody was
            // faster with the same number, or has gone on from ours already.
            let now = self.sides_there(patience)?;
            if now.get(&name) == tip.as_ref() {
                if pushed.is_success() {
                    return Err(Error::unreachable(format!(
                        "git says that it pushed `{name}`, and the repository doesn't have it. Git's settings can name another address for pushing: `git remote -v` in {} shows both",
                        self.dir().display()
                    )));
                }
                return Err(pushed.error(Kind::Unreachable, &format!("push to `{name}`")));
            }
            if pushed.is_success() {
                self.note_sent(&side, head, patience)?;
                return Ok(side);
            }
            there = now;
        }
        Err(Error::unreachable(format!(
            "the numbers of the side branches of `{}` were taken again and again",
            self.record.branch
        )))
    }

    /// Remembers that everything up to this commit is at the remote or came from there. The remote
    /// can remove the side branch once somebody has taken it over, and it was sent all the same.
    pub fn note_sent(&self, side: &Side, commit: &str, patience: Patience<'_>) -> Result<()> {
        let reference = format!("{SENT}{}", side.name());
        let done = self
            .repository_call(patience)
            .run(["update-ref", &reference, commit])?;
        done.or(Kind::Io, "write down what was sent").map(|_| ())
    }

    /// All side branches at the remote now.
    fn sides_there(&self, patience: Patience<'_>) -> Result<BTreeMap<String, String>> {
        let args = [
            "ls-remote",
            "--quiet",
            "origin",
            "refs/heads/rampe",
            "refs/heads/rampe/*",
        ];
        let out = self.call(patience).over_network(args)?;
        let out = out.or(
            Kind::Unreachable,
            "ask the repository for its side branches",
        )?;
        let line = |line: &str| {
            let (commit, name) = line.split_once('\t')?;
            Some((
                name.strip_prefix(super::HEADS)?.to_owned(),
                commit.to_owned(),
            ))
        };
        Ok(text(&out).lines().filter_map(line).collect())
    }

    /// Whether what is at the remote under our number came from here, so that `head` goes on from
    /// it. If it has only what the branch had, somebody else has just made it.
    fn is_ours(
        &self,
        tip: &str,
        head: &str,
        side: &Side,
        refs: &Refs,
        patience: Patience<'_>,
    ) -> Result<bool> {
        if !is_commit(tip) || !self.is_ancestor(tip, head, patience)? {
            return Ok(false);
        }
        if refs.sent.get(&side.name()).is_some_and(|sent| sent == tip) {
            return Ok(true);
        }
        Ok(self.own(tip, refs, patience)?.0 > 0)
    }

    /// Goes on with the next number. The files stay, only the name of the branch is another one.
    fn renumber(&mut self, refs: &Refs, head: &str, patience: Patience<'_>) -> Result<Side> {
        let side = Side::next(&self.record.branch, refs.names())?;
        let call = self.call(patience);
        for args in [
            // Fails if it is there.
            &["update-ref", &side.reference(), head, ""][..],
            &["symbolic-ref", "HEAD", &side.reference()],
        ] {
            let done = call.run(args)?;
            done.or(Kind::Io, "go on with the next side branch")?;
        }
        self.record.number = side.number();
        self.save()?;
        Ok(side)
    }
}

/// Git would make up a name from that of the computer, and everybody would see it.
pub(super) fn check_identity(call: &Call<'_>) -> Result<()> {
    for who in ["GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"] {
        let answer = call.run(["-c", "user.useConfigOnly=true", "var", who])?;
        if answer.code() != Some(0) {
            return Err(Error::invalid(
                "git doesn't know who you are, and every commit says that. Nothing was committed. Tell it once, with what others may see:\n  git config --global user.name \"Your Name\"\n  git config --global user.email \"you@example.com\"",
            ));
        }
    }
    Ok(())
}

fn usual_message(state: &State) -> String {
    let names = state.changed.iter().map(|(path, _)| shown(path));
    printable(&format!("Change {}", some_of(names))).replace(['\n', '\t'], " ")
}
