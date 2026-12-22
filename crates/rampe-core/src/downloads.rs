//! Files that a build server hands out besides releases, such as the launcher's own app for a
//! computer that has no Rampe yet.
//!
//! They lie in `downloads` in the store under plain names. **Nothing signs them**: whoever gets
//! one trusts the server and the way to it. Cleanup leaves them alone.

use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::str::FromStr;

use jiff::Timestamp;
use rustix::fs::OFlags;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::store::Store;

const DIR: &str = "downloads";
const LONGEST_NAME: usize = 128;

/// An archive with this ending has a Mac app in it.
const MAC_APP: &str = "-macos-arm64.tar.gz";

/// A file name that needs no escaping in a path, a page, a header or a shell, and can't lead out
/// of its directory.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct DownloadName(String);

impl DownloadName {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Where the server has it.
    pub fn path(&self) -> String {
        format!("/downloads/{self}")
    }

    /// The command that installs a Mac app from `server`, or nothing if this isn't one. Without a
    /// browser in between, macOS doesn't ask about an app that isn't notarised.
    pub fn install_line(&self, server: &str) -> Option<String> {
        let line = || {
            let path = self.path();
            format!("curl -fsSL {server}{path} | tar -xz -C /Applications")
        };
        self.0.ends_with(MAC_APP).then(line)
    }
}

impl FromStr for DownloadName {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        let allowed = |c: char| c.is_ascii_alphanumeric() || ".-_".contains(c);
        let long = text.len() > LONGEST_NAME;
        if text.is_empty() || long || text.starts_with('.') || !text.chars().all(allowed) {
            let shown: String = text.chars().take(LONGEST_NAME).collect();
            return Err(Error::invalid(format!(
                "`{}` can't be the name of a download: use 1 to {LONGEST_NAME} letters, digits, `.`, `-` and `_`, and no `.` at the start",
                shown.escape_debug()
            )));
        }
        Ok(DownloadName(text.to_owned()))
    }
}

impl fmt::Display for DownloadName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An open file, so it stays the same one when another takes its name.
#[derive(Debug)]
pub struct Download {
    pub name: DownloadName,
    pub size: u64,
    pub offered: Timestamp,
    /// Differs when the content does: device, inode, and when it was changed.
    pub version: (u64, u64, i64, i64),
    pub file: File,
}

impl Download {
    /// Only a plain file. A link could lead anywhere, and opening a pipe could wait forever.
    fn open(name: DownloadName, path: &Path) -> Result<Self> {
        let nothing = || Error::not_found(format!("there is no download `{name}`"));
        let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let opened = OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits() as i32)
            .open(path);
        let file = match opened {
            Ok(file) => file,
            // A link says "loop" here, and a socket something else again.
            Err(e) => {
                return Err(match fs::symlink_metadata(path) {
                    Ok(meta) if meta.is_file() => {
                        Error::new(Kind::Io, format!("{}: {e}", path.display()))
                    }
                    _ => nothing(),
                });
            }
        };
        let meta = file.metadata().at(path)?;
        if !meta.is_file() {
            return Err(nothing());
        }
        let offered = Timestamp::try_from(meta.modified().at(path)?)
            .map_err(|e| Error::new(Kind::Io, format!("{}: {e}", path.display())))?;
        Ok(Download {
            size: meta.len(),
            offered,
            version: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            file,
            name,
        })
    }

    /// Reads all of it.
    pub fn sha256(&self) -> Result<String> {
        let mut hash = Sha256::new();
        // Leaves the position in the file alone, for whoever sends it afterwards.
        let mut offset = 0;
        let mut piece = vec![0; 256 * 1024];
        loop {
            let read = std::os::unix::fs::FileExt::read_at(&self.file, &mut piece, offset);
            match read.at(Path::new(self.name.as_str()))? {
                0 => return Ok(hex::encode(hash.finalize())),
                read => {
                    hash.update(&piece[..read]);
                    offset += read as u64;
                }
            }
        }
    }
}

impl Store {
    /// All downloads by name. What is no plain file or has another kind of name isn't one.
    pub fn downloads(&self) -> Result<Vec<Download>> {
        let mut downloads = Vec::new();
        for name in files::names(&self.root().join(DIR))? {
            let Ok(name) = name.parse() else { continue };
            match self.offered(&name) {
                Err(e) if e.kind == Kind::NotFound => {}
                download => downloads.push(download?),
            }
        }
        Ok(downloads)
    }

    pub fn offered(&self, name: &DownloadName) -> Result<Download> {
        let dir = self.root().join(DIR);
        // Where the file system ignores case, as on a Mac, another spelling would open the same
        // file. Only the name as it was offered counts.
        if !files::names(&dir)?
            .iter()
            .any(|known| known == name.as_str())
        {
            return Err(Error::not_found(format!("there is no download `{name}`")));
        }
        Download::open(name.clone(), &dir.join(name.as_str()))
    }

    /// Copies a file to the downloads, in place of one with the same name. Without a name it
    /// keeps its own.
    pub fn offer(&self, file: &Path, name: Option<DownloadName>) -> Result<Download> {
        let name = match name {
            Some(name) => name,
            None => {
                let own = file.file_name().unwrap_or_default().to_string_lossy();
                own.parse().map_err(|e: Error| {
                    Error::invalid(format!("{e}. Choose another one with --name"))
                })?
            }
        };
        if !fs::metadata(file).at(file)?.is_file() {
            let message = format!("{} is not a file", file.display());
            return Err(Error::invalid(message));
        }
        let mut from = File::open(file).at(file)?;
        // Copying may take a while, so not under the lock.
        let workspace = self.workspace(&self.lock()?)?;
        let new = workspace.path("download");
        let mut to = File::create_new(&new).at(&new)?;
        io::copy(&mut from, &mut to).at(file)?;
        to.sync_all().at(&new)?;
        drop(to);
        let download = Download::open(name, &new)?;

        let _lock = self.lock()?;
        let dir = self.root().join(DIR);
        if !dir.is_dir() {
            DirBuilder::new().mode(0o700).create(&dir).at(&dir)?;
            files::sync_dir(self.root())?;
        }
        let path = dir.join(download.name.as_str());
        fs::rename(&new, &path).at(&path)?;
        files::sync_dir(&dir)?;
        Ok(download)
    }

    pub fn withdraw(&self, name: &DownloadName) -> Result<()> {
        let lock = self.lock()?;
        self.offered(name)?;
        let workspace = self.workspace(&lock)?;
        workspace.discard(&self.root().join(DIR).join(name.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn name(text: &str) -> DownloadName {
        text.parse().unwrap()
    }

    #[test]
    fn names() {
        let longest = "a".repeat(LONGEST_NAME);
        for good in ["a", "Rampe-macos-arm64.tar.gz", "a_b..c", "7", &longest] {
            assert_eq!(name(good).as_str(), good);
        }
        let long = "a".repeat(LONGEST_NAME + 1);
        for bad in [
            "", ".", "..", ".hidden", "../a", "a/b", "/a", "a\\b", "a b", "a\n", "a\0", "a%2e",
            "a;b", "a$b", "a'b", "a\"b", "ä", &long,
        ] {
            let error = bad.parse::<DownloadName>().unwrap_err();
            assert_eq!(error.kind, Kind::Invalid, "{bad:?}");
        }
    }

    #[test]
    fn only_a_mac_app_has_an_install_line() {
        let server = "https://build.example.com:8449";
        assert_eq!(
            name("Rampe-macos-arm64.tar.gz")
                .install_line(server)
                .unwrap(),
            "curl -fsSL https://build.example.com:8449/downloads/Rampe-macos-arm64.tar.gz | tar -xz -C /Applications"
        );
        for other in ["Rampe-linux-arm64.tar.gz", "Rampe-macos-arm64.zip", "notes"] {
            assert_eq!(name(other).install_line(server), None);
        }
    }

    #[test]
    fn offered_replaced_and_withdrawn() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        assert!(store.downloads().unwrap().is_empty());
        let file = dir.path().join("app.bin");
        fs::write(&file, "abc").unwrap();
        let first = store.offer(&file, None).unwrap();
        assert_eq!((first.name.as_str(), first.size), ("app.bin", 3));
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(first.sha256().unwrap(), abc);

        fs::write(&file, "other").unwrap();
        store.offer(&file, Some(name("app.bin"))).unwrap();
        let [now] = &store.downloads().unwrap()[..] else {
            panic!("one file replaced the other")
        };
        assert_eq!(now.size, 5);
        assert_ne!(now.version, first.version);
        // Whoever was reading the old one still does.
        assert_eq!(first.sha256().unwrap(), abc);
        assert_eq!(store.usage().unwrap().downloads, 5);

        store.withdraw(&name("app.bin")).unwrap();
        assert!(store.downloads().unwrap().is_empty());
        let error = store.withdraw(&name("app.bin")).unwrap_err();
        assert_eq!(error.kind, Kind::NotFound);
        assert!(files::names(&store.root().join("tmp")).unwrap().is_empty());
    }

    #[test]
    fn what_can_not_be_offered() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        let odd = dir.path().join("two words");
        fs::write(&odd, "x").unwrap();
        let error = store.offer(&odd, None).unwrap_err();
        assert_eq!(error.kind, Kind::Invalid);
        assert!(error.message.contains("--name"), "{error}");
        let error = store.offer(dir.path(), Some(name("dir"))).unwrap_err();
        assert_eq!(error.kind, Kind::Invalid);
        let missing = dir.path().join("missing");
        assert_eq!(store.offer(&missing, None).unwrap_err().kind, Kind::Io);
        assert!(!store.root().join(DIR).exists());
    }

    #[test]
    fn only_plain_files_count_and_cleanup_keeps_them() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        let file = dir.path().join("secret");
        fs::write(&file, "secret").unwrap();
        store.offer(&file, Some(name("good"))).unwrap();
        let downloads = store.root().join(DIR);
        symlink(&file, downloads.join("outside")).unwrap();
        symlink("good", downloads.join("inside")).unwrap();
        fs::create_dir(downloads.join("directory")).unwrap();
        fs::write(downloads.join(".hidden"), "x").unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(downloads.join("socket")).unwrap();
        let mkfifo = std::process::Command::new("mkfifo")
            .arg(downloads.join("pipe"))
            .status();
        assert!(mkfifo.unwrap().success());

        for not in ["outside", "inside", "directory", "socket", "pipe"] {
            let error = store.offered(&name(not)).unwrap_err();
            assert_eq!(error.kind, Kind::NotFound, "{not}");
            assert_eq!(store.withdraw(&name(not)).unwrap_err().kind, Kind::NotFound);
        }
        let strict = crate::cleanup::Policy {
            keep_newest: 0,
            keep_days: 0,
            max_total_mb: 0,
            max_reports: 0,
            max_reports_mb: 0,
        };
        store.clean(&strict, files::now(), false).unwrap();
        let left: Vec<_> = store.downloads().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].name, name("good"));

        // Offering replaces a link and doesn't write through it.
        fs::write(dir.path().join("new"), "new").unwrap();
        store
            .offer(&dir.path().join("new"), Some(name("outside")))
            .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "secret");
        assert_eq!(store.offered(&name("outside")).unwrap().size, 3);
    }
}
