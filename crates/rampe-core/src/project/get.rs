//! Getting new commits of a branch into a worktree, and starting again at its tip.

use serde::Serialize;

use crate::error::{Error, Kind, Result};
use crate::model::Id;

use super::aside::{Aside, Of, SettingAside, Unsent};
use super::files::Opens;
use super::git::{Call, Patience, text};
use super::names::Side;
use super::send::check_identity;
use super::tree::{Changes, Moving, State, Tree};
use super::{Projects, Refs, is_commit, not_a_branch};

/// How to get.
#[derive(Clone, Copy, Debug, Default)]
pub struct Getting<'a> {
    /// Sets changes aside that weren't sent, in the same step, and doesn't fail because of them.
    /// Nor do commits of the person keep new ones out: if both can't be merged, the folder starts
    /// again on the next side branch. What of them was never sent is set aside too. If nothing can
    /// be got, nothing is set aside.
    pub aside: bool,
    /// What the person has typed about them.
    pub words: Option<&'a str>,
}

/// The same, and what is to be opened after it.
#[derive(Clone, Copy)]
pub(super) struct Way<'a> {
    pub getting: Getting<'a>,
    /// Before anything goes aside, Rampe looks whether that can work.
    pub opens: Option<Opens<'a>>,
}

/// What came of [`get_new`](Projects::get_new).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Gotten {
    #[serde(flatten)]
    pub got: Got,
    /// What was set aside for it.
    pub aside: Option<Aside>,
}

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
    /// The worktree starts again on the side branch `side`, because its commits don't go together
    /// with the new ones. What was sent stays on `before`. Only with [`Getting::aside`].
    Again { side: String, before: String },
    /// Both sides have changed the same in these files. The worktree is as it was.
    Conflict { files: Vec<String> },
    /// Somebody has rewritten the branch, and there are so many commits of the person on top of
    /// what it was. The worktree is as it was. They can start [`again`](Projects::again).
    Rewritten { own: usize },
}

/// What a worktree is brought to, and where its branch is at the remote. For new commits of the
/// branch that is the same, and a release can be behind it.
pub(super) struct Goal {
    pub to: String,
    pub tip: String,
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
    pub fn get_new(
        &self,
        name: &Id,
        branch: &str,
        getting: Getting<'_>,
        patience: Patience<'_>,
    ) -> Result<Gotten> {
        let project = self.get(name)?;
        let mut tree = self.hold_tree(&project, branch, patience)?;
        // It still has the files of before in its memory, and would save them over the new ones.
        if tree.is_running()? {
            return Err(Error::busy(format!(
                "`{branch}` is still open. Close it first, then get the new commits"
            )));
        }
        let done = tree.settle(patience).and_then(|_| {
            self.fetch_for(name, branch, None, patience)?;
            let refs = self.refs(name, patience)?;
            let Some(tip) = refs.remote.get(branch).cloned() else {
                return Err(Error::not_found(format!(
                    "the remote has no branch `{branch}` any more, so there is nothing to get. What is here stays and can be sent"
                )));
            };
            let to = tip.clone();
            let way = Way {
                getting,
                opens: None,
            };
            let got = tree.get(&Goal { to, tip }, way, patience)?;
            let aside = tree.finished_aside(patience)?;
            Ok(Gotten { got, aside })
        });
        tree.telling(done)
    }

    /// Fetches, and puts the worktree on a new side branch at the tip of its branch. The one before
    /// stays, here and at the remote.
    pub fn again(&self, name: &Id, branch: &str, patience: Patience<'_>) -> Result<Again> {
        let project = self.get(name)?;
        let mut tree = self.hold_tree(&project, branch, patience)?;
        tree.refuse_running()?;
        let done = tree.settle(patience).and_then(|_| {
            self.fetch_for(name, branch, None, patience)?;
            tree.again(patience)
        });
        tree.telling(done)
    }
}

impl Tree<'_> {
    /// Brings the worktree to a commit, or that commit into it if the person has some of their
    /// own.
    pub(super) fn get(&mut self, goal: &Goal, way: Way<'_>, patience: Patience<'_>) -> Result<Got> {
        let refs = self.projects.refs(&self.project.name, patience)?;
        let branch = self.record.branch.clone();
        let Goal { to: wanted, tip } = goal;
        let (state, side) = self.check(patience)?;
        let there = state.commit.clone().unwrap_or_default();
        if self.is_ancestor(wanted, &there, patience)? {
            // What somebody else has begun to get is there only now.
            return Ok(match self.arrived {
                None => Got::Unchanged,
                Some(_) if self.own(&there, &refs, patience)?.0 == 0 => Got::Moved,
                Some(_) => Got::Merged,
            });
        }
        if !way.getting.aside {
            self.refuse_changes(&state)?;
        }
        let head = there;
        // Once it is merged, nobody can tell any more what is missing.
        self.refuse_half(&head, "changed", patience)?;
        let moving = |to: String| Moving {
            from: Some(head.clone()),
            to,
            number: side.number(),
            base: wanted.clone(),
            again: false,
            head: None,
            changes: None,
        };
        let (own, _) = self.own(&head, &refs, patience)?;
        let is_rewritten = self.is_rewritten(tip, &head, patience)?;
        // A release can be of a part of the branch that was merged into it, next to what is here.
        // Nothing of the branch goes away because somebody opens that.
        let has_all = wanted == tip || is_rewritten || self.is_ancestor(&head, wanted, patience)?;
        if own == 0 && has_all {
            self.go_without(moving(wanted.clone()), &state, None, way, patience)?;
            return Ok(Got::Moved);
        }
        if own > 0 && is_rewritten {
            let again = self.leave(wanted, &state, &side, &refs, way, patience)?;
            return Ok(again.unwrap_or(Got::Rewritten { own }));
        }
        let call = self.call(patience);
        check_identity(&call)?;
        // The merge is made without the worktree, so one that doesn't work was never in it.
        let made = match merge(&call, &head, wanted, "merge the new commits")? {
            Merge::Clean(made) => made,
            Merge::Conflict(files) => {
                let again = self.leave(wanted, &state, &side, &refs, way, patience)?;
                return Ok(again.unwrap_or(Got::Conflict { files }));
            }
        };
        let message = format!("Get the new commits of {branch}");
        let args = [
            "commit-tree",
            "--no-gpg-sign",
            "-p",
            &head,
            "-p",
            wanted,
            "-m",
            &message,
            &made,
        ];
        let commit = text(&call.run(args)?.or(Kind::Io, "commit the merge")?);
        self.record.merges.push(commit.clone());
        self.go_without(moving(commit), &state, None, way, patience)?;
        Ok(Got::Merged)
    }

    /// Goes there, and sets aside what isn't sent if somebody wants that. It is one change of the
    /// files, from what is in the folder to what comes. So either both are done or nothing is.
    fn go_without(
        &mut self,
        mut moving: Moving,
        state: &State,
        unsent: Option<Unsent>,
        way: Way<'_>,
        patience: Patience<'_>,
    ) -> Result<()> {
        let goes = state.all().next().is_some() || unsent.is_some();
        if way.getting.aside
            && (goes || moving.again)
            && let Some(opens) = way.opens
        {
            self.check_opens(&moving.to, opens, patience).map_err(|e| {
                let message = format!("{e}. Nothing was changed in the folder yet");
                Error { message, ..e }
            })?;
        }
        if way.getting.aside && goes {
            let setting = SettingAside {
                words: way.getting.words,
                ..SettingAside::default()
            };
            let commit = self.commit_aside(state, Of::All, &setting, unsent.as_ref(), patience)?;
            if let Some((id, commit)) = commit {
                moving.head = moving.from.replace(commit);
                moving.changes = Some(Changes::Aside {
                    id,
                    all: true,
                    left: unsent.map(|unsent| unsent.left),
                });
            }
        }
        self.go(moving, patience)
    }

    /// Leaves the person's own commits behind and starts at `wanted` on the next side branch.
    /// Those that were never sent are set aside. Nothing is done if nobody wants that, or if
    /// nobody can say which ones those are.
    fn leave(
        &mut self,
        wanted: &str,
        state: &State,
        side: &Side,
        refs: &Refs,
        way: Way<'_>,
        patience: Patience<'_>,
    ) -> Result<Option<Got>> {
        if !way.getting.aside {
            return Ok(None);
        }
        let head = state.commit.clone().unwrap_or_default();
        let unsent = match self.unsent_work(&head, refs, patience)? {
            0 => None,
            count => {
                let unsent = self.unsent(&head, count, side.name(), refs, patience)?;
                if unsent.is_none() {
                    return Ok(None);
                }
                unsent
            }
        };
        let next = Side::next(&self.record.branch, refs.names())?;
        let moving = Moving {
            from: Some(head),
            to: wanted.to_owned(),
            number: next.number(),
            base: wanted.to_owned(),
            again: true,
            head: None,
            changes: None,
        };
        self.go_without(moving, state, unsent, way, patience)?;
        Ok(Some(Got::Again {
            side: next.name(),
            before: side.name(),
        }))
    }

    fn again(&mut self, patience: Patience<'_>) -> Result<Again> {
        let refs = self.projects.refs(&self.project.name, patience)?;
        let branch = self.record.branch.clone();
        let Some(tip) = refs.remote.get(&branch).cloned() else {
            return Err(not_a_branch(&self.project, &branch));
        };
        let (state, side) = self.check(patience)?;
        self.refuse_changes(&state)?;
        let head = state.commit.unwrap_or_default();
        let before = side.name();
        if head == tip {
            return Ok(Again {
                new: false,
                side: before.clone(),
                before,
            });
        }
        let unsent = self.unsent_work(&head, &refs, patience)?;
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
            head: None,
            changes: None,
        };
        self.go(moving, patience)?;
        Ok(Again {
            new: true,
            side: next.name(),
            before,
        })
    }
}

pub(super) enum Merge {
    /// The tree with both.
    Clean(String),
    /// Both have changed the same in these files.
    Conflict(Vec<String>),
}

/// Merges two commits without a worktree.
pub(super) fn merge(call: &Call<'_>, ours: &str, theirs: &str, what: &str) -> Result<Merge> {
    let args = [
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        "-z",
    ];
    let merged = call.run(args.into_iter().chain([ours, theirs]))?;
    let mut parts = merged
        .out
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty());
    let made = parts.next().map(text).unwrap_or_default();
    match merged.code() {
        Some(0) if is_commit(&made) => Ok(Merge::Clean(made)),
        Some(1) if is_commit(&made) => {
            let mut files: Vec<_> = parts
                .map(|name| String::from_utf8_lossy(name).into_owned())
                .collect();
            files.dedup();
            Ok(Merge::Conflict(files))
        }
        _ => Err(merged.error(Kind::Io, what)),
    }
}
