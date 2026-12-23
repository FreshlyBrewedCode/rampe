//! What was built on this computer from the source of a release.
//!
//! It is in `made-here/<id>/tree`, where the source was unpacked and built. The id says for which
//! app of which source that was, so nothing is started for another one. `made.json` beside it
//! appears when that has succeeded. The files in `tree` are what programs of the release made, so
//! nothing in there decides anything, and what is started from it is looked at right before that.
//!
//! A directory without `made.json` is being worked on, and then somebody holds its `lock`, or it
//! is garbage. Whoever looks at a lock or changes something here holds the lock of the store.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, TryLockError};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::building::Trust;
use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::linked::gone;
use crate::login::SearchPath;
use crate::model::{BlobId, BuildCommand, Id, ReleaseRecord, SourceBuild, Target};
use crate::release::Release;
use crate::source::TrustedSource;
use crate::store::{Lease, ReleaseRef, Store, StoreLock, Workspace, source_of};

pub(crate) const MADE_HERE: &str = "made-here";
const TREE: &str = "tree";
const MADE: &str = "made.json";

/// In front of what an id is made of, so that it can't be the hash of a payload too.
const CONTEXT: &[u8] = b"rampe made here v1\0";

/// `made.json`.
#[derive(Serialize, Deserialize)]
struct MadeFile {
    id: BlobId,
    at: Timestamp,
    /// The run that has the log of it. None if there was nothing to do but unpack it.
    run: Option<Id>,
}

/// Held for as long as something here is built, or runs. Several can run at once.
struct MadeLock(File);

// For the same reason as that of the store lock.
impl Drop for MadeLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Something that was built on this computer, from the verified source of a verified release, by
/// somebody who was allowed to. No signature says anything about its files. That is why it can't
/// become a [`Build`](crate::store::Build), and only
/// [`start_local`](crate::run::start_local) starts it, which asks for the permission again.
///
/// While it exists, nothing removes it or builds it again.
pub struct LocalBuild {
    release: Release,
    target: Target,
    trust: Trust,
    id: BlobId,
    tree: PathBuf,
    path: Option<SearchPath>,
    _lease: Lease,
    _lock: MadeLock,
}

impl LocalBuild {
    pub fn release(&self) -> &Release {
        &self.release
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn dir(&self) -> &Path {
        &self.tree
    }

    /// Starts it with this `PATH` instead of the one that this process has.
    pub fn looking_in(self, path: SearchPath) -> Self {
        let path = Some(path);
        LocalBuild { path, ..self }
    }

    pub(crate) fn path(&self) -> Option<&SearchPath> {
        self.path.as_ref()
    }

    pub(crate) fn trust(&self) -> &Trust {
        &self.trust
    }

    pub(crate) fn id(&self) -> &BlobId {
        &self.id
    }
}

/// The source of a release, checked and unpacked where it is going to be built. If it doesn't get
/// that far, the next one who looks finds garbage.
pub struct Making {
    release: Release,
    target: Target,
    trust: Trust,
    id: BlobId,
    dir: PathBuf,
    path: Option<SearchPath>,
    _lease: Lease,
    _lock: MadeLock,
}

impl Making {
    pub fn release(&self) -> &Release {
        &self.release
    }

    /// Builds it with this `PATH` instead of the one that this process has.
    pub fn looking_in(self, path: SearchPath) -> Self {
        let path = Some(path);
        Making { path, ..self }
    }

    pub(crate) fn path(&self) -> Option<&SearchPath> {
        self.path.as_ref()
    }

    pub(crate) fn target(&self) -> &Target {
        &self.target
    }

    pub(crate) fn trust(&self) -> &Trust {
        &self.trust
    }

    pub(crate) fn id(&self) -> &BlobId {
        &self.id
    }

    pub(crate) fn tree(&self) -> PathBuf {
        self.dir.join(TREE)
    }

    /// Notes that it is finished. What was built can have done anything with the directory.
    pub(crate) fn finish(self, store: &Store, run: Option<&Id>) -> Result<()> {
        let noted = self.note(store, run);
        if noted.is_err() {
            let _ = self.discard(store);
        }
        noted
    }

    fn note(&self, store: &Store, run: Option<&Id>) -> Result<()> {
        let lock = store.lock()?;
        if !is_dir(&self.dir) || !is_dir(&self.tree()) {
            return Err(Error::new(
                Kind::BuildFailed,
                format!(
                    "building {} has succeeded, but the directory that it was in is gone. So there is nothing to start",
                    ReleaseRef::from(&self.release)
                ),
            ));
        }
        let file = MadeFile {
            id: self.id.clone(),
            at: files::now(),
            run: run.cloned(),
        };
        let bytes = serde_json::to_vec(&file)
            .map_err(|e| Error::new(Kind::Io, format!("can't write {MADE}: {e}")))?;
        store.replace(&lock, &self.dir.join(MADE), &bytes)
    }

    /// Removes it with all that was made so far. For whoever doesn't want it any more before it is
    /// built. After that, the build does it.
    pub fn discard(self, store: &Store) -> Result<()> {
        let workspace = {
            let lock = store.lock()?;
            let workspace = store.workspace(&lock)?;
            workspace.discard(&self.dir)?;
            workspace
        };
        // That can be a lot, and nobody else has to wait for it.
        drop(workspace);
        Ok(())
    }
}

/// A directory itself, and no link to one.
fn is_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// Where what this platform makes of a release goes. `None` if it isn't built here.
///
/// It is the same for releases of one app from one `place` with the same source, commit and words
/// about building it, and those are all that a build gets to know. A program that writes into its
/// own directory changes it for all of them, so nothing that another permission is for may share
/// it: neither another app nor another source, also if every byte of their source is the same.
fn made_id(place: &str, record: &ReleaseRecord, target: &Target) -> Option<BlobId> {
    let says = record.buildable(target)?;
    let source = &record.source()?.sha256;
    let parts = (
        place,
        &record.app.id,
        &record.commit,
        source,
        says,
        target.as_str(),
    );
    let mut hash = Sha256::new();
    hash.update(CONTEXT);
    hash.update(serde_json::to_vec(&parts).ok()?);
    hex::encode(hash.finalize()).parse().ok()
}

/// The file to start for a command in `tree`, which has no links in its own path. Asked right
/// before that, because programs of the release have made what is there.
pub(crate) fn program(
    tree: &Path,
    command: &BuildCommand,
    path: Option<&SearchPath>,
) -> Result<PathBuf> {
    match path {
        Some(path) => find_program(tree, command, Some(path.dirs())),
        None => find_program(tree, command, std::env::var_os("PATH").as_deref()),
    }
}

fn find_program(tree: &Path, command: &BuildCommand, path: Option<&OsStr>) -> Result<PathBuf> {
    let name = command.program();
    let shown = name.escape_debug();
    if !command.is_file() {
        // The system would also look in the working directory for an empty part or `.`, and there
        // is what the release brought.
        let dirs = path.into_iter().flat_map(std::env::split_paths);
        let mut found = dirs.filter(|dir| dir.is_absolute()).map(|d| d.join(name));
        return found
            .find(|file| {
                fs::metadata(file).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
            .ok_or_else(|| {
                Error::unavailable(format!(
                    "there is no program `{shown}` in the PATH of this computer"
                ))
            });
    }
    let file = tree.join(name);
    let bad = |what: &str| {
        Err(Error::unavailable(format!(
            "`{shown}` {what}, so it can't be started from what was built here"
        )))
    };
    let Ok(real) = fs::canonicalize(&file) else {
        return bad("isn't there");
    };
    if !real.starts_with(tree) {
        return bad("is a link to somewhere else");
    }
    let meta = fs::metadata(&real).at(&real)?;
    let mode = meta.permissions().mode();
    if !meta.is_file() {
        return bad("is no file");
    }
    if mode & 0o6000 != 0 {
        return bad("would run with the rights of its owner or group");
    }
    if mode & 0o111 == 0 {
        return bad("is not executable");
    }
    Ok(file)
}

/// For `GIT_CEILING_DIRECTORIES`: git stops looking for a repository when it gets to the directory
/// around `tree`, and goes on heeding what was there before. Nothing if that can't be said, because
/// the path has a colon in it.
pub(crate) fn ceiling(tree: &Path) -> Option<OsString> {
    let before = std::env::var_os("GIT_CEILING_DIRECTORIES").filter(|dirs| !dirs.is_empty());
    let mut all = std::env::join_paths([tree.parent()?]).ok()?;
    if let Some(before) = before {
        all.push(":");
        all.push(before);
    }
    Some(all)
}

impl Store {
    /// Where what is built here of a release from `source` goes, as the source is now. `None` if it
    /// isn't built here.
    pub(crate) fn made_id(
        &self,
        source: &Id,
        record: &ReleaseRecord,
        target: &Target,
    ) -> Option<BlobId> {
        // Most releases are not, and then there is nothing to read.
        record.buildable(target)?;
        made_id(&self.place_of(source).ok()?, record, target)
    }

    /// The same for somebody who is about to build it or start it. Fails if it isn't the one that
    /// they were `given` before.
    pub(crate) fn check_made_id(
        &self,
        _lock: &StoreLock,
        release: &Release,
        target: &Target,
        given: Option<&BlobId>,
    ) -> Result<BlobId> {
        let id = self.made_id(release.source(), release.record(), target);
        match id {
            Some(id) if given.is_none_or(|given| *given == id) => Ok(id),
            Some(_) => Err(gone(release.source())),
            None => Err(self.no_build(release, target)),
        }
    }

    pub(crate) fn made_path(&self, id: &BlobId) -> PathBuf {
        self.root().join(MADE_HERE).join(id.as_str())
    }

    /// Whether something was built here completely. Says nothing about who may start it.
    pub(crate) fn is_made(&self, id: &BlobId) -> bool {
        let dir = self.made_path(id);
        let file = dir.join(MADE);
        let is_file = |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file());
        let says = || -> Option<MadeFile> {
            let bytes = files::read_small(&file, 4096).ok()?;
            serde_json::from_slice(&bytes).ok()
        };
        is_dir(&dir)
            && is_dir(&dir.join(TREE))
            && is_file(&file)
            && says().is_some_and(|made| made.id == *id)
    }

    /// Whether somebody builds it or runs it now. Also if the Rampe that started that was killed:
    /// then nobody holds the lock any more, and the program goes on in there.
    pub(crate) fn is_made_in_use(&self, _lock: &StoreLock, id: &BlobId) -> Result<bool> {
        let path = self.made_path(id).join("lock");
        if let Ok(file) = File::open(&path) {
            match file.try_lock() {
                Ok(()) => file.unlock().at(&path)?,
                Err(TryLockError::WouldBlock) => return Ok(true),
                Err(TryLockError::Error(e)) => return Err(e).at(&path),
            }
        }
        let live = self.live_made()?;
        Ok(live.contains(&Some(id.clone())) || live.contains(&None))
    }

    /// What is here of the source of a release, built or not.
    pub(crate) fn made_ids(&self) -> Result<BTreeSet<BlobId>> {
        let names = files::names(&self.root().join(MADE_HERE))?;
        Ok(names.iter().filter_map(|name| name.parse().ok()).collect())
    }

    /// What belongs to no release. Nothing if a release or its source can't be read, because it may
    /// be of that.
    pub(crate) fn stray_made(&self) -> Result<BTreeSet<BlobId>> {
        let target = Target::current();
        let mut strays = self.made_ids()?;
        if strays.is_empty() {
            return Ok(strays);
        }
        for release in self.release_refs()? {
            let Ok(record) = self.unchecked_record(&release) else {
                return Ok(BTreeSet::new());
            };
            if record.buildable(&target).is_none() {
                continue;
            }
            match self.place_of(&release.source) {
                Ok(place) => {
                    let id = made_id(&place, &record, &target);
                    strays.retain(|stray| Some(stray) != id.as_ref());
                }
                Err(e) if e.kind == Kind::NotFound => {}
                Err(_) => return Ok(BTreeSet::new()),
            }
        }
        Ok(strays)
    }

    /// Removes [these](Store::stray_made), after a source has gone.
    pub(crate) fn discard_strays(&self, lock: &StoreLock) -> Result<()> {
        let workspace = self.workspace(lock)?;
        for id in &self.stray_made()? {
            if !self.is_made_in_use(lock, id)? {
                workspace.discard(&self.made_path(id))?;
            }
        }
        Ok(())
    }

    /// Removes what was never finished and nobody is at any more.
    pub(crate) fn sweep_made(&self, lock: &StoreLock, workspace: &Workspace) -> Result<()> {
        for id in self.made_ids()? {
            if !self.is_made(&id) && !self.is_made_in_use(lock, &id)? {
                workspace.discard(&self.made_path(&id))?;
            }
        }
        Ok(())
    }

    /// How to build a release here, or why that isn't possible. One with a build for this platform
    /// is never built here, so that there is only one answer to what starting it means.
    fn how_to_build<'a>(&self, release: &'a Release, target: &Target) -> Result<&'a SourceBuild> {
        let record = release.record();
        let current = Target::current();
        if *target != current {
            let message = format!("this is {current}, nothing is built here for {target}");
            return Err(Error::unavailable(message));
        }
        if record.build(target).is_some() {
            return Err(Error::unavailable(format!(
                "{} has a build for {target}, so it isn't built here. `rampe run --fetch` gets that and starts it",
                ReleaseRef::from(release)
            )));
        }
        // The same words as for somebody who wants to start it.
        let says = record.buildable(target);
        says.ok_or_else(|| self.no_build(release, target))
    }

    /// Fails if this release can't be built here or nobody has allowed it. For whoever would have
    /// to download the source first. [`start_making`](Store::start_making) asks again. Returns
    /// whether it was built already.
    pub fn check_making(
        &self,
        source: &TrustedSource,
        release: &Release,
        target: &Target,
    ) -> Result<bool> {
        self.how_to_build(release, target)?;
        let trust = Trust::of(source, release)?;
        let lock = self.lock()?;
        self.check_building(&lock, &trust)?;
        Ok(self.is_made(&self.check_made_id(&lock, release, target, None)?))
    }

    /// Checks the source of a release and unpacks it to where it is going to be built, if building
    /// is allowed. The source has to be here. Runs nothing, that is what
    /// [`run::build`](crate::run::build) does.
    ///
    /// Nothing if it was built already, unless it should be done `again`. Then what is there goes
    /// first. Goes on for as long as `go_on` says so.
    pub fn start_making(
        &self,
        source: &TrustedSource,
        release: &Release,
        target: &Target,
        again: bool,
        go_on: &dyn Fn() -> bool,
    ) -> Result<Option<Making>> {
        self.how_to_build(release, target)?;
        let trust = Trust::of(source, release)?;
        let name = ReleaseRef::from(release);
        let payload = source_of(release)?;
        let (making, file) = {
            let lock = self.lock()?;
            self.check_building(&lock, &trust)?;
            let id = self.check_made_id(&lock, release, target, None)?;
            let dir = self.made_path(&id);
            if !again && self.is_made(&id) {
                return Ok(None);
            }
            if self.is_made_in_use(&lock, &id)? {
                return Err(Error::busy(format!(
                    "{name} is being built or runs from what was built here, try again when that has ended"
                )));
            }
            // Before anything is removed for it.
            let file = self.open_source(&name, payload)?;
            let lease = self.lease_with(&lock, source, release, true)?;
            let workspace = self.workspace(&lock)?;
            workspace.discard(&dir)?;
            self.sweep_made(&lock, &workspace)?;
            let mut private = DirBuilder::new();
            private.recursive(true).mode(0o700).create(&dir).at(&dir)?;
            let path = dir.join("lock");
            let held = files::lock_file(&path)?;
            held.lock().at(&path)?;
            drop(lock);
            let making = Making {
                release: release.clone(),
                target: target.clone(),
                trust,
                id,
                dir,
                path: None,
                _lease: lease,
                _lock: MadeLock(held),
            };
            (making, file)
        };
        match self.unpack_checked(file, release, payload, &making.tree(), go_on) {
            Ok(()) => Ok(Some(making)),
            Err(e) => {
                let _ = making.discard(self);
                Err(e)
            }
        }
    }

    /// What was built here from a release, if building is still allowed.
    pub fn local_build(
        &self,
        source: &TrustedSource,
        release: &Release,
        target: &Target,
    ) -> Result<LocalBuild> {
        self.how_to_build(release, target)?;
        let trust = Trust::of(source, release)?;
        let lock = self.lock()?;
        self.check_building(&lock, &trust)?;
        let id = self.check_made_id(&lock, release, target, None)?;
        if !self.is_made(&id) {
            return Err(self.no_build(release, target));
        }
        let dir = self.made_path(&id);
        let path = dir.join("lock");
        let held = files::lock_file(&path)?;
        match held.try_lock_shared() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(Error::busy(format!(
                    "{} is being built right now",
                    ReleaseRef::from(release)
                )));
            }
            Err(TryLockError::Error(e)) => return Err(e).at(&path),
        }
        Ok(LocalBuild {
            _lease: self.lease_with(&lock, source, release, true)?,
            release: release.clone(),
            target: target.clone(),
            trust,
            id,
            tree: dir.join(TREE),
            path: None,
            _lock: MadeLock(held),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(program: &str) -> BuildCommand {
        serde_json::from_value(serde_json::json!([program])).unwrap()
    }

    fn write(path: &Path, mode: u32) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Whoever changes one of these builds something else.
    #[test]
    fn an_id_is_for_one_source_one_way_to_build_it_and_one_platform() {
        let payload = |digit: &str, more: serde_json::Value| {
            let mut payload = serde_json::json!({
                "sha256": digit.repeat(64), "size": 1, "unpacked_size": 1,
            });
            let more = more.as_object().unwrap().clone();
            payload.as_object_mut().unwrap().extend(more);
            payload
        };
        let build = serde_json::json!({"kind": "build", "target": "macos-x86_64"});
        let commit =
            |digit: &str, dirty| serde_json::json!({"id": digit.repeat(40), "dirty": dirty});
        let record = |app: &str, id: &str, digit: &str, argument: &str, commit| {
            let json = serde_json::json!({
                "format": 3, "app": {"id": app, "name": "Demo"},
                "release": id, "version": "1", "title": "First", "notes": "",
                "created": "2026-01-01T00:00:00Z", "commit": commit, "variants": [],
                "actions": [{"id": "play", "label": "Play",
                    "run": {"macos-x86_64": {"command": ["run.sh"]}}}],
                "payloads": [
                    payload("0", build.clone()),
                    payload(digit, serde_json::json!({"kind": "source"})),
                ],
                "source": {"build": ["make", argument], "run": {"play": ["app"]}},
            });
            ReleaseRecord::parse(json.to_string().as_bytes()).unwrap()
        };
        let [linux, mac, built] =
            ["linux-x86_64", "macos-arm64", "macos-x86_64"].map(|name| name.parse().unwrap());
        let clean = || commit("a", false);
        let one = record("demo", "r1", "1", "all", clean());
        let first = made_id("lab", &one, &linux);
        assert!(first.is_some());
        let same = record("demo", "r2", "1", "all", clean());
        assert_eq!(first, made_id("lab", &same, &linux));
        for other in [
            record("chess", "r1", "1", "all", clean()),
            record("demo", "r1", "2", "all", clean()),
            record("demo", "r1", "1", "some", clean()),
            record("demo", "r1", "1", "all", commit("b", false)),
            record("demo", "r1", "1", "all", commit("a", true)),
            record("demo", "r1", "1", "all", serde_json::Value::Null),
        ] {
            assert_ne!(first, made_id("lab", &other, &linux), "{other:?}");
        }
        assert_ne!(first, made_id("elsewhere", &one, &linux));
        assert_ne!(first, made_id("lab", &one, &mac));
        assert_eq!(made_id("lab", &one, &built), None);
    }

    #[test]
    fn a_bare_name_comes_only_from_absolute_parts_of_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let tree = root.join("tree");
        write(&tree.join("tool"), 0o755);
        write(&tree.join("bin/tool"), 0o755);
        let find = |path: Option<&str>| {
            let path = path.map(OsStr::new);
            find_program(&tree, &command("tool"), path)
        };
        // One that really leads there from here. The process that starts is somewhere else, in
        // `tree`, and could find another one under the same name.
        let up = std::env::current_dir().unwrap().components().count() - 1;
        let mut relative = PathBuf::from_iter(vec![".."; up]);
        relative.push(tree.strip_prefix("/").unwrap());
        assert!(relative.join("tool").is_file());
        // What the others find depends on where a process is too.
        for path in [
            None,
            Some(""),
            Some("."),
            Some(":"),
            Some("bin:./bin::../tree"),
            relative.to_str(),
        ] {
            let error = find(path).unwrap_err();
            assert_eq!(error.kind, Kind::Unavailable, "{path:?}");
            assert!(error.message.contains("`tool`"), "{error}");
        }
        let own = root.join("own");
        write(&own.join("tool"), 0o644);
        fs::create_dir_all(root.join("dir/tool")).unwrap();
        let all = format!(".:{0}/none:{0}/dir:{0}/own:{0}/other", root.display());
        assert!(find(Some(&all)).is_err(), "a directory, and no program");
        write(&root.join("other/tool"), 0o755);
        assert_eq!(find(Some(&all)).unwrap(), root.join("other/tool"));
    }

    #[test]
    fn a_path_leads_to_a_program_inside() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let tree = root.join("tree");
        write(&root.join("outside"), 0o755);
        write(&root.join("tree-too/app"), 0o755);
        write(&tree.join("bin/app"), 0o755);
        write(&tree.join("bin/text"), 0o644);
        write(&tree.join("bin/setuid"), 0o4755);
        write(&tree.join("bin/setgid"), 0o2755);
        let link = |to: &Path, name: &str| std::os::unix::fs::symlink(to, tree.join(name)).unwrap();
        link(Path::new("app"), "bin/link");
        link(&root.join("outside"), "bin/out");
        link(&root.join("tree-too"), "beside");
        link(Path::new("/bin"), "system");
        link(Path::new("nowhere"), "bin/broken");
        let find = |name: &str| find_program(&tree, &command(name), Some(OsStr::new("/bin")));
        assert_eq!(find("bin/app").unwrap(), tree.join("bin/app"));
        assert_eq!(find("bin/link").unwrap(), tree.join("bin/link"));
        for (name, says) in [
            ("bin/none", "isn't there"),
            ("bin/broken", "isn't there"),
            ("bin/out", "somewhere else"),
            ("beside/app", "somewhere else"),
            ("system/sh", "somewhere else"),
            ("bin/text", "not executable"),
            ("bin/setuid", "rights of its owner"),
            ("bin/setgid", "rights of its owner"),
        ] {
            let error = find(name).unwrap_err();
            assert!(error.message.contains(says), "{name}: {error}");
        }
        fs::create_dir(tree.join("bin/dir")).unwrap();
        assert!(find("bin/dir").unwrap_err().message.contains("no file"));
    }
}
