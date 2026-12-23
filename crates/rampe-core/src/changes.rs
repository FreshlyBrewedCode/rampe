//! Noticing that another process changed the store.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::error::{At, Result};
use crate::files;
use crate::store::Store;

/// When each part of a store changed last. Compare two of these to see whether to read again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes(Vec<(PathBuf, SystemTime)>);

impl Store {
    /// Looks only at the times of directories, so it is cheap to ask every second. Everything in
    /// a store appears and disappears by a rename, which changes the directory it is in.
    /// Only the policy, the sources, what is prepared of them and whether they may be built may be
    /// edited in place, so those files are looked at too, and the last cleanup, which changes
    /// nothing else if there was nothing to do.
    ///
    /// The one thing it misses is a launcher that was killed. Read the runs that were running
    /// again to notice that.
    pub fn changes(&self) -> Result<Changes> {
        let mut seen = Changes::default();
        for file in ["policy.toml", "cleanup.json"] {
            seen.look(&self.root().join(file), 0)?;
        }
        for (name, depth) in [
            ("keys", 0),
            ("sources", 1),
            ("prepare", 1),
            ("building", 1),
            ("github", 1),
            // Who sets one replaces the file.
            ("tokens", 0),
            ("blobs", 0),
            ("builds", 0),
            // What is built appears beside the directory that it is in.
            ("made-here", 1),
            ("runs", 1),
            ("releases", 3),
        ] {
            seen.look(&self.root().join(name), depth)?;
        }
        Ok(seen)
    }
}

impl Changes {
    fn look(&mut self, path: &Path, depth: usize) -> Result<()> {
        let modified = match path.metadata().and_then(|meta| meta.modified()) {
            // Gone again, or not there yet.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other.at(path)?,
        };
        self.0.push((path.to_owned(), modified));
        if depth > 0 && path.is_dir() {
            for name in files::names(path)? {
                self.look(&path.join(name), depth - 1)?;
            }
        }
        Ok(())
    }
}
