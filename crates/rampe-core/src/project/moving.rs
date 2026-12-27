//! Changing the files of a worktree as a whole, from one commit to another.
//!
//! Git does it. Rampe writes down before that what it is about to do, and believes neither that
//! note nor how git says it ended: on a full disk git ends well with files that are cut off. So
//! Rampe looks at every file that differs between the two commits. If each is one of the two
//! versions, it can go on or leave it, whoever was interrupted. If one is something else, it can be
//! somebody's work, and only a person knows. Then nothing is changed and the file is named.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, Metadata};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::error::{At, Error, Kind, Result};
use crate::files as disk;
use crate::worktree::as_a_mac_reads;

use super::git::{Answer, Call, Patience, text};
use super::names::Side;
use super::tree::{ChangeKind, Moving, State, Tree, check_place, shown, some_of, state};
use super::{gone, there};

/// Files that git gets in one command.
const AT_ONCE: usize = 200;

/// What git knows about a file: `100644`, `100755` or `120000`, and the name of what is in it.
type Content = (String, String);

/// A file that the two commits don't have in the same way.
struct Differing {
    name: Vec<u8>,
    before: Option<Content>,
    after: Option<Content>,
    /// Another name goes that is the same file on this disk, because it can't tell upper from
    /// lower case. So what is there can still have that name.
    renamed: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Version {
    Before,
    After,
    /// Both commits have it, and it isn't there or is empty. Git removes a file before it writes
    /// the next version. Nobody's work is in it.
    Missing,
    Other,
}

impl Tree<'_> {
    /// Makes the worktree what `to` says, on the side branch with that number. Whoever calls this
    /// has seen that it has no changes. Git leaves everything as it is if a file is in the way that
    /// it doesn't know, also an ignored one.
    pub fn go(&mut self, to: Moving, patience: Patience<'_>) -> Result<()> {
        let side = Side::new(&self.record.branch, to.number).name();
        // A new name must not be one that is there.
        let create = if to.again { "-b" } else { "-B" };
        let target = to.to.clone();
        self.record.moving = Some(to);
        self.save()?;
        let args = ["checkout", "--quiet", "--no-track", "--no-overwrite-ignore"];
        let args = args.into_iter().chain([create, &side, &target, "--"]);
        let done = self.call(patience).run(args)?;
        self.look_again(&done, patience)
    }

    /// Sees what git has come to that was to change the files. If all of it is there, that is so
    /// whatever git said, and if nothing is, git has refused.
    pub fn look_again(&mut self, done: &Answer, patience: Patience<'_>) -> Result<()> {
        let still = AtomicBool::new(false);
        let patience = Patience {
            stop: &still,
            ..patience
        };
        let state = state(&self.call(patience))?;
        if done.is_success() && self.is_there(&state) {
            return self.arrived();
        }
        let failed = done.error(Kind::Busy, "change the files");
        match self.go_on(done.code() == Some(1), patience) {
            Ok(true) => Ok(()),
            Ok(false) => Err(failed),
            Err(e) if done.has_words() => Err(Error::new(e.kind, format!("{failed}\n{e}"))),
            Err(e) => Err(e),
        }
    }

    /// Whether the worktree is what the note says, with nothing changed in it.
    fn is_there(&self, state: &State) -> bool {
        let is_there = |moving: &Moving| {
            let side = Side::new(&self.record.branch, moving.number).name();
            state.commit.as_ref() == Some(&moving.to) && state.head == Some(side)
        };
        self.record.moving.as_ref().is_some_and(is_there)
            && state.changed.is_empty()
            && state.nested.is_empty()
            && state.unmerged.is_empty()
    }

    fn arrived(&mut self) -> Result<()> {
        if let Some(moving) = self.record.moving.take() {
            self.record.number = moving.number;
            self.got(moving.base);
        }
        self.save()
    }

    /// Notes that the worktree has this commit of the branch.
    fn got(&mut self, base: String) {
        self.record.bases.retain(|known| *known != base);
        self.record.bases.push(base);
    }

    /// Goes on where somebody was interrupted.
    pub fn settle(&mut self, patience: Patience<'_>) -> Result<()> {
        if let Some(placing) = self.record.placing.take() {
            self.settle_file(placing)?;
            self.save()?;
        }
        if check_place(self.dir(), &self.repository).is_err() {
            // There are no files that could be somebody's. Opening makes it anew.
            return Ok(());
        }
        if self.record.closing {
            self.bring_back(patience)?;
        }
        self.go_on(false, patience).map(|_| ())
    }

    /// Everything in it was sent when closing it began. Since then somebody can have worked in it,
    /// so what went comes back, and whoever wants to close it looks at all of it again.
    fn bring_back(&mut self, patience: Patience<'_>) -> Result<()> {
        let state = state(&self.call(patience))?;
        let is_gone = |path: &Path| fs::symlink_metadata(self.dir().join(path)).is_err();
        let went = state.changed.iter();
        let went = went.filter(|(path, kind)| *kind == ChangeKind::Removed && is_gone(path));
        let went: Vec<&[u8]> = went.map(|(path, _)| path.as_os_str().as_bytes()).collect();
        self.write("HEAD", &went, patience)?;
        self.record.closing = false;
        self.save()
    }

    /// Finishes what the note says, or drops it if nothing was changed yet or somebody has gone on
    /// with git. Says whether the worktree is where it was going. `refused` is that git has just
    /// said no: then what is neither version is what it didn't want to write over.
    fn go_on(&mut self, refused: bool, patience: Patience<'_>) -> Result<bool> {
        let Some(moving) = self.record.moving.clone() else {
            return Ok(true);
        };
        let state = state(&self.call(patience))?;
        let side = Side::new(&self.record.branch, moving.number);
        let here = state.head.as_deref();
        let here = here.and_then(|head| Side::parse(head, &self.record.branch));
        let refs = self.projects.refs(&self.project.name, patience)?;
        let tip = refs.local.get(&side.name());
        let head = state.commit.as_ref();
        let has_arrived = head == Some(&moving.to) && here.as_ref() == Some(&side);
        let is_before = head.is_some()
            && head == moving.from.as_ref()
            && here.is_some()
            && (tip.is_none() || tip == head || tip == Some(&moving.to));
        if !has_arrived && !is_before {
            // Somebody has committed or switched since, and that stays.
            let known = |kind: &ChangeKind| *kind != ChangeKind::Added;
            let changed = state.changed.iter().filter(|(_, kind)| known(kind));
            let changed = changed.map(|(path, _)| path).chain(&state.unmerged);
            let changed: Vec<_> = changed.map(|path| shown(path)).collect();
            if !changed.is_empty() {
                return Err(Error::busy(format!(
                    "getting the files of `{}` was interrupted, and somebody has used git in {} since. Rampe can't tell whose changes these are: {}. Commit them with git if they are yours, or take them back with `git restore`",
                    self.record.branch,
                    self.dir().display(),
                    some_of(changed)
                )));
            }
            if let Some(here) = here {
                self.record.number = here.number();
            }
            return self.drop_note(moving, head, patience).map(|()| false);
        }
        let mut files = self.differing(&moving, patience)?;
        let versions = self.versions(&files, &moving, patience)?;
        let has = |wanted: Version| versions.contains(&wanted);
        // An empty file can also be what git didn't want to write over.
        let has_missing = !refused && has(Version::Missing);
        let has_begun = has_arrived || has(Version::After) || has_missing;
        if !has_begun && (refused || !has(Version::Other)) {
            return self.drop_note(moving, head, patience).map(|()| false);
        }
        self.refuse_others(&files, &versions)?;
        self.finish_files(&mut files, &versions, &moving.to, patience)?;
        let versions = self.versions(&files, &moving, patience)?;
        self.refuse_others(&files, &versions)?;
        if let Some(at) = versions.iter().position(|one| *one != Version::After) {
            return Err(Error::new(
                Kind::Io,
                format!("{} could not be changed", files[at].shown()),
            ));
        }
        let reference = side.reference();
        // Only from where it was when Rampe looked. Without a name that means nowhere.
        let was = tip.map_or("", String::as_str);
        let call = self.call(patience);
        for args in [
            &["update-ref", &reference, &moving.to, was][..],
            &["symbolic-ref", "HEAD", &reference],
            // Only what git knows about the files. It is quiet about those that differ.
            &["reset", "--quiet", "--mixed"],
        ] {
            call.run(args)?
                .or(Kind::Io, "go on where it was interrupted")?;
        }
        self.arrived().map(|()| true)
    }

    fn drop_note(
        &mut self,
        moving: Moving,
        head: Option<&String>,
        patience: Patience<'_>,
    ) -> Result<()> {
        self.record.moving = None;
        if let Some(head) = head
            && self.is_ancestor(&moving.base, head, patience)?
        {
            self.got(moving.base);
        }
        self.save()
    }

    fn refuse_others(&self, files: &[Differing], versions: &[Version]) -> Result<()> {
        let others = files.iter().zip(versions);
        let others = others.filter(|(_, version)| **version == Version::Other);
        let others: Vec<_> = others.map(|(file, _)| file.shown()).collect();
        if others.is_empty() {
            return Ok(());
        }
        Err(Error::busy(format!(
            "getting the files of `{}` was interrupted in {}, and what is there now is neither the version before nor the one after: {}. Move it somewhere else if there is work of yours in it, and delete it if not. The next command then goes on",
            self.record.branch,
            self.dir().display(),
            some_of(others)
        )))
    }

    fn differing(&self, moving: &Moving, patience: Patience<'_>) -> Result<Vec<Differing>> {
        let call = self.call(patience);
        let empty;
        let from = match &moving.from {
            Some(from) => from,
            None => {
                // The name of the empty tree depends on the kind of repository.
                let answer = call.ask(["hash-object", "-t", "tree", "--stdin"], Vec::new())?;
                empty = text(&answer.or(Kind::Io, "compare two commits")?);
                &empty
            }
        };
        let args = ["diff-tree", "-r", "-z", "--no-renames", "--raw"];
        let args = args.into_iter().chain(["--no-abbrev", from, &moving.to]);
        let out = call.run(args)?.or(Kind::Io, "compare two commits")?;
        let parts: Vec<&[u8]> = out.split(|b| *b == 0).collect();
        let mut files = Vec::new();
        for &[about, name] in parts.as_chunks::<2>().0 {
            // `:<mode> <mode> <hash> <hash> <letter>`
            let about = String::from_utf8_lossy(about);
            let about: Vec<_> = about.trim_start_matches(':').split(' ').collect();
            let [mode, new_mode, hash, new_hash, _] = about[..] else {
                return Err(Error::new(
                    Kind::Io,
                    "git compares in a way that this Rampe doesn't know",
                ));
            };
            // Submodules are left alone.
            let content = |mode: &str, hash: &str| {
                let is_file = !matches!(mode, "000000" | "160000");
                is_file.then(|| (mode.to_owned(), hash.to_owned()))
            };
            let (before, after) = (content(mode, hash), content(new_mode, new_hash));
            if before.is_some() || after.is_some() {
                files.push(Differing {
                    name: name.to_owned(),
                    before,
                    after,
                    renamed: false,
                });
            }
        }
        self.join_names(&mut files);
        Ok(files)
    }

    /// `Look.txt` that goes and `look.txt` that comes are one file for the usual disk of a Mac.
    /// Taken for two, one would be removed after the other was written.
    fn join_names(&self, files: &mut Vec<Differing>) {
        let folded = |file: &Differing| as_a_mac_reads(&String::from_utf8_lossy(&file.name));
        let going = files.iter().enumerate();
        let going = going.filter(|(_, file)| file.after.is_none() && file.before.is_some());
        let going: BTreeMap<String, usize> = going.map(|(at, file)| (folded(file), at)).collect();
        let mut joined = Vec::new();
        for at in 0..files.len() {
            if files[at].before.is_some() || files[at].after.is_none() {
                continue;
            }
            let Some(&other) = going.get(&folded(&files[at])) else {
                continue;
            };
            let which = |name: &[u8]| {
                let meta = self.meta_of(name)?;
                Some((meta.dev(), meta.ino()))
            };
            let one = which(&files[at].name);
            if one.is_some() && one == which(&files[other].name) {
                files[at].before = files[other].before.clone();
                files[at].renamed = true;
                joined.push(other);
            }
        }
        let mut at = 0;
        files.retain(|_| {
            at += 1;
            !joined.contains(&(at - 1))
        });
    }

    fn path(&self, name: &[u8]) -> PathBuf {
        self.dir().join(OsStr::from_bytes(name))
    }

    /// What is there under a name that git has, if no link leads to it.
    fn meta_of(&self, name: &[u8]) -> Option<Metadata> {
        let path = self.path(name);
        let above = path.ancestors().skip(1);
        for dir in above.take_while(|dir| *dir != self.dir()) {
            if !fs::symlink_metadata(dir).ok()?.is_dir() {
                return None;
            }
        }
        fs::symlink_metadata(path).ok()
    }

    /// Which version each of these files is now.
    fn versions(
        &self,
        files: &[Differing],
        moving: &Moving,
        patience: Patience<'_>,
    ) -> Result<Vec<Version>> {
        let call = self.call(patience);
        let found: Vec<_> = files.iter().map(|file| self.meta_of(&file.name)).collect();
        let mut hashes = BTreeMap::new();
        let plain = files.iter().zip(&found);
        let plain: Vec<&[u8]> = plain
            .filter(|(_, meta)| meta.as_ref().is_some_and(Metadata::is_file))
            .map(|(file, _)| file.name.as_slice())
            .collect();
        for names in plain.chunks(AT_ONCE) {
            let args = ["hash-object", "--"].map(OsStr::new).into_iter();
            let answer = call.run(args.chain(names.iter().map(|name| OsStr::from_bytes(name))))?;
            let out = text(&answer.or(Kind::Io, "read the files")?);
            hashes.extend(names.iter().copied().zip(out.lines().map(str::to_owned)));
        }
        let mut versions = Vec::new();
        for (file, meta) in files.iter().zip(&found) {
            let now = match meta {
                Some(meta) if meta.is_symlink() => {
                    let path = self.path(&file.name);
                    let target = fs::read_link(&path).at(&path)?;
                    let target = target.as_os_str().as_bytes().to_vec();
                    let answer = call.ask(["hash-object", "--stdin"], target)?;
                    let hash = text(&answer.or(Kind::Io, "read a link")?);
                    Some(("120000".to_owned(), hash))
                }
                Some(meta) if meta.is_file() => {
                    let is_program = meta.permissions().mode() & 0o100 != 0;
                    let mode = if is_program { "100755" } else { "100644" };
                    let hash = hashes.remove(file.name.as_slice()).unwrap_or_default();
                    Some((mode.to_owned(), hash))
                }
                // If a file was there or comes there, a directory is what is in the way.
                Some(_) if file.after.is_some() => {
                    versions.push(Version::Other);
                    continue;
                }
                _ => None,
            };
            let is_empty = meta.as_ref().is_none_or(|m| m.is_file() && m.len() == 0);
            versions.push(if now == file.after && !file.renamed {
                Version::After
            } else if now == file.before {
                Version::Before
            } else if now == file.after {
                // Only its name is still the other one.
                Version::Missing
            } else if is_empty && file.after.is_some() {
                Version::Missing
            } else if self.is_written(&call, file, &moving.to, &file.after)? {
                Version::After
            } else if let Some(from) = &moving.from
                && self.is_written(&call, file, from, &file.before)?
            {
                Version::Before
            } else {
                Version::Other
            });
        }
        Ok(versions)
    }

    /// Whether a file is byte for byte what git writes for it. Some would be another one if
    /// somebody committed them, such as one with line ends that git would change.
    fn is_written(
        &self,
        call: &Call<'_>,
        file: &Differing,
        commit: &str,
        content: &Option<Content>,
    ) -> Result<bool> {
        let path = self.path(&file.name);
        let is_file = self.meta_of(&file.name).is_some_and(|meta| meta.is_file());
        if !is_file || content.as_ref().is_none_or(|(mode, _)| mode == "120000") {
            return Ok(false);
        }
        let object = [commit.as_bytes(), b":", &file.name].concat();
        let args = ["cat-file", "--filters"].map(OsStr::new);
        let answer = call.run(args.into_iter().chain([OsStr::from_bytes(&object)]))?;
        Ok(answer.is_success() && answer.out == fs::read(&path).at(&path)?)
    }

    /// Does what git didn't get to. Each file is one that git can write again.
    fn finish_files(
        &self,
        files: &mut [Differing],
        versions: &[Version],
        to: &str,
        patience: Patience<'_>,
    ) -> Result<()> {
        let left = files.iter_mut().zip(versions);
        let left = left.filter(|(_, version)| **version != Version::After);
        let mut write = Vec::new();
        for (file, _) in left {
            let path = self.path(&file.name);
            // Git writes it anew, under the new name.
            file.renamed = false;
            if file.after.is_some() {
                write.push(file.name.as_slice());
            } else if self.meta_of(&file.name).is_some() {
                gone(fs::remove_file(&path), &path)?;
                let above = path.ancestors().skip(1);
                for dir in above.take_while(|dir| *dir != self.dir()) {
                    if fs::remove_dir(dir).is_err() {
                        break;
                    }
                }
            }
        }
        self.write(to, &write, patience)
    }

    /// Writes files as they are in a commit, whatever is there.
    fn write(&self, commit: &str, names: &[&[u8]], patience: Patience<'_>) -> Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        let list = self.home.join("list");
        disk::write_synced(&list, &names.join(&b"\0"[..]))?;
        let mut from_file = OsString::from("--pathspec-from-file=");
        from_file.push(&list);
        let source = format!("--source={commit}");
        let args = ["restore", "--staged", "--worktree", &source];
        let args = args.into_iter().chain(["--pathspec-file-nul"]);
        let args = args.map(OsStr::new).chain([from_file.as_os_str()]);
        let done = self.call(patience).run(args)?;
        let there = there(fs::remove_file(&list)).at(&list);
        done.or(Kind::Io, "write the files")?;
        there.map(|_| ())
    }
}

impl Differing {
    fn shown(&self) -> String {
        shown(Path::new(OsStr::from_bytes(&self.name)))
    }
}
