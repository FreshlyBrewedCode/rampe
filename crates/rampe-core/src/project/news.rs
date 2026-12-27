//! What a page about a worktree says besides how it is: the commits that wait for it, the files
//! that change with them, and when its own went out.

use std::fs;

use jiff::Timestamp;
use serde::Serialize;

use crate::error::{Kind, Result};
use crate::files as disk;

use super::git::{Patience, text};
use super::tree::{Change, ChangeKind, Worktree};
use super::{Projects, SENT};

/// A commit of a branch, for a list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NewCommit {
    pub commit: String,
    pub subject: String,
    pub author: String,
    pub committed: Timestamp,
}

impl Projects {
    /// The commits of its branch that a worktree doesn't have, the newest first and at most so
    /// many. As they were when somebody last fetched.
    pub fn new_commits(
        &self,
        tree: &Worktree,
        most: usize,
        patience: Patience<'_>,
    ) -> Result<Vec<NewCommit>> {
        let refs = self.refs(&tree.project, patience)?;
        let (Some(tip), Some(here)) = (refs.remote.get(&tree.branch), &tree.commit) else {
            return Ok(Vec::new());
        };
        let repository = self.repository(&tree.project);
        let call = self.git.nowhere(patience).in_repository(&repository);
        let most = format!("--max-count={most}");
        let format = "--format=%H%x00%ct%x00%an%x00%s";
        let args = [
            "rev-list",
            "--no-commit-header",
            format,
            &most,
            tip,
            "--not",
        ];
        let out = call.run(args.into_iter().chain([here.as_str()]))?;
        let out = text(&out.or(Kind::Io, "list the new commits")?);
        let commit = |line: &str| {
            let mut parts = line.splitn(4, '\0');
            Some(NewCommit {
                commit: parts.next()?.to_owned(),
                committed: Timestamp::from_second(parts.next()?.parse().ok()?).ok()?,
                author: parts.next()?.to_owned(),
                subject: parts.next()?.to_owned(),
            })
        };
        Ok(out.lines().filter_map(commit).collect())
    }

    /// The files that change in a worktree when it gets those commits, for somebody who has some of
    /// them open. A merge can leave one of them as it is.
    pub fn new_files(&self, tree: &Worktree, patience: Patience<'_>) -> Result<Vec<Change>> {
        let refs = self.refs(&tree.project, patience)?;
        let (Some(tip), Some(here)) = (refs.remote.get(&tree.branch), &tree.commit) else {
            return Ok(Vec::new());
        };
        let repository = self.repository(&tree.project);
        let call = self.git.nowhere(patience).in_repository(&repository);
        let base = match tree.own {
            0 => here.clone(),
            _ => {
                let base = call.run(["merge-base", here, tip])?;
                text(&base.or(Kind::Io, "compare the commits")?)
            }
        };
        let args = ["diff-tree", "-r", "-z", "--no-renames", "--name-status"];
        let out = call.run(args.into_iter().chain([base.as_str(), tip.as_str()]))?;
        let out = out.or(Kind::Io, "list the files of the new commits")?;
        let parts: Vec<_> = out.split(|b| *b == 0).collect();
        let change = |[kind, path]: &[&[u8]; 2]| Change {
            kind: match *kind {
                b"A" => ChangeKind::Added,
                b"D" => ChangeKind::Removed,
                _ => ChangeKind::Changed,
            },
            path: String::from_utf8_lossy(path).into_owned(),
        };
        Ok(parts.as_chunks().0.iter().map(change).collect())
    }

    /// When something of a worktree last went to the side branch that it is on. It is the time of
    /// the file that remembers what went, so nobody knows it any more once git has tidied up.
    pub fn sent_at(&self, tree: &Worktree) -> Option<Timestamp> {
        let side = tree.side.as_ref()?;
        let path = self.repository(&tree.project).join(SENT).join(side);
        disk::modified(&fs::metadata(path).ok()?)
    }
}
