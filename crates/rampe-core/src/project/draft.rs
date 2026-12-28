//! What a person has typed about their changes and not sent yet. It is beside what Rampe knows of
//! the worktree, never in it, and goes when the folder goes.

use std::fs;
use std::path::PathBuf;

use crate::error::{Error, Kind, Result};
use crate::files as disk;
use crate::model::Id;

use super::tree::Record;
use super::{Projects, gone};

pub(super) const DRAFT: &str = "draft.txt";

/// Longer than anything that can be sent.
const LONGEST: usize = 256 * 1024;

impl Projects {
    fn draft_path(&self, name: &Id, branch: &str) -> PathBuf {
        self.tree_home(name, branch).join(DRAFT)
    }

    /// The words that were kept for a branch.
    pub fn draft(&self, name: &Id, branch: &str) -> Result<Option<String>> {
        let path = self.draft_path(name, branch);
        match disk::read_small(&path, LONGEST as u64) {
            Err(_) if !disk::is_there(&path)? => Ok(None),
            read => Ok(Some(String::from_utf8_lossy(&read?).into_owned())),
        }
    }

    /// Keeps these words for a branch in place of those before. Nothing without a folder that they
    /// could be about. Waits for nobody who works on it, so whoever calls this does so in order.
    pub fn keep_draft(&self, name: &Id, branch: &str, words: &str) -> Result<()> {
        if words.trim().is_empty() {
            return self.drop_draft(name, branch);
        }
        if words.len() > LONGEST {
            return Err(Error::new(Kind::Invalid, "the text is too long to be kept"));
        }
        match Record::read(&self.tree_home(name, branch))? {
            Some(_) => disk::replace(&self.draft_path(name, branch), words.as_bytes()),
            None => Ok(()),
        }
    }

    pub fn drop_draft(&self, name: &Id, branch: &str) -> Result<()> {
        let path = self.draft_path(name, branch);
        gone(fs::remove_file(&path), &path)?;
        Ok(())
    }
}
