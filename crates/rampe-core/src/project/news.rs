//! What a page about a worktree says besides how it is: the commits that wait for it, the files
//! that change with them, and when its own went out.

use std::fs;

use jiff::Timestamp;
use serde::Serialize;

use crate::error::{Kind, Result};
use crate::files as disk;

use super::git::{Patience, text};
use super::tree::Worktree;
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

    /// When something of a worktree last went to the side branch that it is on. It is the time of
    /// the file that remembers what went, so nobody knows it any more once git has tidied up.
    pub fn sent_at(&self, tree: &Worktree) -> Option<Timestamp> {
        let side = tree.side.as_ref()?;
        let path = self.repository(&tree.project).join(SENT).join(side);
        disk::modified(&fs::metadata(path).ok()?)
    }
}
