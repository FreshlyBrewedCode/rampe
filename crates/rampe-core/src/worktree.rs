//! The source of an app as it goes into a release: the files that git tracks, with the content that
//! they have in the working tree.
//!
//! First everything is listed and checked, so that somebody hears what is wrong before a long
//! build. Then exactly that is packed. A file that is another one by then stops it, and no link is
//! ever followed, also none that appeared meanwhile.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use icu_normalizer::DecomposingNormalizerBorrowed;
use rustix::fs::{AtFlags, FileType, Mode, OFlags, openat, readlinkat, statat};
use rustix::io::Errno;

use crate::archive::{self, Packed, Packer, Repositories, shown};
use crate::error::{At, Error, Result};
use crate::git;
use crate::model::{PlainPath, SourceBuild, size_text};

/// How much source a release can carry. Every release costs this on the server, and agents publish
/// many.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Of all files together, unpacked.
    pub bytes: u64,
    pub files: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            bytes: 1_000_000_000,
            files: 100_000,
        }
    }
}

/// An error names at most so many files.
const MOST_NAMED: usize = 20;

/// What was there when it was listed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    File(Look),
    /// Not a path, because two that lead to the same place can be written in different ways.
    Link(OsString),
}

/// By this a file is told from another one that has taken its place, or from itself with other
/// content.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Look {
    size: u64,
    executable: bool,
    inode: u64,
    modified: (i64, i64),
}

impl Look {
    /// Nothing if it isn't a plain file.
    fn at(file: &File) -> io::Result<Option<Self>> {
        let meta = file.metadata()?;
        Ok(meta.is_file().then(|| Look {
            size: meta.len(),
            executable: meta.mode() & 0o100 != 0,
            inode: meta.ino(),
            modified: (meta.mtime(), meta.mtime_nsec()),
        }))
    }
}

/// The files of a project that are its source, checked and not yet packed.
#[derive(Clone, Debug)]
pub struct SourceTree {
    root: PathBuf,
    /// Where `root` is in its repository. Nothing at the top.
    dir: Option<PlainPath>,
    exclude: Exclude,
    entries: BTreeMap<PathBuf, Entry>,
    dirs: BTreeSet<PathBuf>,
}

/// What the publisher keeps out of the source: files, and directories with all that is in them.
#[derive(Clone, Debug)]
struct Exclude(BTreeSet<PathBuf>);

impl Exclude {
    /// The path by which something is left out. Names are compared as git has them.
    fn covering(&self, path: &Path) -> Option<&PathBuf> {
        path.ancestors().find_map(|above| self.0.get(above))
    }

    /// Takes what is left out of these lists. A path that is in none of them is refused: it would
    /// be a slip of the pen, and what it was meant to keep out would be published.
    fn apply(&self, lists: [&mut Vec<PathBuf>; 4]) -> Result<()> {
        self.check_forms(&lists)?;
        let mut unused: BTreeSet<&PathBuf> = self.0.iter().collect();
        for list in lists {
            list.retain(|path| match self.covering(path) {
                Some(by) => {
                    unused.remove(by);
                    false
                }
                None => true,
            });
        }
        none_of(
            unused,
            "`exclude` in [source] names what git doesn't know here, so it would keep nothing out",
            "Correct it, also in upper and lower case, or remove it. What git ignores stays out anyway",
        )
    }

    /// Unicode has two ways to write a letter such as `é`, which nobody can tell apart by looking.
    fn check_forms(&self, lists: &[&mut Vec<PathBuf>; 4]) -> Result<()> {
        let form = |path: &Path| {
            let path = path.to_str()?;
            Some(
                DecomposingNormalizerBorrowed::new_nfd()
                    .normalize(path)
                    .into_owned(),
            )
        };
        let known: BTreeSet<&Path> = lists
            .iter()
            .flat_map(|list| list.iter())
            .flat_map(|p| p.ancestors())
            .collect();
        let is_plain = |path: &Path| path.as_os_str().as_bytes().is_ascii();
        let unused = self
            .0
            .iter()
            .filter(|path| !is_plain(path) && !known.contains(path.as_path()));
        for path in unused {
            let same = known.iter().find(|k| !is_plain(k) && form(k) == form(path));
            if let Some(same) = same {
                // As both can be written in the manifest.
                let spelled = |path: &Path| -> String {
                    let path = path.to_string_lossy();
                    let chars = path.chars().map(|c| match (c.is_ascii(), u32::from(c)) {
                        (true, _) => c.to_string(),
                        (_, code @ ..=0xffff) => format!("\\u{code:04x}"),
                        (_, code) => format!("\\U{code:08x}"),
                    });
                    chars.collect()
                };
                return Err(Error::invalid(format!(
                    "`exclude` in [source] has {} in another Unicode form than git has it, although both look the same: \"{}\" and not \"{}\". Write it like git, these escapes work in the manifest too",
                    shown(path),
                    spelled(path),
                    spelled(same)
                )));
            }
        }
        Ok(())
    }
}

/// The same for whoever has only the record. Names count as equal if a Mac takes them for equal,
/// because the files that were left out and the others have to fit on one disk there.
pub(crate) struct LeftOut(BTreeSet<Vec<String>>);

impl LeftOut {
    pub fn new(paths: &[PlainPath]) -> Self {
        LeftOut(paths.iter().map(|p| Self::names(p.as_path())).collect())
    }

    fn names(path: &Path) -> Vec<String> {
        let names = path.iter().map(OsStr::to_string_lossy);
        names.map(|name| as_a_mac_reads(&name)).collect()
    }

    pub fn has(&self, path: &Path) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let names = Self::names(path);
        (1..=names.len()).any(|count| self.0.contains(&names[..count]))
    }

    /// Whether something was left out below this path. Then it is a directory in the repository.
    pub fn is_below(&self, path: &Path) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let names = Self::names(path);
        // Paths are in order, so what is below one comes right after it.
        let mut next = self
            .0
            .range(names.clone()..)
            .filter(|other| **other != names);
        next.next().is_some_and(|other| other.starts_with(&names))
    }
}

/// Why a path leads to nothing in the source.
enum Astray {
    Missing(PathBuf),
    Outside,
    InACircle,
}

impl SourceTree {
    /// Lists the source in `dir`, which must be in a git working tree, without what is excluded.
    pub fn list(dir: &Path, exclude: &[PlainPath]) -> Result<Self> {
        Self::list_within(dir, exclude, &Limits::default())
    }

    pub fn list_within(dir: &Path, exclude: &[PlainPath], limits: &Limits) -> Result<Self> {
        let git::Files {
            dir: place,
            mut tracked,
            mut unknown,
            mut submodules,
            mut unwatched,
        } = git::files(dir)?;
        let place = match place.as_os_str().is_empty() {
            true => None,
            false => Some(place_in_repository(&place)?),
        };
        let left_out = LeftOut::new(exclude);
        let exclude = Exclude(exclude.iter().map(|p| p.as_path().to_owned()).collect());
        exclude.apply([&mut tracked, &mut unknown, &mut submodules, &mut unwatched])?;
        none_of(
            &submodules,
            "git submodules can't go into a release yet, because git knows only their commits here and not their files",
            "List them under `exclude` in [source], or publish without source with --no-source",
        )?;
        none_of(
            &unwatched,
            "git was told not to look at these files, by a sparse checkout or by `git update-index`. So nobody would hear that they are missing or changed",
            "Use `git sparse-checkout disable`, or `git update-index --no-skip-worktree --no-assume-unchanged FILE`, or list them under `exclude` in [source]",
        )?;
        none_of(
            &unknown,
            "these files are neither tracked nor ignored by git. Without them the source may not build, or they may be nobody's business",
            "`git add` those that belong to it and list the others in `.gitignore`",
        )?;
        let unusable = tracked.iter().filter(|p| archive::inside(p).is_err());
        none_of(
            unusable,
            "these names can't go into a release, which takes only Unicode text without control characters",
            "Rename them",
        )?;

        let mut tree = SourceTree {
            root: dir.to_owned(),
            dir: place,
            exclude,
            entries: BTreeMap::new(),
            dirs: BTreeSet::from([PathBuf::new()]),
        };
        let mut below = Below::open(dir)?;
        for path in tracked {
            // One that was deleted is left out.
            if let Some((entry, _)) = below.look(&path)? {
                tree.dirs
                    .extend(path.ancestors().skip(1).map(PathBuf::from));
                tree.entries.insert(path, entry);
            }
        }
        if tree.entries.is_empty() {
            let besides = match tree.exclude.0.is_empty() {
                true => "",
                false => " besides those that `exclude` leaves out",
            };
            return Err(Error::invalid(format!(
                "there is no source to publish, git tracks no file in {}{besides}",
                dir.display()
            )));
        }
        none_of(
            &tree.repositories(),
            "git would take these for repositories of their own, and whoever uses git in the unpacked source would run what their configuration says",
            "Take them out of git, list them under `exclude` in [source], or publish without source with --no-source",
        )?;
        tree.check_size(limits)?;
        let same = tree.same_on_a_mac();
        if !same.is_empty() {
            return Err(Error::invalid(format!(
                "these names differ only in a way that most Macs don't see, such as upper and lower case, so the source could not be unpacked there: {}. Rename one of each",
                some_of(&same)
            )));
        }
        let both = tree.entries.keys().filter(|path| left_out.has(path));
        none_of(
            both,
            "most Macs see no difference between these names and one that `exclude` leaves out, such as upper and lower case, so there it could not be said what was left out",
            "Rename them or leave them out too",
        )?;
        let above = tree.entries.keys().filter(|path| left_out.is_below(path));
        none_of(
            above,
            "`exclude` leaves out something below these names, but they are no directories, or most Macs see no difference between them and the directory",
            "Rename them or leave them out too",
        )?;
        let bad: Vec<_> = tree
            .entries
            .iter()
            .filter_map(|(path, entry)| match entry {
                Entry::File(_) => None,
                Entry::Link(target) => tree.check_link(path, target).err(),
            })
            .collect();
        match bad.is_empty() {
            true => Ok(tree),
            false => Err(Error::invalid(format!(
                "links in the source must lead to files in it: {}",
                some_of(&bad)
            ))),
        }
    }

    /// Where the source is in its repository. Nothing if that is the top.
    pub fn dir(&self) -> Option<&PlainPath> {
        self.dir.as_ref()
    }

    /// How many files and links there are.
    pub fn count(&self) -> usize {
        self.entries.len()
    }

    /// The bytes of all files, unpacked.
    pub fn bytes(&self) -> u64 {
        self.entries.values().map(Entry::bytes).sum()
    }

    /// Everything that will be in the archive, and whether it is a directory.
    fn paths(&self) -> impl Iterator<Item = (&Path, bool)> {
        let dirs = self.dirs.iter().map(|dir| (dir.as_path(), true));
        let dirs = dirs.filter(|(dir, _)| *dir != Path::new(""));
        dirs.chain(self.entries.keys().map(|path| (path.as_path(), false)))
    }

    fn repositories(&self) -> BTreeSet<PathBuf> {
        let mut repositories = Repositories::default();
        self.paths()
            .filter_map(|(path, is_dir)| repositories.found(path, is_dir))
            .collect()
    }

    /// Names in the same directory that are one name on a Mac.
    fn same_on_a_mac(&self) -> Vec<String> {
        let mut names: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (path, _) in self.paths() {
            let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
            let place = (path.parent(), as_a_mac_reads(name));
            names.entry(place).or_default().push(shown(path));
        }
        let same = names.into_values().filter(|paths| paths.len() > 1);
        same.map(|paths| paths.join(" and ")).collect()
    }

    fn check_size(&self, limits: &Limits) -> Result<()> {
        let (bytes, count) = (self.bytes(), self.count());
        let (what, largest) = if bytes > limits.bytes {
            let text = format!(
                "{} of files, and at most {} can go into a release",
                size_text(bytes),
                size_text(limits.bytes)
            );
            (text, self.largest(Entry::bytes, size_text))
        } else if count > limits.files {
            let files = |count| format!("{count} files");
            let text = format!(
                "{}, and at most {} can go into a release",
                files(count),
                limits.files
            );
            (text, self.largest(|_| 1, |count| format!("{count} files")))
        } else {
            return Ok(());
        };
        Err(Error::invalid(format!(
            "the source has {what}. The largest directories are {}. List what isn't needed under `exclude` in [source], or publish without source with --no-source",
            largest.join(", ")
        )))
    }

    /// The directories at the top that have most of it. Where nearly all of one is in a single
    /// directory below, that is named instead. `.` is what lies at the top itself.
    fn largest(&self, measure: fn(&Entry) -> u64, say: fn(u64) -> String) -> Vec<String> {
        let mut sizes: BTreeMap<&Path, u64> = BTreeMap::new();
        let mut at_top = 0;
        for (path, entry) in &self.entries {
            let dirs = path.ancestors().skip(1);
            for dir in dirs.filter(|dir| *dir != Path::new("")) {
                *sizes.entry(dir).or_default() += measure(entry);
            }
            if path.parent() == Some(Path::new("")) {
                at_top += measure(entry);
            }
        }
        let largest_in = |dir: &Path| {
            let inner = sizes.iter().filter(|(path, _)| path.parent() == Some(dir));
            let inner = inner.map(|(path, size)| (*path, *size));
            inner.max_by_key(|(_, size)| *size)
        };
        let is_at_top = |path: &Path| path.parent() == Some(Path::new(""));
        let mut largest: Vec<_> = sizes
            .iter()
            .filter(|(path, _)| is_at_top(path))
            .map(|(path, size)| (*path, *size))
            .chain((at_top > 0).then_some((Path::new("."), at_top)))
            .collect();
        largest.sort_by_key(|(_, size)| std::cmp::Reverse(*size));
        largest.truncate(5);
        for (dir, size) in &mut largest {
            while let Some((inner, most)) = largest_in(dir)
                && most.saturating_mul(10) >= size.saturating_mul(9)
            {
                (*dir, *size) = (inner, most);
            }
        }
        let named = largest.iter();
        named
            .map(|(dir, size)| format!("{} ({})", shown(dir), say(*size)))
            .collect()
    }

    /// Whether a link leads to something that is in the source too, by the names alone. It could
    /// lead to a file that is only here, because git ignores it.
    fn check_link(&self, link: &Path, target: &OsStr) -> std::result::Result<(), String> {
        let target = Path::new(target);
        let leads = |what: &str| format!("{} leads to {}, {what}", shown(link), shown(target));
        archive::check_link(link, target)
            .map_err(|_| leads("outside of the manifest's directory"))?;
        let missing = |at: &Path| match self.exclude.covering(at) {
            Some(_) => leads("which `exclude` leaves out"),
            None => leads("which is not among the files that git tracks"),
        };
        let from = link.parent().unwrap_or(Path::new(""));
        let at = self.follow(from, target).map_err(|astray| match astray {
            Astray::Missing(at) => missing(&at),
            Astray::Outside => leads("outside of the manifest's directory"),
            Astray::InACircle => leads("which leads around in a circle"),
        })?;
        // Only a directory can have this at its end, and `components` leaves it out.
        let bytes = target.as_os_str().as_bytes();
        let wants_dir = bytes.ends_with(b"/") || bytes.ends_with(b"/.");
        match wants_dir && !self.dirs.contains(&at) {
            true => Err(missing(&at)),
            false => Ok(()),
        }
    }

    /// Where a path leads, through all links, by what is in the source.
    fn follow(&self, from: &Path, target: &Path) -> std::result::Result<PathBuf, Astray> {
        let mut at = from.to_owned();
        let mut parts: Vec<Component<'_>> = target.components().rev().collect();
        let mut links = 0;
        while let Some(part) = parts.pop() {
            if !self.dirs.contains(&at) {
                return Err(Astray::Missing(at));
            }
            match part {
                Component::CurDir => {}
                Component::Normal(name) => {
                    at.push(name);
                    match self.entries.get(&at) {
                        Some(Entry::Link(next)) => {
                            links += 1;
                            // As many as every system follows.
                            if links > 32 {
                                return Err(Astray::InACircle);
                            }
                            at.pop();
                            parts.extend(Path::new(next).components().rev());
                        }
                        Some(Entry::File(_)) => {}
                        None if self.dirs.contains(&at) => {}
                        None => return Err(Astray::Missing(at)),
                    }
                }
                Component::ParentDir if at.pop() => {}
                _ => return Err(Astray::Outside),
            }
        }
        Ok(at)
    }

    /// Whether what a release says about building can start from this. A release can't be corrected
    /// later.
    pub(crate) fn check_programs(&self, says: &SourceBuild) -> Result<()> {
        for command in says.build.iter().chain(says.run.values()) {
            let program = command.program();
            if !command.is_file() && self.entries.contains_key(Path::new(program)) {
                return Err(Error::invalid(format!(
                    "`{}` in [source] is a file at the top of the source, but a program without a `/` is looked for in PATH. Start it through another one, such as [\"sh\", \"clock.sh\"] or [\"env\", \"./clock\"]",
                    program.escape_debug()
                )));
            }
        }
        for command in says.first_commands().filter(|command| command.is_file()) {
            let found = self.follow(Path::new(""), Path::new(command.program()));
            let found = found.ok().and_then(|at| self.entries.get(&at));
            let (what, way_out) = match found {
                Some(Entry::File(look)) if look.executable => continue,
                Some(_) => (
                    "isn't executable",
                    "`chmod +x` it, or start it through another program such as `sh`",
                ),
                None => (
                    "is no file in the source",
                    "`git add` it, or correct its path",
                ),
            };
            return Err(Error::invalid(format!(
                "[source] starts with the program `{}`, which {what}, so nobody could build this release. {way_out}",
                command.program().escape_debug()
            )));
        }
        Ok(())
    }

    /// Packs what was listed into the new file `to`. Fails if any of it has changed since.
    pub(crate) fn pack(&self, to: &Path) -> Result<Packed> {
        let mut packer = Packer::create(to)?;
        let mut below = Below::open(&self.root)?;
        // Paths are ordered part by part, so a directory comes right before what is in it, as when
        // a directory is packed.
        let dirs = self.dirs.iter().map(|dir| (dir, None));
        let entries = self.entries.iter().map(|(path, entry)| (path, Some(entry)));
        let all: BTreeMap<_, _> = dirs.chain(entries).collect();
        for (path, entry) in all {
            let full = self.root.join(path);
            let Some(entry) = entry else {
                if !path.as_os_str().is_empty() {
                    packer.dir(path).at(&full)?;
                }
                continue;
            };
            let changed = || archive::changed_meanwhile(&full);
            let (now, file) = below.look(path)?.ok_or_else(changed)?;
            if now != *entry {
                return Err(changed());
            }
            match (entry, file) {
                (Entry::Link(target), _) => packer.link_exactly(path, target).at(&full)?,
                (Entry::File(look), Some(file)) => {
                    let complete = packer.file(path, look.size, look.executable, &file);
                    if !complete.at(&full)? || Look::at(&file).at(&full)?.as_ref() != Some(look) {
                        return Err(changed());
                    }
                }
                (Entry::File(_), None) => return Err(changed()),
            }
        }
        packer.finish()
    }
}

impl Entry {
    fn bytes(&self) -> u64 {
        match self {
            Entry::File(look) => look.size,
            Entry::Link(_) => 0,
        }
    }
}

/// Reaches files below a directory part by part, and never through a link.
struct Below {
    root: PathBuf,
    top: OwnedFd,
    /// The directory that was used last. The next file is often in it too.
    last: Option<(PathBuf, OwnedFd)>,
}

impl Below {
    fn open(root: &Path) -> Result<Self> {
        let top = File::open(root).at(root)?.into();
        let root = root.to_owned();
        Ok(Below {
            root,
            top,
            last: None,
        })
    }

    fn dir(&mut self, dir: &Path) -> rustix::io::Result<BorrowedFd<'_>> {
        if self.last.as_ref().is_none_or(|(last, _)| last != dir) {
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let mut at = self.top.try_clone().map_err(|_| Errno::MFILE)?;
            for part in dir {
                at = openat(&at, part, flags, Mode::empty())?;
            }
            self.last = Some((dir.to_owned(), at));
        }
        let last = self.last.as_ref().map(|(_, fd)| fd.as_fd());
        Ok(last.unwrap_or(self.top.as_fd()))
    }

    /// What is at a path now, with the open file if it is one. Nothing if nothing is there.
    fn look(&mut self, path: &Path) -> Result<Option<(Entry, Option<File>)>> {
        let full = self.root.join(path);
        let failed = |e: Errno| Err::<(), _>(io::Error::from(e)).at(&full).unwrap_err();
        let name = path.file_name().unwrap_or_default();
        let dir = match self.dir(path.parent().unwrap_or(Path::new(""))) {
            Ok(dir) => dir,
            Err(Errno::NOENT) => return Ok(None),
            Err(Errno::NOTDIR | Errno::LOOP) => {
                return Err(Error::invalid(format!(
                    "git tracks {}, but a directory on the way there is a link or a file now. `git add` or restore it",
                    shown(path)
                )));
            }
            Err(e) => return Err(failed(e)),
        };
        let kind = match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => FileType::from_raw_mode(stat.st_mode),
            Err(Errno::NOENT) => return Ok(None),
            Err(e) => return Err(failed(e)),
        };
        match kind {
            FileType::Symlink => {
                let target = readlinkat(dir, name, Vec::new()).map_err(failed)?;
                let target = OsString::from_vec(target.into_bytes());
                Ok(Some((Entry::Link(target), None)))
            }
            FileType::RegularFile => {
                // It could be a link or a pipe by now, and opening one must neither follow nor wait.
                let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
                let file = match openat(dir, name, flags, Mode::empty()) {
                    Ok(file) => File::from(file),
                    Err(Errno::LOOP) => return Err(archive::changed_meanwhile(&full)),
                    Err(e) => return Err(failed(e)),
                };
                let look = Look::at(&file).at(&full)?;
                let look = look.ok_or_else(|| archive::changed_meanwhile(&full))?;
                Ok(Some((Entry::File(look), Some(file))))
            }
            FileType::Directory => Err(Error::invalid(format!(
                "git tracks {} as a file, and it is a directory now. `git add` or restore it",
                shown(path)
            ))),
            _ => Err(archive::no_plain_file(&full)),
        }
    }
}

/// A name as the usual disk of a Mac compares it. APFS decomposes it (NFD) and folds its case, both
/// for all of Unicode. Mac OS Extended leaves out some code points too. The standard library has no
/// case folding. Going down, up and down again gives the same for whatever folding takes for equal,
/// `ß` and `ss` too, and also for a few more, such as `ı` and `i`.
pub(crate) fn as_a_mac_reads(name: &str) -> String {
    let nfd = DecomposingNormalizerBorrowed::new_nfd();
    let name: String = name
        .chars()
        .filter(|c| !archive::is_ignored_by_hfs(*c))
        .collect();
    let folded: String = nfd
        .normalize(&name)
        .chars()
        .flat_map(char::to_lowercase)
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect();
    nfd.normalize(&folded).into_owned()
}

fn place_in_repository(place: &Path) -> Result<PlainPath> {
    let place = place.to_str().and_then(|place| place.parse().ok());
    place.ok_or_else(|| {
        Error::invalid(
            "the name of the manifest's directory in its repository can't go into a release: it is too long, no Unicode text, or has characters that change how text is shown. Rename it, or publish without source with --no-source",
        )
    })
}

fn none_of<'a>(
    paths: impl IntoIterator<Item = &'a PathBuf>,
    what: &str,
    advice: &str,
) -> Result<()> {
    let names: Vec<_> = paths.into_iter().map(|path| shown(path)).collect();
    match names.is_empty() {
        true => Ok(()),
        false => Err(Error::invalid(format!(
            "{what}: {}. {advice}",
            some_of(&names)
        ))),
    }
}

fn some_of(names: &[String]) -> String {
    let more = match names.len().saturating_sub(MOST_NAMED) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    let first = &names[..names.len().min(MOST_NAMED)];
    format!("{}{more}", first.join(", "))
}
