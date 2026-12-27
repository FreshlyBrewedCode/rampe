//! Getting new commits of a branch into a worktree, and starting again at its tip.

use serde::Serialize;

use crate::error::{Error, Kind, Result};
use crate::model::Id;

use super::git::{Patience, text};
use super::names::Side;
use super::send::check_identity;
use super::tree::{Moving, State, Tree, shown, some_of};
use super::{Projects, is_commit, not_a_branch};

/// What came of getting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "done", rename_all = "kebab-case")]
pub enum Got {
    /// All of it was here.
    Unchanged,
    /// There were no commits of the person, so the worktree is where the branch is.
    Moved,
    /// Theirs and those of the branch are together in a new commit.
    Merged,
    /// Both sides have changed the same in these files. The worktree is as it was.
    Conflict { files: Vec<String> },
    /// Somebody has rewritten the branch, and there are so many commits of the person on top of
    /// what it was. The worktree is as it was. They can start [`again`](Projects::again).
    Rewritten { own: usize },
}

/// What came of starting again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Again {
    /// Not if the worktree was already at the tip without commits of its own.
    pub new: bool,
    /// The side branch that it is on now.
    pub side: String,
    /// The one before, which stays where it is.
    pub before: String,
}

impl Projects {
    /// Fetches, and brings the new commits of a branch into its worktree.
    pub fn get_new(&self, name: &Id, branch: &str, patience: Patience<'_>) -> Result<Got> {
        let project = self.get(name)?;
        let mut tree = self.hold_tree(&project, branch, patience)?;
        tree.settle(patience)?;
        self.fetch_for(name, branch, patience)?;
        tree.get(patience)
    }

    /// Fetches, and puts the worktree on a new side branch at the tip of its branch. The one before
    /// stays, here and at the remote.
    pub fn again(&self, name: &Id, branch: &str, patience: Patience<'_>) -> Result<Again> {
        let project = self.get(name)?;
        let mut tree = self.hold_tree(&project, branch, patience)?;
        tree.refuse_running()?;
        tree.settle(patience)?;
        self.fetch_for(name, branch, patience)?;
        tree.again(patience)
    }
}

impl Tree<'_> {
    /// The person's changes have to be in a commit before the files change.
    fn refuse_changes(&self, state: &State) -> Result<String> {
        let changed = state
            .changed
            .iter()
            .map(|(path, _)| path)
            .chain(&state.nested);
        let changed: Vec<_> = changed.map(|path| shown(path)).collect();
        let (name, branch) = (&self.project.name, &self.record.branch);
        match (&state.commit, changed.is_empty()) {
            (Some(head), true) => Ok(head.clone()),
            _ => Err(Error::busy(format!(
                "there are changes that were not sent: {}. Send them first with `rampe project send {name} {branch}`",
                some_of(changed)
            ))),
        }
    }

    fn get(&mut self, patience: Patience<'_>) -> Result<Got> {
        self.refuse_closing()?;
        let refs = self.projects.refs(&self.project.name, patience)?;
        let branch = self.record.branch.clone();
        let Some(tip) = refs.remote.get(&branch).cloned() else {
            return Err(Error::not_found(format!(
                "the remote has no branch `{branch}` any more, so there is nothing to get. What is here stays and can be sent"
            )));
        };
        let (state, side) = self.check(patience)?;
        let there = state.commit.clone().unwrap_or_default();
        if self.is_ancestor(&tip, &there, patience)? {
            return Ok(Got::Unchanged);
        }
        let head = self.refuse_changes(&state)?;
        let moving = |to: String| Moving {
            from: Some(head.clone()),
            to,
            number: side.number(),
            base: tip.clone(),
            again: false,
        };
        let (own, _) = self.own(&head, &refs, patience)?;
        if own == 0 {
            self.go(moving(tip.clone()), patience)?;
            return Ok(Got::Moved);
        }
        if self.is_rewritten(&tip, patience)? {
            return Ok(Got::Rewritten { own });
        }
        let call = self.call(patience);
        check_identity(&call)?;
        // The merge is made without the worktree, so one that doesn't work was never in it.
        let args = [
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
        ];
        let merged = call.run(args.into_iter().chain([head.as_str(), tip.as_str()]))?;
        let mut parts = merged
            .out
            .split(|b| *b == 0)
            .filter(|part| !part.is_empty());
        let made = parts.next().map(text).unwrap_or_default();
        match merged.code() {
            Some(0) if is_commit(&made) => {}
            Some(1) if is_commit(&made) => {
                let mut files: Vec<_> = parts
                    .map(|name| String::from_utf8_lossy(name).into_owned())
                    .collect();
                files.dedup();
                return Ok(Got::Conflict { files });
            }
            _ => return Err(merged.error(Kind::Io, "merge the new commits")),
        }
        let message = format!("Get the new commits of {branch}");
        let args = [
            "commit-tree",
            "--no-gpg-sign",
            "-p",
            &head,
            "-p",
            &tip,
            "-m",
            &message,
            &made,
        ];
        let commit = call.run(args)?.or(Kind::Io, "commit the merge")?;
        self.go(moving(text(&commit)), patience)?;
        Ok(Got::Merged)
    }

    fn again(&mut self, patience: Patience<'_>) -> Result<Again> {
        self.refuse_closing()?;
        let refs = self.projects.refs(&self.project.name, patience)?;
        let branch = self.record.branch.clone();
        let Some(tip) = refs.remote.get(&branch).cloned() else {
            return Err(not_a_branch(&self.project, &branch));
        };
        let (state, side) = self.check(patience)?;
        let head = self.refuse_changes(&state)?;
        let before = side.name();
        if head == tip {
            return Ok(Again {
                new: false,
                side: before.clone(),
                before,
            });
        }
        let (_, unsent) = self.own(&head, &refs, patience)?;
        if unsent > 0 {
            return Err(Error::busy(format!(
                "{unsent} commits on `{before}` were never sent. Send them first with `rampe project send {} {branch}`",
                self.project.name
            )));
        }
        let next = Side::next(&branch, refs.names())?;
        let moving = Moving {
            from: Some(head),
            to: tip.clone(),
            number: next.number(),
            base: tip,
            again: true,
        };
        self.go(moving, patience)?;
        Ok(Again {
            new: true,
            side: next.name(),
            before,
        })
    }
}
