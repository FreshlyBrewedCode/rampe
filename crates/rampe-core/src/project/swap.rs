//! Putting one file in the place of another without losing what somebody saves meanwhile.
//!
//! Nothing here ever writes into a file that is in a worktree, or removes one. A file is made
//! somewhere else and trades places with the one that is there, so that whatever was there in that
//! moment is still a file, which somebody can look at.

use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use rustix::fs::{CWD, RenameFlags, renameat_with};
use rustix::io::Errno;
use sha2::{Digest, Sha256};

use crate::error::{At, Result};

/// A program that saves a file empties it, writes it and closes it. For so long nobody may have
/// written to a file before it counts as saved.
pub(super) const QUIET: Duration = Duration::from_millis(200);

/// What is at a path. No link is followed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Found {
    Nothing,
    /// A file or a link, with what is in it: `f:`, `x:` for a program or `l:`, and a hash or where
    /// it leads. The same for two only if they are the same byte for byte.
    File(String),
    /// A directory or something special.
    Other,
}

impl Found {
    pub fn is(&self, content: &str) -> bool {
        matches!(self, Found::File(found) if found == content)
    }
}

pub(super) fn found(path: &Path) -> Result<Found> {
    let absent = |e: &io::Error| {
        matches!(
            e.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        )
    };
    let meta = match fs::symlink_metadata(path) {
        Err(e) if absent(&e) => return Ok(Found::Nothing),
        other => other.at(path)?,
    };
    if meta.is_symlink() {
        let target = fs::read_link(path).at(path)?;
        let target = hex::encode(target.as_os_str().as_bytes());
        return Ok(Found::File(format!("l:{target}")));
    }
    if !meta.is_file() {
        return Ok(Found::Other);
    }
    let mut file = match fs::File::open(path) {
        Err(e) if absent(&e) => return Ok(Found::Nothing),
        other => other.at(path)?,
    };
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        match file.read(&mut buffer).at(path)? {
            0 => break,
            read => hash.update(&buffer[..read]),
        }
    }
    let kind = match meta.permissions().mode() & 0o100 {
        0 => "f",
        _ => "x",
    };
    let hash = hex::encode(hash.finalize());
    Ok(Found::File(format!("{kind}:{hash}")))
}

/// Not every disk can do what the others do in one step.
fn is_unsupported(e: Errno) -> bool {
    e == Errno::INVAL || e == Errno::NOSYS || e == Errno::NOTSUP || e == Errno::OPNOTSUPP
}

/// Gives a file a name that nothing has. Whether it has it now.
pub(super) fn put(from: &Path, to: &Path) -> Result<bool> {
    match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(true),
        Err(Errno::EXIST) => Ok(false),
        Err(e) if is_unsupported(e) => {
            if fs::symlink_metadata(to).is_ok() {
                return Ok(false);
            }
            fs::rename(from, to).at(to)?;
            Ok(true)
        }
        Err(e) => Err(io::Error::from(e)).at(to),
    }
}

/// Puts `new` where another file is, which goes to `keep`. If this ends in the middle, that can
/// still be at `new`. Whether it was done: not if there is no file any more, or another one by now.
pub(super) fn trade(new: &Path, here: &Path, keep: &Path) -> Result<bool> {
    match renameat_with(CWD, new, CWD, here, RenameFlags::EXCHANGE) {
        Ok(()) => {
            at("traded", here);
            fs::rename(new, keep).at(keep)?;
            Ok(true)
        }
        Err(Errno::NOENT) => Ok(false),
        Err(e) if is_unsupported(e) => {
            fs::rename(here, keep).at(here)?;
            at("traded", here);
            put(new, here)
        }
        Err(e) => Err(io::Error::from(e)).at(here),
    }
}

/// Waits until nobody has written to a file for a moment, though not for ever.
pub(super) fn wait_until_quiet(path: &Path) {
    let end = Instant::now() + QUIET * 15;
    while Instant::now() < end {
        let changed = fs::symlink_metadata(path).and_then(|meta| meta.modified());
        // One from the future says nothing.
        let age = changed.map(|at| SystemTime::now().duration_since(at));
        match age {
            Ok(Ok(age)) if age < QUIET => std::thread::sleep(QUIET - age),
            _ => return,
        }
    }
}

/// Where a test does something in the middle of a change: it ends Rampe, or saves a file. Only in
/// builds for development, which nobody gets.
pub(super) fn at(point: &str, path: &Path) {
    #[cfg(debug_assertions)]
    if let Some(hook) = std::env::var_os("RAMPE_TEST_HOOK") {
        let _ = std::process::Command::new(hook)
            .arg(point)
            .arg(path)
            .status();
    }
    #[cfg(not(debug_assertions))]
    let _ = (point, path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_takes_the_place_of_another_and_nothing_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        fs::write(path("new"), "new").unwrap();
        fs::write(path("here"), "old").unwrap();
        assert!(!put(&path("new"), &path("here")).unwrap());
        assert!(trade(&path("new"), &path("here"), &path("keep")).unwrap());
        assert_eq!(fs::read_to_string(path("here")).unwrap(), "new");
        assert_eq!(fs::read_to_string(path("keep")).unwrap(), "old");
        assert_eq!(found(&path("new")).unwrap(), Found::Nothing);
        assert!(!trade(&path("keep"), &path("nobody"), &path("x")).unwrap());
        assert!(put(&path("keep"), &path("nobody")).unwrap());
        // Neither a directory nor a link with nothing behind it is written over.
        fs::create_dir(path("dir")).unwrap();
        std::os::unix::fs::symlink("nowhere", path("link")).unwrap();
        for taken in ["dir", "link"] {
            assert!(!put(&path("nobody"), &path(taken)).unwrap(), "{taken}");
        }
        assert_eq!(found(&path("dir")).unwrap(), Found::Other);
        assert_eq!(found(&path("here/x")).unwrap(), Found::Nothing);
    }

    #[test]
    fn two_files_are_the_same_only_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        let mut seen = vec![found(&path).unwrap()];
        fs::write(&path, "").unwrap();
        seen.push(found(&path).unwrap());
        fs::write(&path, "a").unwrap();
        seen.push(found(&path).unwrap());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        seen.push(found(&path).unwrap());
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("a", &path).unwrap();
        seen.push(found(&path).unwrap());
        for (at, one) in seen.iter().enumerate() {
            assert!(!seen[at + 1..].contains(one), "{one:?}");
        }
    }
}
