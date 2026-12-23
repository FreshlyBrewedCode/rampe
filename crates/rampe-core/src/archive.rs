//! Payload archives: a tar inside zstd, the same bytes for the same files.
//!
//! Packing keeps what a macOS app's code signature depends on, the executable bit and symbolic
//! links, and drops owners, times and other modes. Unpacking accepts only what packing makes:
//! directories, files and links that end up inside.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};
use tar::{Archive, Builder, EntryType, Header};

use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::model::{BlobId, RelativePath};

/// Builds are packed once and downloaded many times, so a bit slower than zstd's default.
const LEVEL: i32 = 9;

/// The facts about an archive that go into the signed record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packed {
    pub sha256: BlobId,
    pub size: u64,
    pub unpacked_size: u64,
}

/// Counts and hashes what passes through.
struct Meter<T> {
    inner: T,
    hash: Sha256,
    bytes: u64,
}

impl<T> Meter<T> {
    fn new(inner: T) -> Self {
        Meter {
            inner,
            hash: Sha256::new(),
            bytes: 0,
        }
    }

    fn sha256(self) -> String {
        hex::encode(self.hash.finalize())
    }
}

impl<T: Write> Write for Meter<T> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buffer)?;
        self.hash.update(&buffer[..written]);
        self.bytes += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// An archive that is being written. Whatever is packed goes through here, so equal files give
/// equal bytes and nothing gets in that [`unpack`] would refuse by its kind.
pub(crate) struct Packer {
    tar: Builder<Meter<zstd::Encoder<'static, Meter<File>>>>,
    to: PathBuf,
}

impl Packer {
    pub fn create(to: &Path) -> Result<Self> {
        let file = Meter::new(File::create_new(to).at(to)?);
        let zstd = zstd::Encoder::new(file, LEVEL).at(to)?;
        Ok(Packer {
            tar: Builder::new(Meter::new(zstd)),
            to: to.to_owned(),
        })
    }

    fn header(kind: EntryType, size: u64, executable: bool) -> Header {
        let mut header = Header::new_gnu();
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_size(size);
        header.set_mode(if executable { 0o755 } else { 0o644 });
        header.set_entry_type(kind);
        header
    }

    /// Before everything in it.
    pub fn dir(&mut self, relative: &Path) -> io::Result<()> {
        let mut header = Self::header(EntryType::Directory, 0, true);
        self.tar.append_data(&mut header, relative, io::empty())
    }

    /// Returns whether `from` had all the `size` bytes. More aren't read.
    pub fn file(
        &mut self,
        relative: &Path,
        size: u64,
        executable: bool,
        from: impl Read,
    ) -> io::Result<bool> {
        let mut header = Self::header(EntryType::Regular, size, executable);
        let mut from = from.take(size);
        self.tar.append_data(&mut header, relative, &mut from)?;
        Ok(from.limit() == 0)
    }

    pub fn link(&mut self, relative: &Path, target: &Path) -> io::Result<()> {
        let mut header = Self::header(EntryType::Symlink, 0, true);
        self.tar.append_link(&mut header, relative, target)
    }

    pub fn finish(self) -> Result<Packed> {
        let to = &self.to;
        let tar = self.tar.into_inner().at(to)?;
        let unpacked_size = tar.bytes;
        let file = tar.inner.finish().at(to)?;
        file.inner.sync_all().at(to)?;
        let size = file.bytes;
        Ok(Packed {
            sha256: file.sha256().parse()?,
            size,
            unpacked_size,
        })
    }
}

/// Packs the contents of `from` into the new file `to`.
pub fn pack(from: &Path, to: &Path) -> Result<Packed> {
    let root = fs::canonicalize(from).at(from)?;
    let mut packer = Packer::create(to)?;
    add_dir(&mut packer, &root, Path::new(""))?;
    packer.finish()
}

pub(crate) fn changed_meanwhile(path: &Path) -> Error {
    Error::invalid(format!(
        "{} changed while it was packed, publish again when nothing writes to it",
        path.display()
    ))
}

pub(crate) fn no_plain_file(path: &Path) -> Error {
    Error::invalid(format!(
        "{} is not a file, directory or link, so it can't be published",
        path.display()
    ))
}

fn add_dir(packer: &mut Packer, root: &Path, dir: &Path) -> Result<()> {
    let path = root.join(dir);
    let mut names = Vec::new();
    for entry in fs::read_dir(&path).at(&path)? {
        names.push(entry.at(&path)?.file_name());
    }
    names.sort();
    for name in names {
        let relative = dir.join(&name);
        let path = root.join(&relative);
        inside(&relative).map_err(|e| Error::invalid(e.message))?;
        let meta = fs::symlink_metadata(&path).at(&path)?;
        if meta.is_dir() {
            packer.dir(&relative).at(&path)?;
            add_dir(packer, root, &relative)?;
        } else if meta.is_file() {
            let executable = meta.permissions().mode() & 0o100 != 0;
            let file = File::open(&path).at(&path)?;
            let complete = packer.file(&relative, meta.len(), executable, file);
            if !complete.at(&path)? {
                return Err(changed_meanwhile(&path));
            }
        } else if meta.is_symlink() {
            let target = fs::read_link(&path).at(&path)?;
            check_link(&relative, &target)
                .and_then(|()| ends_inside(root, &path))
                .map_err(|e| Error::invalid(e.message))?;
            packer.link(&relative, &target).at(&path)?;
        } else {
            return Err(no_plain_file(&path));
        }
    }
    Ok(())
}

/// Whether `file` holds exactly the bytes that a signed record promises. Leaves it at the start.
pub(crate) fn check_blob(file: &mut File, sha256: &BlobId, size: u64) -> Result<()> {
    copy_checked(&mut *file, io::sink(), sha256, size)?;
    io::Seek::rewind(file)
        .map_err(|e| Error::new(Kind::Io, format!("can't read the payload again: {e}")))
}

/// Copies a payload and fails unless it has exactly the promised size and hash. Reads at most one
/// byte more than promised.
pub(crate) fn copy_checked(
    from: impl Read,
    to: impl Write,
    sha256: &BlobId,
    size: u64,
) -> Result<()> {
    let mut to = Meter::new(to);
    io::copy(&mut from.take(size.saturating_add(1)), &mut to)
        .map_err(|e| Error::new(Kind::Io, format!("the payload could not be copied: {e}")))?;
    if to.bytes < size {
        return Err(Error::refused(format!(
            "the payload ends after {} of {size} bytes",
            to.bytes
        )));
    }
    if to.bytes > size {
        return Err(Error::refused(format!(
            "the payload is larger than the {size} bytes in the signed record"
        )));
    }
    if to.sha256() != sha256.as_str() {
        return Err(Error::refused(
            "the payload is not the one that was signed, its SHA-256 differs",
        ));
    }
    Ok(())
}

/// Ends with an error instead of delivering more than the signed record states.
struct Bounded<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buffer)?;
        self.left = self.left.checked_sub(read as u64).ok_or_else(|| {
            let message = "it unpacks to more than the signed record states";
            io::Error::new(io::ErrorKind::InvalidData, message)
        })?;
        Ok(read)
    }
}

/// Unpacks into the new directory `into`. On an error the directory is left half full, so unpack
/// to a temporary place and rename.
pub fn unpack(archive: impl Read, unpacked_size: u64, into: &Path) -> Result<()> {
    unpack_with(archive, unpacked_size, into, inside)
}

/// The same for source, which has one rule more, see [`in_source`].
pub(crate) fn unpack_source(archive: impl Read, unpacked_size: u64, into: &Path) -> Result<()> {
    unpack_with(archive, unpacked_size, into, in_source)
}

fn unpack_with(
    archive: impl Read,
    unpacked_size: u64,
    into: &Path,
    allowed: fn(&Path) -> Result<PathBuf>,
) -> Result<()> {
    let bad = |e: io::Error| Error::refused(format!("the archive is not usable: {e}"));
    fs::create_dir(into).at(into)?;
    let root = fs::canonicalize(into).at(into)?;
    let mut tar = Archive::new(Bounded {
        inner: zstd::Decoder::new(archive).map_err(bad)?,
        left: unpacked_size,
    });
    // Links are made after everything else, so nothing can be written through one.
    let mut links = Vec::new();
    let mut dirs = BTreeSet::from([PathBuf::new()]);
    for entry in tar.entries().map_err(bad)? {
        let mut entry = entry.map_err(bad)?;
        let relative = allowed(&entry.path().map_err(bad)?)?;
        let path = root.join(&relative);
        if !dirs.contains(relative.parent().unwrap_or(Path::new(""))) {
            return Err(Error::refused(format!(
                "the archive has {} before its directory",
                relative.display()
            )));
        }
        match entry.header().entry_type() {
            EntryType::Directory => {
                fs::create_dir(&path).map_err(|e| occupied(e, &path))?;
                dirs.insert(relative);
            }
            EntryType::Regular => {
                let executable = entry.header().mode().map_err(bad)? & 0o100 != 0;
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(if executable { 0o755 } else { 0o644 })
                    .open(&path)
                    .map_err(|e| occupied(e, &path))?;
                let size = entry.size();
                let copied = io::copy(&mut entry, &mut file).map_err(|e| match e.kind() {
                    io::ErrorKind::InvalidData => bad(e),
                    _ => Error::new(Kind::Io, format!("{}: {e}", path.display())),
                })?;
                if copied != size {
                    return Err(Error::refused("the archive ends in the middle of a file"));
                }
                file.sync_all().at(&path)?;
            }
            EntryType::Symlink => {
                let target = entry.link_name().map_err(bad)?.unwrap_or_default();
                check_link(&relative, &target)?;
                links.push((path, target.into_owned()));
            }
            other => {
                return Err(Error::refused(format!(
                    "the archive has {} of the type {other:?}, only files, directories and symbolic links are allowed",
                    relative.display()
                )));
            }
        }
    }
    // What follows the last entry counts too, or the stated size would mean nothing.
    let mut rest = tar.into_inner();
    io::copy(&mut rest, &mut io::sink()).map_err(bad)?;
    if rest.left != 0 {
        return Err(Error::refused(
            "the archive unpacks to less than the signed record states",
        ));
    }
    for (path, target) in &links {
        symlink(target, path).map_err(|e| occupied(e, path))?;
    }
    for (path, _) in &links {
        ends_inside(&root, path)?;
    }
    for dir in &dirs {
        files::sync_dir(&root.join(dir))?;
    }
    Ok(())
}

fn occupied(error: io::Error, path: &Path) -> Error {
    if error.kind() == io::ErrorKind::AlreadyExists {
        let message = format!("the archive has two entries for {}", path.display());
        return Error::refused(message);
    }
    Error::new(Kind::Io, format!("{}: {error}", path.display()))
}

/// The path of an entry, without a trailing slash.
fn inside(path: &Path) -> Result<PathBuf> {
    let shown = path.display();
    let text = path.to_str().ok_or_else(|| {
        Error::refused(format!("{shown} has a name that isn't valid Unicode text"))
    })?;
    text.parse::<RelativePath>()
        .map_err(|e| Error::refused(format!("a path in the payload is not allowed: {e}")))?;
    Ok(path.components().collect())
}

/// The path of an entry in an archive of source. Git never tracks anything below a `.git`, so
/// packing never makes one. It would be a repository whose configuration and hooks run programs as
/// soon as somebody uses git in the unpacked directory.
pub(crate) fn in_source(path: &Path) -> Result<PathBuf> {
    let relative = inside(path)?;
    if relative
        .iter()
        .any(|part| part.eq_ignore_ascii_case(".git"))
    {
        let shown = relative.display();
        return Err(Error::refused(format!(
            "{shown} belongs to a git repository, which is no source"
        )));
    }
    Ok(relative)
}

/// The part of the link rule that needs no file system: relative, and never above the root.
pub(crate) fn check_link(link: &Path, target: &Path) -> Result<()> {
    let mut depth = link.components().count() as i64 - 1;
    for part in target.components() {
        match part {
            Component::Normal(_) => depth += 1,
            Component::ParentDir => depth -= 1,
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => depth = -1,
        }
        if depth < 0 {
            return Err(Error::refused(format!(
                "the link {} points outside the payload, to {}",
                link.display(),
                target.display()
            )));
        }
    }
    Ok(())
}

/// The other part: links can lead through links, so ask the file system where this one ends.
fn ends_inside(root: &Path, link: &Path) -> Result<()> {
    match fs::canonicalize(link) {
        Ok(end) if end.starts_with(root) => Ok(()),
        _ => Err(Error::refused(format!(
            "the link {} doesn't lead to a file inside the payload",
            link.strip_prefix(root).unwrap_or(link).display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Packs entries as given, without any of the checks in `pack`.
    struct Forge(Builder<Vec<u8>>);

    impl Forge {
        fn new() -> Self {
            Forge(Builder::new(Vec::new()))
        }

        fn add(mut self, kind: EntryType, path: &str, target: &str, data: &[u8]) -> Self {
            let mut header = Header::new_gnu();
            header.set_entry_type(kind);
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            // Written directly, because the crate refuses to write `..`.
            let old = header.as_old_mut();
            old.name[..path.len()].copy_from_slice(path.as_bytes());
            old.linkname[..target.len()].copy_from_slice(target.as_bytes());
            header.set_cksum();
            self.0.append(&header, data).unwrap();
            self
        }

        fn file(self, path: &str) -> Self {
            self.add(EntryType::Regular, path, "", b"data")
        }

        fn dir(self, path: &str) -> Self {
            self.add(EntryType::Directory, path, "", b"")
        }

        fn link(self, path: &str, target: &str) -> Self {
            self.add(EntryType::Symlink, path, target, b"")
        }

        fn unpack(self) -> Result<Vec<String>> {
            let tar = self.0.into_inner().unwrap();
            unpack_tar(&tar, tar.len() as u64)
        }

        fn unpack_source(self) -> Result<Vec<String>> {
            let tar = self.0.into_inner().unwrap();
            let (packed, size) = (zstd::encode_all(&tar[..], 1).unwrap(), tar.len() as u64);
            unpack_beside(|into| super::unpack_source(&packed[..], size, into))
        }
    }

    /// Unpacks next to a file that must survive, and lists what was made.
    fn unpack_tar(tar: &[u8], size: u64) -> Result<Vec<String>> {
        let packed = zstd::encode_all(tar, 1).unwrap();
        unpack_beside(|into| unpack(&packed[..], size, into))
    }

    fn unpack_beside(unpack: impl FnOnce(&Path) -> Result<()>) -> Result<Vec<String>> {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("outside"), "untouched").unwrap();
        let into = dir.path().join("build");
        let result = unpack(&into);
        let outside = fs::read_to_string(dir.path().join("outside")).unwrap();
        assert_eq!(outside, "untouched");
        assert_eq!(files::names(dir.path()).unwrap(), ["build", "outside"]);
        result.and_then(|()| files::names(&into))
    }

    #[track_caller]
    fn refused(result: Result<Vec<String>>, expected: &str) {
        let error = result.unwrap_err();
        assert_eq!(error.kind, Kind::Refused, "{error}");
        assert!(error.message.contains(expected), "{error}");
    }

    fn sample(dir: &Path) {
        let versions = dir.join("Demo.app/Contents/Frameworks/Kit.framework/Versions");
        fs::create_dir_all(versions.join("A")).unwrap();
        fs::write(versions.join("A/Kit"), "code").unwrap();
        symlink("A", versions.join("Current")).unwrap();
        symlink("Versions/Current/Kit", versions.join("../Kit")).unwrap();
        fs::create_dir(dir.join("empty")).unwrap();
        fs::write(dir.join("run.sh"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o700)).unwrap();
        let long = "long-".repeat(40);
        fs::write(dir.join(&long), "x").unwrap();
        symlink(&long, dir.join("to-long")).unwrap();
    }

    #[test]
    fn keeps_what_matters_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let [one, two] = ["one", "two"].map(|name| {
            let from = dir.path().join(name);
            fs::create_dir(&from).unwrap();
            sample(&from);
            from
        });
        fs::set_permissions(two.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        let blob = dir.path().join("blob");
        let packed = pack(&one, &blob).unwrap();
        assert_eq!(packed.size, fs::metadata(&blob).unwrap().len());
        // Other times and other group permissions, still the same bytes.
        assert_eq!(pack(&two, &dir.path().join("blob2")).unwrap(), packed);

        let out = dir.path().join("out");
        unpack(File::open(&blob).unwrap(), packed.unpacked_size, &out).unwrap();
        let framework = out.join("Demo.app/Contents/Frameworks/Kit.framework");
        let link = |path: &str| fs::read_link(framework.join(path)).unwrap();
        assert_eq!(link("Versions/Current"), Path::new("A"));
        assert_eq!(link("Kit"), Path::new("Versions/Current/Kit"));
        assert_eq!(fs::read(framework.join("Kit")).unwrap(), b"code");
        assert!(out.join("empty").is_dir());
        assert_eq!(fs::read(out.join("to-long")).unwrap(), b"x");
        let mode = |path: &str| fs::metadata(out.join(path)).unwrap().permissions().mode();
        assert_eq!(mode("run.sh") & 0o100, 0o100);
        assert_eq!(mode("to-long") & 0o111, 0);
        // And packing the result gives the same bytes again.
        assert_eq!(pack(&out, &dir.path().join("blob3")).unwrap(), packed);
    }

    #[test]
    fn packing_refuses_links_that_leave() {
        for target in ["/etc/hostname", "../secret", "missing", "self"] {
            let dir = tempfile::tempdir().unwrap();
            let from = dir.path().join("from");
            fs::create_dir(&from).unwrap();
            fs::write(dir.path().join("secret"), "").unwrap();
            symlink(target, from.join("self")).unwrap();
            let error = pack(&from, &dir.path().join("blob")).unwrap_err();
            assert_eq!(error.kind, Kind::Invalid, "{target}: {error}");
        }
    }

    #[test]
    fn unpacks_an_ordinary_archive() {
        let made = Forge::new().dir("d/").file("d/a").link("l", "d/a").unpack();
        assert_eq!(made.unwrap(), ["d", "l"]);
    }

    #[test]
    fn refuses_paths_that_escape() {
        for path in [
            "/outside",
            "../outside",
            "d/../../outside",
            "..",
            ".",
            "./x",
        ] {
            refused(Forge::new().dir("d").file(path).unpack(), "not allowed");
        }
    }

    #[test]
    fn refuses_links_that_escape() {
        for target in ["/etc", "../outside", "d/../../outside", ".."] {
            let result = Forge::new().dir("d").link("l", target).unpack();
            refused(result, "points outside");
        }
        // `up` is three deep but leads to the top, so `up/..` looks fine and still leaves.
        let result = Forge::new()
            .dir("a")
            .dir("a/b")
            .link("a/b/up", "../..")
            .link("sneaky", "a/b/up/../outside")
            .unpack();
        refused(result, "doesn't lead to a file inside");
        refused(Forge::new().link("l", "missing").unpack(), "doesn't lead");
        refused(Forge::new().link("l", "l").unpack(), "doesn't lead");
    }

    #[test]
    fn refuses_writing_through_a_link() {
        let through = Forge::new().dir("d").link("l", "d").file("l/x").unpack();
        refused(through, "before its directory");
        let replaced = Forge::new().file("f").link("l", "f").file("l").unpack();
        refused(replaced, "two entries");
        let link_in_link = Forge::new().dir("d").link("l", "d").link("l/x", "d");
        refused(link_in_link.unpack(), "before its directory");
        refused(Forge::new().file("f").file("f").unpack(), "two entries");
        refused(Forge::new().dir("d").dir("d").unpack(), "two entries");
        refused(Forge::new().file("d/x").unpack(), "before its directory");
    }

    #[test]
    fn refuses_other_kinds_of_entries() {
        for kind in [
            EntryType::Link,
            EntryType::Fifo,
            EntryType::Char,
            EntryType::Block,
            EntryType::GNUSparse,
        ] {
            let result = Forge::new().file("f").add(kind, "x", "f", b"").unpack();
            assert_eq!(result.unwrap_err().kind, Kind::Refused, "{kind:?}");
        }
    }

    #[test]
    fn refuses_other_sizes_than_signed() {
        let tar = Forge::new().file("f").0.into_inner().unwrap();
        let size = tar.len() as u64;
        unpack_tar(&tar, size).unwrap();
        refused(unpack_tar(&tar, size - 1), "more than");
        refused(unpack_tar(&tar, size + 1), "less than");
        // Data hidden behind the end of the archive counts.
        let mut padded = tar.clone();
        padded.extend([1; 4096]);
        refused(unpack_tar(&padded, size), "more than");
        // A header that promises more than there is.
        refused(unpack_tar(&tar[..514], 514), "middle of a file");
    }

    #[test]
    fn source_is_unpacked_by_the_same_rules_and_has_no_repository() {
        let made = Forge::new().dir("d").file("d/a").link("l", "d/a");
        assert_eq!(made.unpack_source().unwrap(), ["d", "l"]);
        let looks_similar = Forge::new().file(".gitignore").dir("a.git").file("git");
        looks_similar.unpack_source().unwrap();
        for bad in [
            Forge::new().dir(".git"),
            Forge::new().dir("d").file("d/.git"),
            Forge::new().dir(".GIT"),
            Forge::new().file("f").link(".Git", "f"),
        ] {
            refused(bad.unpack_source(), "belongs to a git repository");
        }
        // A build may have one, whatever for.
        Forge::new().dir(".git").unpack().unwrap();
        refused(Forge::new().file("../outside").unpack_source(), "allowed");
        refused(Forge::new().link("l", "..").unpack_source(), "outside");
        refused(Forge::new().link("l", "gone").unpack_source(), "lead");
        let through = Forge::new().dir("d").link("l", "d").file("l/x");
        refused(through.unpack_source(), "before its directory");
        let hard = Forge::new().file("f").add(EntryType::Link, "x", "f", b"");
        refused(hard.unpack_source(), "only files, directories");
    }

    #[test]
    fn refuses_garbage() {
        let dir = tempfile::tempdir().unwrap();
        let error = unpack(&b"not zstd"[..], 8, &dir.path().join("x")).unwrap_err();
        assert_eq!(error.kind, Kind::Refused);
    }

    #[test]
    fn special_permissions_are_dropped() {
        let mut header = Header::new_gnu();
        header.set_path("app").unwrap();
        header.set_size(4);
        // Set user and group id, sticky, and writable for everybody.
        header.set_mode(0o7777);
        header.set_cksum();
        let mut tar = Builder::new(Vec::new());
        tar.append(&header, &b"data"[..]).unwrap();
        let tar = tar.into_inner().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let packed = zstd::encode_all(&tar[..], 1).unwrap();
        let into = dir.path().join("build");
        unpack(&packed[..], tar.len() as u64, &into).unwrap();
        let mode = fs::metadata(into.join("app")).unwrap().permissions().mode();
        assert_eq!(mode & 0o7022, 0, "{mode:o}");
        assert_eq!(mode & 0o100, 0o100);
    }
}
