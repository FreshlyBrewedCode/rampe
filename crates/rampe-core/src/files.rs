//! Small file helpers: locks, durable writes, sizes, random names.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;

use crate::error::{At, Error, Kind, Result};

pub fn random_hex<const N: usize>() -> Result<String> {
    let mut bytes = [0; N];
    fill_random(&mut bytes)?;
    Ok(hex::encode(bytes))
}

pub fn fill_random(bytes: &mut [u8]) -> Result<()> {
    getrandom::fill(bytes)
        .map_err(|e| Error::new(Kind::Io, format!("no random numbers from the system: {e}")))
}

/// The current time, in whole milliseconds so that it reads well in JSON.
pub fn now() -> Timestamp {
    let now = Timestamp::now();
    Timestamp::from_millisecond(now.as_millisecond()).unwrap_or(now)
}

/// The current time, but always later than `before`, also if the clock was set back.
pub fn now_after(before: Option<Timestamp>) -> Timestamp {
    let next = before.and_then(|t| t.checked_add(Duration::from_millis(1)).ok());
    next.map_or_else(now, |next| next.max(now()))
}

/// An id for a release or a run. Sorts by time and is safe as a directory name.
pub fn timed_id(at: Timestamp) -> Result<crate::model::Id> {
    let id = format!("{}-{}", at.strftime("%Y%m%d-%H%M%S"), random_hex::<3>()?);
    id.parse()
}

/// Opens a lock file, creating it if needed. The lock itself is taken on the returned file and
/// ends when the last copy of it is closed, also when its process is killed.
pub fn lock_file(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .at(path)
}

/// Whether somebody holds an exclusive lock on this file. Probes with a shared lock, so two
/// probes never mistake each other for the holder.
pub fn is_locked(path: &Path) -> Result<bool> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).at(path),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e).at(path),
    }
}

/// Makes renames and new names inside a directory survive a power cut.
pub fn sync_dir(path: &Path) -> Result<()> {
    File::open(path).and_then(|dir| dir.sync_all()).at(path)
}

/// Makes many files and directories survive a power cut in about the time that one takes. They are
/// on the same disk as the directory `top`. One that isn't there any more is left out.
pub fn sync_many(top: &Path, paths: &[PathBuf]) -> Result<()> {
    // One after the other takes half a minute for a thousand files on some disks. This writes
    // everything that was changed on this one.
    #[cfg(target_os = "linux")]
    let done = {
        let _ = paths;
        let at_top = File::open(top).at(top)?;
        rustix::fs::syncfs(at_top).map_err(io::Error::from).at(top)
    };
    #[cfg(not(target_os = "linux"))]
    let done = sync_each(top, paths);
    done
}

/// On a Mac, `fsync` only gives a file to the disk, which can still have it in its own memory. That
/// costs little. What comes last lets the disk write down all that it was given.
#[cfg(any(test, not(target_os = "linux")))]
fn sync_each(top: &Path, paths: &[PathBuf]) -> Result<()> {
    for path in paths {
        let meta = match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other.at(path)?,
        };
        // A link is in its directory.
        if meta.is_file() || meta.is_dir() {
            let file = File::open(path).at(path)?;
            rustix::fs::fsync(file).map_err(io::Error::from).at(path)?;
        }
    }
    sync_dir(top)
}

/// A directory and everything below it. No link is followed.
pub fn tree(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = vec![dir.to_owned()];
    let mut at = 0;
    while let Some(path) = found.get(at).cloned() {
        if fs::symlink_metadata(&path).at(&path)?.is_dir() {
            for entry in fs::read_dir(&path).at(&path)? {
                found.push(entry.at(&path)?.path());
            }
        }
        at += 1;
    }
    Ok(found)
}

pub fn write_synced(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = File::create(path).at(path)?;
    file.write_all(bytes).at(path)?;
    file.sync_all().at(path)
}

/// Writes a new file that only this person can read, from its first moment on.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut new = OpenOptions::new();
    new.write(true).create_new(true).mode(0o600);
    let mut file = new.open(path).at(path)?;
    file.write_all(bytes).at(path)?;
    file.sync_all().at(path)
}

/// Reads a small file with a secret in it, a `what`. Like ssh, refuses one that other users could
/// have read.
pub fn read_private(path: &Path, limit: u64, what: &str) -> Result<Vec<u8>> {
    let mode = fs::metadata(path).at(path)?.permissions().mode();
    if mode & 0o077 != 0 {
        let path = path.display();
        return Err(Error::refused(format!(
            "{path} is readable by other users, run `chmod 600 {path}` and consider the {what} leaked if they aren't trusted"
        )));
    }
    read_small(path, limit)
}

/// Whether there is something at this path. Not knowing is an error and no no: whoever hears no may
/// remove what belongs to it. `Path::exists` says no for both.
pub fn is_there(path: &Path) -> Result<bool> {
    if path.try_exists().at(path)? {
        return Ok(true);
    }
    // A link to a disk that isn't there now is there itself.
    for link in [Some(path), path.parent()].into_iter().flatten() {
        if link.is_symlink() {
            fs::metadata(link).at(link)?;
        }
    }
    Ok(false)
}

/// Replaces a file so that readers see the old or the new content, never a part.
pub fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}", random_hex::<4>()?));
    let new = path.with_file_name(name);
    write_synced(&new, bytes)?;
    fs::rename(&new, path).at(path)?;
    path.parent().map_or(Ok(()), sync_dir)
}

/// Reads a small file, and refuses a large one instead of filling memory.
pub fn read_small(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let file = File::open(path).at(path)?;
    file.take(limit + 1).read_to_end(&mut bytes).at(path)?;
    if bytes.len() as u64 > limit {
        let message = format!("{}: larger than {limit} bytes", path.display());
        return Err(Error::refused(message));
    }
    Ok(bytes)
}

/// The names in a directory, sorted. Empty when it doesn't exist.
pub fn names(dir: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).at(dir),
    };
    let mut names = Vec::new();
    for entry in entries {
        if let Ok(name) = entry.at(dir)?.file_name().into_string() {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// When a file was last written, or nothing if that is no time that can be said.
pub fn modified(meta: &fs::Metadata) -> Option<Timestamp> {
    Timestamp::try_from(meta.modified().ok()?).ok()
}

/// Lets this person change a directory of theirs that nobody could. Whether that did something.
pub fn unlock_dir(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    let mode = meta.permissions().mode();
    let open = fs::Permissions::from_mode(mode | 0o700);
    meta.is_dir() && mode & 0o700 != 0o700 && fs::set_permissions(path, open).is_ok()
}

/// Removes a directory with everything in it, also where a build has left directories that nobody
/// may change. Follows no link.
pub fn remove_tree(path: &Path) -> io::Result<()> {
    fn unlock_all(path: &Path) {
        unlock_dir(path);
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                unlock_all(&entry.path());
            }
        }
    }
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            unlock_all(path);
            fs::remove_dir_all(path)
        }
        other => other,
    }
}

/// Removes a directory if there is nothing in it but such directories. Leaves everything else.
pub fn remove_empty(dir: &Path) {
    for name in names(dir).unwrap_or_default() {
        remove_empty(&dir.join(name));
    }
    // The system refuses it for a file, and for a directory that isn't empty.
    let _ = fs::remove_dir(dir);
}

/// The first thing at this path that isn't a directory, or the path itself if it is an empty one.
/// Nothing if nothing is there.
pub fn first_in(path: &Path) -> Option<PathBuf> {
    let is_dir = fs::symlink_metadata(path).ok()?.is_dir();
    let inside = match is_dir {
        true => fs::read_dir(path).ok().into_iter().flatten().flatten(),
        false => return Some(path.to_owned()),
    };
    let found = inside.filter_map(|entry| first_in(&entry.path())).min();
    Some(found.unwrap_or_else(|| path.to_owned()))
}

/// The bytes in a file or directory tree. Links count as nothing and aren't followed. What
/// disappears meanwhile counts as nothing too.
pub fn size(path: &Path) -> u64 {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::read_dir(path)
            .map(|entries| entries.flatten().map(|e| size(&e.path())).sum())
            .unwrap_or(0),
        Ok(meta) if meta.is_file() => meta.len(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tree_is_written_down_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().join("top");
        fs::create_dir_all(top.join("a/b")).unwrap();
        fs::write(top.join("a/file"), "x").unwrap();
        // Neither what is behind a link nor whether there is anything matters.
        std::os::unix::fs::symlink("/", top.join("root")).unwrap();
        std::os::unix::fs::symlink("nowhere", top.join("a/link")).unwrap();
        let mut found = tree(&top).unwrap();
        found.sort();
        let expected = ["", "a", "a/b", "a/file", "a/link", "root"].map(|name| top.join(name));
        assert_eq!(found, expected);
        found.push(top.join("gone"));
        sync_each(&top, &found).unwrap();
        sync_many(&top, &found).unwrap();
        assert!(tree(&top.join("gone")).is_err());
        assert!(sync_many(&top.join("gone"), &[]).is_err());
    }
}
