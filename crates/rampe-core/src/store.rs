//! The directory where a launcher or a server keeps its files. `docs/architecture.md` describes
//! the layout.
//!
//! Everything appears by renaming a finished file or directory into place, and disappears by
//! renaming it into `tmp` first. So a crash leaves garbage in `tmp` at worst, never half a
//! release. Whoever adds or removes something holds the store lock while renaming.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, DirBuilder, File, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::ControlFlow;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::archive;
use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::github::Repository;
use crate::keys::{PublicKey, SecretKey};
use crate::model::{BlobId, Id, Payload, PlainPath, ReleaseRecord, Target, size_text};
use crate::publish::Note;
use crate::release::{Release, Unverified};
use crate::repositories::{origin_of, write_origin};
use crate::source::{TrustedSource, read_signed};

/// The layout this version reads and writes.
const FORMAT: &str = "1\n";

const REMOVED: &str = ".removed";

/// Beside the record of a release that was published here and names a branch.
const NOTE: &str = "checkout.json";

#[derive(Clone)]
pub struct Store {
    root: PathBuf,
    /// When an automatic cleanup failed, if the last one did.
    pub(crate) failed: Arc<Mutex<Option<Instant>>>,
}

/// Which release, among all sources that this store knows.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ReleaseRef {
    pub source: Id,
    pub app: Id,
    pub release: Id,
}

impl fmt::Display for ReleaseRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.source.as_str() != Store::LOCAL {
            write!(f, "{}/", self.source)?;
        }
        write!(f, "{}/{}", self.app, self.release)
    }
}

/// What this computer can do with a release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Ready,
    /// The build server has a build for this platform. It isn't on this computer yet.
    Available,
    /// There was a build for this platform, but cleanup removed it where it was published.
    Expired,
    /// There is no build for it, but source and how to build that here, and nobody has allowed it.
    /// Also if it was built here before the permission was taken back.
    BuildingNotAllowed,
    /// The same, and somebody has allowed it.
    NeedsBuilding,
    /// It was built on this computer, and may be started.
    BuiltHere,
    /// There is no build for it. The release may carry its source, but doesn't say how to build it
    /// here.
    NotForThisPlatform,
    /// It has no build at all and is opened as the branch that it names, see
    /// [`Projects::open_release`](crate::project::Projects::open_release).
    OnlyBranch,
}

/// The state of one payload file in this store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum FileState {
    Ok,
    Expired,
    Damaged { reason: String },
}

/// Held while something is added or removed. Ends when dropped or when the process dies.
pub(crate) struct StoreLock {
    file: File,
}

// Closing the file would do, but not at once if this process is just starting another one: until
// that runs its own program it has a copy of the file, and the lock with it.
impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Hears how many bytes of a download are there, and says whether to go on.
pub type Progress<'a> = &'a mut dyn FnMut(u64) -> ControlFlow<()>;

/// Keeps cleanup away from a release. The time of its file says when somebody last had one.
pub(crate) struct Lease {
    file: File,
    /// Whether somebody wants the release. If not, it is only being prepared.
    wanted: bool,
}

impl Drop for Lease {
    fn drop(&mut self) {
        // It may have been held for days.
        if self.wanted {
            let _ = self.file.set_modified(SystemTime::now());
        }
        let _ = self.file.unlock();
    }
}

/// A private directory in `tmp`, removed when dropped. If the process dies first, the next one
/// that makes a workspace sees that nobody holds its lock and removes it.
pub(crate) struct Workspace {
    dir: PathBuf,
    _lock: File,
}

impl Workspace {
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Takes something out of the store in one step. It is deleted with the workspace.
    pub fn discard(&self, path: &Path) -> Result<()> {
        let to = self.path(&format!("discarded-{}", files::random_hex::<8>()?));
        match fs::rename(path, to) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            // Moving a directory changes it, and a build can have made one that nobody may change.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && files::unlock_dir(path) => {
                let to = self.path(&format!("discarded-{}", files::random_hex::<8>()?));
                fs::rename(path, to).at(path)
            }
            other => other.at(path),
        }
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        // What can't be removed now is garbage for the next workspace to remove.
        let _ = files::remove_tree(&self.dir);
    }
}

/// A payload file that isn't complete yet. It outlives its process, so that the next attempt can
/// go on where this one stopped. Whoever writes to it holds its lock.
struct Partial {
    file: File,
    path: PathBuf,
}

impl Drop for Partial {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// A verified and unpacked build. While it exists, cleanup leaves its release alone.
pub struct Build {
    release: Release,
    target: Target,
    dir: PathBuf,
    _lease: Lease,
}

impl Build {
    pub fn release(&self) -> &Release {
        &self.release
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Store {
    /// The source id of what is published into this store.
    pub const LOCAL: &'static str = "local";

    /// Where the store is unless somebody says otherwise.
    pub fn default_root() -> Result<PathBuf> {
        let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
        if let Some(data) = var("XDG_DATA_HOME") {
            return Ok(PathBuf::from(data).join("rampe"));
        }
        let home = PathBuf::from(var("HOME").ok_or_else(|| {
            Error::invalid("HOME is not set, say where the store is with --store DIR")
        })?);
        Ok(if cfg!(target_os = "macos") {
            home.join("Library/Application Support/Rampe")
        } else {
            home.join(".local/share/rampe")
        })
    }

    /// Whether there is a store, without creating one.
    pub fn exists(root: &Path) -> bool {
        root.join("format").is_file()
    }

    /// Opens a store and creates it if there is none.
    pub fn open(root: &Path) -> Result<Self> {
        let mut private = DirBuilder::new();
        private.recursive(true).mode(0o700);
        private.create(root).at(root)?;
        let root = fs::canonicalize(root).at(root)?;
        let format = root.join("format");
        if !format.exists() {
            let names = files::names(&root)?;
            // Another process may be creating the same store right now.
            if !names.iter().all(|n| n.starts_with("format")) && !format.exists() {
                return Err(Error::invalid(format!(
                    "{} is not empty and not a Rampe store, use another --store",
                    root.display()
                )));
            }
            files::replace(&format, FORMAT.as_bytes())?;
        }
        let found = fs::read_to_string(&format).at(&format)?;
        if found != FORMAT {
            return Err(Error::invalid(format!(
                "the store {} has format {}, this Rampe needs format {}. Update Rampe or use another --store",
                root.display(),
                found.trim(),
                FORMAT.trim()
            )));
        }
        for dir in ["releases", "blobs", "partial", "builds", "runs", "tmp"] {
            private.create(root.join(dir)).at(&root)?;
        }
        let store = Store {
            root,
            failed: Arc::default(),
        };
        // Also whoever only reads should see all of it under one name.
        if store.is_renaming() {
            store.lock()?;
        }
        // They are read where they were as well, so this one can wait for a disk with room.
        let _ = store.move_preparing();
        Ok(store)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn lock(&self) -> Result<StoreLock> {
        let path = self.root.join("lock");
        let file = files::lock_file(&path)?;
        file.lock().at(&path)?;
        let lock = StoreLock { file };
        // On a full disk that can fail, and making room must still work. Whoever depends on it
        // asks for it again.
        let _ = self.finish_rename(&lock);
        let _ = self.finish_repository_rename(&lock);
        Ok(lock)
    }

    pub(crate) fn workspace(&self, lock: &StoreLock) -> Result<Workspace> {
        self.sweep(lock)?;
        let dir = self.root.join("tmp").join(files::random_hex::<8>()?);
        fs::create_dir(&dir).at(&dir)?;
        let path = dir.join(".lock");
        let held = files::lock_file(&path)?;
        held.lock().at(&path)?;
        Ok(Workspace { dir, _lock: held })
    }

    /// Replaces a file in one step. What a crash leaves of the new one is in `tmp`.
    pub(crate) fn replace(&self, lock: &StoreLock, path: &Path, bytes: &[u8]) -> Result<()> {
        let workspace = self.workspace(lock)?;
        let new = workspace.path("new");
        files::write_synced(&new, bytes)?;
        fs::rename(&new, path).at(path)?;
        path.parent().map_or(Ok(()), files::sync_dir)
    }

    /// Removes the workspaces of processes that are gone.
    pub(crate) fn sweep(&self, _lock: &StoreLock) -> Result<()> {
        let tmp = self.root.join("tmp");
        for name in files::names(&tmp)? {
            let dir = tmp.join(name);
            if !files::is_locked(&dir.join(".lock"))? {
                let _ = files::remove_tree(&dir);
            }
        }
        Ok(())
    }

    // Keys

    /// Creates this machine's publishing key. There is one, and it is never replaced.
    pub fn create_key(&self) -> Result<PublicKey> {
        let lock = self.lock()?;
        let dir = self.root.join("keys");
        if dir.exists() {
            return Err(Error::invalid(format!(
                "there is a publishing key already in {}, see `rampe key show`. Replacing it would make every launcher refuse new releases",
                dir.display()
            )));
        }
        let workspace = self.workspace(&lock)?;
        let new = workspace.path("keys");
        DirBuilder::new().mode(0o700).create(&new).at(&new)?;
        let key = SecretKey::generate()?;
        key.write(&new.join("publish.key"))?;
        let public = format!("{}\n", key.public());
        files::write_synced(&new.join("publish.pub"), public.as_bytes())?;
        files::sync_dir(&new)?;
        fs::rename(&new, &dir).at(&dir)?;
        files::sync_dir(&self.root)?;
        Ok(key.public())
    }

    pub(crate) fn secret_key(&self) -> Result<SecretKey> {
        self.public_key()?;
        SecretKey::read(&self.root.join("keys/publish.key"))
    }

    pub fn public_key(&self) -> Result<PublicKey> {
        let path = self.root.join("keys/publish.pub");
        if !path.exists() {
            return Err(Error::not_found(
                "there is no publishing key yet, create one with `rampe key create`",
            ));
        }
        let text = files::read_small(&path, 1024)?;
        String::from_utf8_lossy(&text)
            .trim()
            .parse()
            .map_err(|e| Error::invalid(format!("{}: {e}", path.display())))
    }

    // Releases

    /// All releases with a record here, whatever their source. Says nothing about their
    /// signatures.
    pub fn release_refs(&self) -> Result<Vec<ReleaseRef>> {
        let root = self.root.join("releases");
        let ids = |dir: &Path| -> Result<Vec<Id>> {
            let names = files::names(dir)?;
            Ok(names.iter().filter_map(|n| n.parse().ok()).collect())
        };
        let mut refs = Vec::new();
        for source in ids(&root)? {
            let dir = root.join(source.as_str());
            for app in ids(&dir)? {
                for release in ids(&dir.join(app.as_str()))? {
                    refs.push(ReleaseRef {
                        source: source.clone(),
                        app: app.clone(),
                        release,
                    });
                }
            }
        }
        Ok(refs)
    }

    /// Finds the release that somebody typed: its id, the start of it, or either after `APP/` or
    /// `SOURCE/APP/`.
    pub fn find(&self, text: &str) -> Result<ReleaseRef> {
        let mut parts = text.rsplitn(3, '/');
        let start = parts.next().unwrap_or_default();
        let (app, source) = (parts.next(), parts.next());
        let mut found = self.release_refs()?;
        found.retain(|r| {
            r.release.as_str().starts_with(start)
                && app.is_none_or(|app| r.app.as_str() == app)
                && source.is_none_or(|source| r.source.as_str() == source)
        });
        if let Some(exact) = found.iter().position(|r| r.release.as_str() == start)
            && found.iter().filter(|r| r.release.as_str() == start).count() == 1
        {
            found = vec![found.swap_remove(exact)];
        }
        match found.as_slice() {
            [one] if !start.is_empty() => Ok(one.clone()),
            [] => Err(Error::not_found(format!(
                "no release matches `{text}`, see `rampe releases list`"
            ))),
            many => {
                let names: Vec<_> = many.iter().take(5).map(ToString::to_string).collect();
                Err(Error::invalid(format!(
                    "`{text}` matches {} releases, name one: {}",
                    many.len(),
                    names.join(", ")
                )))
            }
        }
    }

    pub(crate) fn release_dir(&self, release: &ReleaseRef) -> PathBuf {
        self.root
            .join("releases")
            .join(release.source.as_str())
            .join(release.app.as_str())
            .join(release.release.as_str())
    }

    pub(crate) fn existing_dir(&self, release: &ReleaseRef) -> Result<PathBuf> {
        let dir = self.release_dir(release);
        if !dir.is_dir() {
            let message = format!("there is no release {release}, see `rampe releases list`");
            return Err(Error::not_found(message));
        }
        Ok(dir)
    }

    pub(crate) fn blob_path(&self, blob: &BlobId) -> PathBuf {
        self.root.join("blobs").join(blob.as_str())
    }

    pub(crate) fn build_path(&self, blob: &BlobId) -> PathBuf {
        self.root.join("builds").join(blob.as_str())
    }

    /// The record in this store without checking its signature. Good for bookkeeping only.
    pub(crate) fn unchecked_record(&self, release: &ReleaseRef) -> Result<ReleaseRecord> {
        ReleaseRecord::parse(&read_signed(&self.release_dir(release))?.record)
    }

    /// Adds a published release: first its files, then the record that makes it visible, together
    /// with a `note` about the files of its branch.
    pub(crate) fn add_release(
        &self,
        lock: &StoreLock,
        workspace: &Workspace,
        release: &ReleaseRef,
        signed: &Unverified,
        blobs: &[(BlobId, PathBuf)],
        note: Option<&Note>,
    ) -> Result<()> {
        for (blob, file) in blobs {
            self.add_blob(lock, blob, file)?;
        }
        self.add_record(lock, workspace, release, signed, None, note)
    }

    /// What was noted when it was published here. Nothing for a release that names no branch, or
    /// if it can't be read.
    pub(crate) fn note_of(&self, release: &ReleaseRef) -> Option<Note> {
        let path = self.release_dir(release).join(NOTE);
        let bytes = files::read_small(&path, 4 * 1024 * 1024).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    fn add_blob(&self, _lock: &StoreLock, blob: &BlobId, file: &Path) -> Result<()> {
        // Replacing a file of the same name is harmless: the name is its content.
        let path = self.blob_path(blob);
        fs::rename(file, &path).at(&path)?;
        files::sync_dir(&self.root.join("blobs"))
    }

    /// Keeps the record of a verified release that its source offers now. Its files stay there.
    pub(crate) fn keep_record(&self, lock: &StoreLock, release: &Release) -> Result<()> {
        let workspace = self.workspace(lock)?;
        let origin = release.repository();
        self.add_record(
            lock,
            &workspace,
            &release.into(),
            release.signed(),
            origin,
            None,
        )
    }

    fn add_record(
        &self,
        _lock: &StoreLock,
        workspace: &Workspace,
        release: &ReleaseRef,
        signed: &Unverified,
        origin: Option<&Repository>,
        note: Option<&Note>,
    ) -> Result<()> {
        let dir = self.release_dir(release);
        if dir.exists() {
            if read_signed(&dir)? == *signed {
                // Another source with this name and key can have offered it before.
                return match origin_of(&dir).is_ok_and(|before| before.as_ref() == origin) {
                    true => Ok(()),
                    false => write_origin(&dir, origin),
                };
            }
            return Err(Error::refused(format!(
                "there is another release with the id {release}, and a release never changes. To take the new one, remove the old one with `rampe releases remove {release}`"
            )));
        }
        let new = workspace.path("release");
        fs::create_dir(&new).at(&new)?;
        files::write_synced(&new.join("release.json"), &signed.record)?;
        files::write_synced(&new.join("release.sig"), &signed.signature)?;
        write_origin(&new, origin)?;
        if let Some(note) = note {
            let bytes = serde_json::to_vec(note)
                .map_err(|e| Error::invalid(format!("can't write {NOTE}: {e}")))?;
            files::write_synced(&new.join(NOTE), &bytes)?;
        }
        files::sync_dir(&new)?;
        let parent = dir.parent().unwrap_or(&self.root);
        fs::create_dir_all(parent).at(parent)?;
        fs::rename(&new, &dir).at(&dir)?;
        files::sync_dir(parent)
    }

    pub fn is_pinned(&self, release: &ReleaseRef) -> bool {
        self.release_dir(release).join("pinned").exists()
    }

    pub fn set_pinned(&self, release: &ReleaseRef, pinned: bool) -> Result<()> {
        self.mark(&self.lock()?, release, "pinned", pinned)
    }

    /// Whether somebody has opened it here as the branch that it names. A run says for itself that
    /// there was one.
    pub fn is_opened(&self, release: &ReleaseRef) -> bool {
        self.release_dir(release).join("opened").exists()
    }

    pub(crate) fn set_opened(&self, release: &ReleaseRef) -> Result<()> {
        match self.is_opened(release) {
            true => Ok(()),
            false => self.mark(&self.lock()?, release, "opened", true),
        }
    }

    /// Whether it was got before anybody asked for it, and nobody has fetched or started it since.
    pub fn is_prepared(&self, release: &ReleaseRef) -> bool {
        self.release_dir(release).join("prepared").exists()
    }

    /// Whether the build for `target` is unpacked, so that starting it takes no time.
    pub fn is_unpacked(&self, release: &Release, target: &Target) -> bool {
        let build = release.record().build(target);
        build.is_some_and(|p| self.build_path(&p.sha256).is_dir())
    }

    /// Whether the build server had lost the files the last time it was asked.
    pub(crate) fn is_expired_there(&self, release: &ReleaseRef) -> bool {
        self.release_dir(release).join("expired").exists()
    }

    pub(crate) fn set_expired_there(
        &self,
        lock: &StoreLock,
        release: &ReleaseRef,
        expired: bool,
    ) -> Result<()> {
        self.mark(lock, release, "expired", expired)
    }

    fn mark(&self, _lock: &StoreLock, release: &ReleaseRef, marker: &str, set: bool) -> Result<()> {
        let path = self.existing_dir(release)?.join(marker);
        if set {
            return files::write_synced(&path, b"");
        }
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e).at(&path),
            _ => Ok(()),
        }
    }

    pub(crate) fn check_removable(&self, lock: &StoreLock, release: &ReleaseRef) -> Result<()> {
        if self.is_pinned(release) {
            return Err(Error::busy(format!(
                "{release} is pinned, run `rampe releases unpin {release}` first"
            )));
        }
        if self.in_use(lock, release)? {
            return Err(Error::busy(format!(
                "{release} is running or being prepared, try again when it has ended"
            )));
        }
        Ok(())
    }

    /// Removes a release with its record and the files that no other release uses. Its runs stay.
    /// If its build server still has it, the next answer brings the record back, but nothing
    /// downloads the files again until somebody asks for that.
    pub fn remove(&self, release: &ReleaseRef) -> Result<()> {
        let lock = self.lock()?;
        self.remove_release(&lock, release)?;
        match self.has_source(&release.source)? || self.has_repository(&release.source)? {
            true => files::write_synced(&self.removed_path(release), b""),
            false => Ok(()),
        }
    }

    /// Removes the files of a release from this computer and keeps it on offer, as if its source had
    /// been asked at once whether it still has it. For one that can't be asked that often.
    pub fn remove_files(&self, release: &ReleaseRef) -> Result<()> {
        if !(self.has_source(&release.source)? || self.has_repository(&release.source)?) {
            return self.remove(release);
        }
        let source = self.trusted(&release.source)?;
        let known = source.release(&release.app, &release.release).ok();
        let lock = self.lock()?;
        let expired = self.is_expired_there(release);
        self.remove_release(&lock, release)?;
        files::write_synced(&self.removed_path(release), b"")?;
        // The name can belong to another source since that was read.
        if let Some(known) = known
            && self.check_trusted(&source).is_ok()
        {
            self.keep_record(&lock, &known)?;
            self.set_expired_there(&lock, release, expired)?;
        }
        Ok(())
    }

    /// Beside the directory of the release. It has no name of a release itself.
    fn removed_path(&self, release: &ReleaseRef) -> PathBuf {
        let name = format!("{}{REMOVED}", release.release);
        self.release_dir(release).with_file_name(name)
    }

    /// Whether somebody removed it from this computer and hasn't asked for it since.
    pub fn was_removed(&self, release: &ReleaseRef) -> bool {
        self.removed_path(release).exists()
    }

    /// Forgets what somebody removed of a source, except for what is `still` offered there.
    pub(crate) fn forget_removed(
        &self,
        _lock: &StoreLock,
        source: &Id,
        still: &dyn Fn(&Id, &Id) -> bool,
    ) -> Result<()> {
        let root = self.root.join("releases").join(source.as_str());
        for app in files::names(&root)? {
            let Ok(app) = app.parse::<Id>() else { continue };
            let dir = root.join(app.as_str());
            for name in files::names(&dir)? {
                let id = name.strip_suffix(REMOVED).and_then(|id| id.parse().ok());
                if id.is_some_and(|id| !still(&app, &id)) {
                    let path = dir.join(name);
                    fs::remove_file(&path).at(&path)?;
                }
            }
        }
        Ok(())
    }

    /// Like [`remove`](Store::remove) when nobody chose this one.
    pub(crate) fn remove_release(&self, lock: &StoreLock, release: &ReleaseRef) -> Result<()> {
        let dir = self.existing_dir(release)?;
        self.check_removable(lock, release)?;
        // An unreadable record has no known files. Cleanup finds them.
        let mut files: Vec<BlobId> = self
            .unchecked_record(release)
            .map(|r| self.files_of(release, &r).into_iter().collect())
            .unwrap_or_default();
        let workspace = self.workspace(lock)?;
        workspace.discard(&dir)?;
        for other in self.release_refs()? {
            match self.unchecked_record(&other) {
                Ok(record) => {
                    let needed = self.files_of(&other, &record);
                    files.retain(|file| !needed.contains(file));
                }
                // It may use any of them.
                Err(_) => files.clear(),
            }
        }
        for blob in &files {
            self.discard_payload(lock, &workspace, blob)?;
        }
        Ok(())
    }

    /// The names of all that a release can have in the store: its payloads, and what was built here
    /// from its source. The latter goes and counts with the former.
    pub(crate) fn files_of(
        &self,
        release: &ReleaseRef,
        record: &ReleaseRecord,
    ) -> BTreeSet<BlobId> {
        let payloads = record.payloads.iter().map(|p| p.sha256.clone());
        let made = self.made_id(&release.source, record, &Target::current());
        payloads.chain(made).collect()
    }

    /// Removes what is here under one of the names that [`files_of`](Store::files_of) has.
    pub(crate) fn discard_payload(
        &self,
        lock: &StoreLock,
        workspace: &Workspace,
        blob: &BlobId,
    ) -> Result<()> {
        let made = self.made_path(blob);
        if made.exists() && !self.is_made_in_use(lock, blob)? {
            workspace.discard(&made)?;
        }
        workspace.discard(&self.build_path(blob))?;
        workspace.discard(&self.blob_path(blob))
    }

    /// Whether a run or a preparation needs the release's files now.
    pub(crate) fn in_use(&self, lock: &StoreLock, release: &ReleaseRef) -> Result<bool> {
        // A run whose launcher was killed has lost its lease, but the app may still be there.
        Ok(self.is_leased(lock, release)? || self.live_releases()?.contains(release))
    }

    /// Whether somebody prepares or runs a release. Quick, so it can be asked for many. The lock
    /// keeps two that look at the same time from taking each other for that somebody.
    pub(crate) fn is_leased(&self, _lock: &StoreLock, release: &ReleaseRef) -> Result<bool> {
        let path = self.release_dir(release).join("lease");
        if !path.exists() {
            return Ok(false);
        }
        match files::lock_file(&path)?.try_lock() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(e).at(&path),
        }
    }

    // Getting ready to run

    pub fn state(&self, release: &Release, target: &Target) -> State {
        let record = release.record();
        match record.build(target) {
            None if record.is_only_branch() => State::OnlyBranch,
            None => match record.source() {
                Some(_) if record.buildable(target).is_some() => {
                    let allowed = self.allows_building(release.source());
                    let made = self.made_id(release.source(), record, target);
                    let made = made.is_some_and(|id| self.is_made(&id));
                    match (made, allowed) {
                        (true, true) => State::BuiltHere,
                        (false, _) if self.source_is_gone(release, target) => State::Expired,
                        (false, true) => State::NeedsBuilding,
                        (_, false) => State::BuildingNotAllowed,
                    }
                }
                _ => State::NotForThisPlatform,
            },
            Some(p) if self.has_payload(&p.sha256) => State::Ready,
            Some(_) if self.is_lost(release) => State::Expired,
            Some(_) => State::Available,
        }
    }

    pub(crate) fn has_payload(&self, blob: &BlobId) -> bool {
        self.build_path(blob).is_dir() || self.blob_path(blob).is_file()
    }

    /// Whether anything is here under one of the names that [`files_of`](Store::files_of) has.
    pub(crate) fn has_any(&self, blob: &BlobId) -> bool {
        self.has_payload(blob) || self.made_path(blob).exists()
    }

    /// Whether what this computer needs of a release is gone where it was published.
    fn is_lost(&self, release: &Release) -> bool {
        match release.source().as_str() {
            Self::LOCAL => true,
            _ => self.is_expired_there(&release.into()),
        }
    }

    /// Whether a release carries source that nobody can have any more. Of one that has a build for
    /// this platform, a launcher asks only for that, so then it isn't known.
    pub fn source_is_gone(&self, release: &Release, target: &Target) -> bool {
        let record = release.record();
        let is_known = record.build(target).is_none() || release.source().as_str() == Self::LOCAL;
        let is_here = |source: &Payload| self.has_file(&source.sha256);
        is_known && record.source().is_some_and(|s| !is_here(s)) && self.is_lost(release)
    }

    fn build_for<'a>(&self, release: &'a Release, target: &Target) -> Result<&'a Payload> {
        let build = release.record().build(target);
        build.ok_or_else(|| self.no_build(release, target))
    }

    /// Why nothing that was published can be started here, and what can be done instead.
    pub(crate) fn no_build(&self, release: &Release, target: &Target) -> Error {
        let record = release.record();
        let name = ReleaseRef::from(release);
        if let Some(checkout) = record.checkout.as_ref().filter(|_| record.is_only_branch()) {
            let of = checkout.repository.as_ref();
            let of = of.map_or_else(String::new, |url| format!(" of {url}"));
            return Error::unavailable(format!(
                "{name} has no build, because it is the branch `{}`{of}. `rampe project open --release {name}` opens it",
                checkout.branch
            ));
        }
        let targets: Vec<_> = record.targets().map(Target::as_str).collect();
        let only = match targets.is_empty() {
            true => String::new(),
            false => format!(", only for {}", targets.join(", ")),
        };
        let source = self.about_source(release, target);
        let source = source.map_or_else(String::new, |line| format!(". {line}"));
        let needs = self.about_needs(release, target);
        let needs = needs.map_or_else(String::new, |line| format!("\n{line}"));
        Error::unavailable(format!(
            "{name} has no build for {target}{only}{source}{needs}"
        ))
    }

    /// For somebody who has no build of a release for this platform but could have its source:
    /// whether that can be built here, and how to get it. In a line.
    pub fn about_source(&self, release: &Release, target: &Target) -> Option<String> {
        let record = release.record();
        record.source()?;
        let name = ReleaseRef::from(release);
        let state = self.state(release, target);
        if state == State::BuiltHere {
            return Some(format!(
                "It was built on this computer, `rampe run {} {}` starts that",
                name.app, name.release
            ));
        }
        if self.source_is_gone(release, target) {
            return Some("It carried its source, and that is gone too".to_owned());
        }
        let says = record.source_build.as_ref().filter(|s| !s.run.is_empty());
        let targets = says.and_then(|s| s.targets.as_ref());
        let what = match (says, record.buildable(target)) {
            (_, Some(_)) => match state {
                State::NeedsBuilding => format!(
                    "It carries its source and can be built on this computer: `rampe build {name}` does that, and `rampe run --build` starts it after that. To look at the source"
                ),
                _ => format!(
                    "It carries its source and would have to be built on this computer, which nobody has allowed for `{0}`. `rampe source set {0} --build on` says what that means and asks. To look at the source",
                    name.source
                ),
            },
            (Some(_), None) => {
                let targets = targets.into_iter().flatten().map(Target::as_str);
                let targets: Vec<_> = targets.collect();
                format!(
                    "It carries its source, which can be built only on {}. To look at it",
                    targets.join(", ")
                )
            }
            (None, None) => {
                "It carries its source and doesn't say how to build it. To look at it".to_owned()
            }
        };
        Some(format!(
            "{what}: `rampe fetch {name} --source` gets it, and `rampe releases unpack {name} DIR` puts it into a new directory"
        ))
    }

    /// What building it here needs, in quotes and with who says that. It is for a line of its own,
    /// so that nobody takes it for something that Rampe says.
    pub fn about_needs(&self, release: &Release, target: &Target) -> Option<String> {
        let says = release.record().buildable(target)?;
        let needs = says
            .needs
            .as_ref()
            .filter(|_| !self.source_is_gone(release, target))
            .filter(|_| self.state(release, target) != State::BuiltHere)?;
        let who = match release.source().as_str() {
            Self::LOCAL => "this computer".to_owned(),
            name => format!("`{name}`"),
        };
        Some(format!(
            "What building needs, in the words of its publisher on {who}: {}",
            serde_json::Value::from(needs.as_str())
        ))
    }

    /// Whether the payload file itself is here, as a launcher would download it.
    pub fn has_file(&self, blob: &BlobId) -> bool {
        self.blob_path(blob).is_file()
    }

    /// Reads a payload file completely and compares it with the signed record.
    pub fn check_file(&self, payload: &Payload) -> Result<FileState> {
        let path = self.blob_path(&payload.sha256);
        let mut file = match File::open(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(FileState::Expired),
            other => other.at(&path)?,
        };
        match archive::check_blob(&mut file, &payload.sha256, payload.size) {
            Ok(()) => Ok(FileState::Ok),
            Err(e) if e.kind == Kind::Refused => Ok(FileState::Damaged { reason: e.message }),
            Err(e) => Err(e),
        }
    }

    /// Whether a build whose payload file is here is as it was signed and has this file in it.
    pub(crate) fn build_has(&self, payload: &Payload, path: &PlainPath) -> Result<bool> {
        let blob = self.blob_path(&payload.sha256);
        let mut file = File::open(&blob).at(&blob)?;
        let checked = archive::check_blob(&mut file, &payload.sha256, payload.size);
        let found =
            checked.and_then(|()| archive::has_file(file, payload.unpacked_size, path.as_path()));
        match found {
            // Nobody could unpack it either.
            Err(e) if e.kind == Kind::Refused => Ok(false),
            other => other,
        }
    }

    /// Downloads the build for `target` if it isn't here yet. `progress` hears how many bytes
    /// are there, again and again, and can stop it. The next attempt goes on from there.
    pub fn download(
        &self,
        source: &TrustedSource,
        release: &Release,
        target: &Target,
        progress: Progress<'_>,
    ) -> Result<()> {
        let payload = self.build_for(release, target)?;
        let _lease = self.lease(source, release, true)?;
        if self.has_payload(&payload.sha256) {
            return Ok(());
        }
        self.fetch(source, &release.into(), payload, progress)
    }

    /// Downloads the source of a release if it isn't here yet. Only this one does. Whoever wants to
    /// start something gets the build and never hears of the source.
    pub fn download_source(
        &self,
        source: &TrustedSource,
        release: &Release,
        progress: Progress<'_>,
    ) -> Result<()> {
        let payload = source_of(release)?;
        let _lease = self.lease(source, release, true)?;
        self.fetch(source, &release.into(), payload, progress)
    }

    /// Checks the source of a release and unpacks it into `to`, a new directory outside of the
    /// store. Runs nothing. `to` appears when all of it is there. Goes on for as long as `go_on`
    /// says so, and leaves nothing if that ends.
    pub fn unpack_source(
        &self,
        source: &TrustedSource,
        release: &Release,
        to: &Path,
        go_on: &dyn Fn() -> bool,
    ) -> Result<PathBuf> {
        let payload = source_of(release)?;
        let place = NewDir::at(self, to)?;
        let name = ReleaseRef::from(release);
        let file = self.open_source(&name, payload)?;
        // Only now somebody has got what they wanted. A failed attempt must not count as a use, or
        // what was removed here would be prepared again. Cleanup can take the file away before
        // this and nothing is lost, because it is open.
        let _lease = self.lease(source, release, true)?;
        let work = place.work()?;
        let new = work.dir.join("source");
        self.unpack_checked(file, release, payload, &new, go_on)?;
        place.appear(&new)
    }

    /// The file with the source of a release, as it was downloaded.
    pub(crate) fn open_source(&self, name: &ReleaseRef, payload: &Payload) -> Result<File> {
        let path = self.blob_path(&payload.sha256);
        match File::open(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // That a server has lost the files is only known about the build. Another release
                // can have the same source and keep it there, and fetching finds out.
                let gone = name.source.as_str() == Self::LOCAL;
                Err(Error::unavailable(match gone {
                    true => format!(
                        "the source of {name} has expired. Publish it again, and pin what should stay"
                    ),
                    false => format!(
                        "the source of {name} is not on this computer yet ({}), get it with `rampe fetch {name} --source`",
                        size_text(payload.size)
                    ),
                }))
            }
            other => other.at(&path),
        }
    }

    /// Compares source with the signed record and unpacks it into `new`, with everything that is
    /// refused in source.
    pub(crate) fn unpack_checked(
        &self,
        mut file: File,
        release: &Release,
        payload: &Payload,
        new: &Path,
        go_on: &dyn Fn() -> bool,
    ) -> Result<()> {
        let name = ReleaseRef::from(release);
        let refused = |e: Error| match e.kind {
            Kind::Refused => Error::refused(format!("the source of {name} is refused: {e}")),
            _ => e,
        };
        archive::check_blob(&mut file, &payload.sha256, payload.size).map_err(refused)?;
        let says = release.record().source_build.as_ref();
        let left_out = says.map_or(&[][..], |says| &says.left_out);
        let mut file = Watched { file, go_on };
        let unpacked =
            archive::unpack_source(&mut file, payload.unpacked_size, new, left_out, go_on);
        if !go_on() {
            let message = format!("unpacking {name} was stopped, and nothing of it is left");
            return Err(Error::unreachable(message));
        }
        unpacked.map_err(refused)
    }

    /// Fetches and unpacks a build that nobody has asked for, in the same way as for somebody who
    /// starts it. `progress` hears how much of the file is there, also while it is unpacked.
    pub(crate) fn get_ready(
        &self,
        source: &TrustedSource,
        release: &Release,
        target: &Target,
        progress: Progress<'_>,
    ) -> Result<()> {
        let name = ReleaseRef::from(release);
        let payload = self.build_for(release, target)?;
        let _lease = self.lease(source, release, false)?;
        if !self.build_path(&payload.sha256).is_dir() {
            self.fetch(source, &name, payload, progress)?;
            self.unpack(&name, payload, progress)?;
        }
        Ok(())
    }

    /// Fetches, checks and unpacks the build for `target`, as far as that isn't done yet.
    pub fn prepare(
        &self,
        source: &TrustedSource,
        release: &Release,
        target: &Target,
    ) -> Result<Build> {
        let name = ReleaseRef::from(release);
        let payload = self.build_for(release, target)?;
        let lease = self.lease(source, release, true)?;
        let dir = self.build_path(&payload.sha256);
        if !dir.is_dir() {
            let go_on = &mut |_| ControlFlow::Continue(());
            self.fetch(source, &name, payload, go_on)?;
            self.unpack(&name, payload, go_on)?;
        }
        Ok(Build {
            release: release.clone(),
            target: target.clone(),
            dir,
            _lease: lease,
        })
    }

    /// Makes sure that the release is known here, and keeps its files from being cleaned up for as
    /// long as the returned lock exists. Notes whether it is `wanted` by somebody or only prepared.
    fn lease(&self, source: &TrustedSource, release: &Release, wanted: bool) -> Result<Lease> {
        self.lease_with(&self.lock()?, source, release, wanted)
    }

    pub(crate) fn lease_with(
        &self,
        lock: &StoreLock,
        source: &TrustedSource,
        release: &Release,
        wanted: bool,
    ) -> Result<Lease> {
        let name = ReleaseRef::from(release);
        if source.id() != release.source() || source.repository() != release.repository() {
            let message = format!("{name} is not from the source `{}`", source.id());
            return Err(Error::invalid(message));
        }
        self.finish_rename(lock)?;
        // It may have been removed or renamed since somebody read it. Its release would come back
        // under the old name, where no key counts for it or that of another server.
        self.check_trusted(source)?;
        let workspace = self.workspace(lock)?;
        let origin = release.repository();
        self.add_record(lock, &workspace, &name, release.signed(), origin, None)?;
        let path = self.release_dir(&name).join("lease");
        let prepared = self.release_dir(&name).join("prepared");
        if wanted {
            for mark in [&prepared, &self.removed_path(&name)] {
                match fs::remove_file(mark) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e).at(mark),
                    _ => {}
                }
            }
        } else {
            let mut payloads = release.record().payloads.iter();
            // Somebody may have fetched it, and it only gets unpacked now. That can also have been
            // its source, and then it is still wanted.
            if !path.exists() || !payloads.any(|p| self.has_payload(&p.sha256)) {
                files::write_synced(&prepared, b"")?;
            }
        }
        let file = files::lock_file(&path)?;
        file.lock_shared().at(&path)?;
        if wanted {
            file.set_modified(SystemTime::now()).at(&path)?;
        }
        Ok(Lease { file, wanted })
    }

    /// When somebody last fetched or ran a release, or was about to. What was only prepared for
    /// them was never used.
    pub(crate) fn last_used(&self, release: &ReleaseRef) -> Option<Timestamp> {
        if self.is_prepared(release) {
            return None;
        }
        let meta = self.release_dir(release).join("lease").metadata().ok()?;
        files::modified(&meta)
    }

    pub(crate) fn partial_dir(&self) -> PathBuf {
        self.root.join("partial")
    }

    /// Takes over the unfinished file of a payload. If another process is at it, waits for that
    /// one, and returns nothing if it finished the file.
    fn partial(&self, blob: &BlobId) -> Result<Option<Partial>> {
        let path = self.partial_dir().join(blob.as_str());
        loop {
            {
                let _lock = self.lock()?;
                if self.blob_path(blob).is_file() {
                    return Ok(None);
                }
                let file = files::lock_file(&path)?;
                match file.try_lock() {
                    Ok(()) => return Ok(Some(Partial { file, path })),
                    Err(TryLockError::WouldBlock) => {}
                    Err(TryLockError::Error(e)) => return Err(e).at(&path),
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn fetch(
        &self,
        source: &TrustedSource,
        name: &ReleaseRef,
        payload: &Payload,
        progress: Progress<'_>,
    ) -> Result<()> {
        let Some(mut partial) = self.partial(&payload.sha256)? else {
            return Ok(());
        };
        let mut start = partial.file.metadata().at(&partial.path)?.len();
        if start > payload.size {
            start = 0;
        }
        let mut result = complete(&mut partial, source, name, payload, start, progress);
        // What an earlier attempt left may be the damaged part.
        if start > 0 && result.as_ref().is_err_and(|e| e.kind == Kind::Refused) {
            result = complete(&mut partial, source, name, payload, 0, progress);
        }
        let _lock = self.lock()?;
        match &result {
            Ok(()) => {
                let path = self.blob_path(&payload.sha256);
                fs::rename(&partial.path, &path).at(&path)?;
                files::sync_dir(&self.root.join("blobs"))?;
            }
            // Broken off. The rest can come later.
            Err(e) if matches!(e.kind, Kind::Unreachable | Kind::Io) => {}
            Err(_) => fs::remove_file(&partial.path).at(&partial.path)?,
        }
        // Before the store's lock, or somebody could take over a file that is gone.
        drop(partial);
        result
    }

    fn unpack(&self, name: &ReleaseRef, payload: &Payload, progress: Progress<'_>) -> Result<()> {
        let workspace = self.workspace(&self.lock()?)?;
        let refused = |e: Error| Error::new(e.kind, format!("{name} is refused: {e}"));
        let path = self.blob_path(&payload.sha256);
        let mut file = File::open(&path).at(&path)?;
        // Checked again right before use, so the unpacker only ever sees signed bytes.
        archive::check_blob(&mut file, &payload.sha256, payload.size).map_err(refused)?;
        let new = workspace.path("build");
        let mut file = Stoppable {
            file,
            size: payload.size,
            progress,
            stopped: false,
        };
        let unpacked = archive::unpack(&mut file, payload.unpacked_size, &new);
        if file.stopped {
            let message = format!("unpacking {name} was stopped");
            return Err(Error::unreachable(message));
        }
        unpacked.map_err(refused)?;
        let _lock = self.lock()?;
        let dir = self.build_path(&payload.sha256);
        // Another process may have been faster with the same files.
        if !dir.is_dir() {
            fs::rename(&new, &dir).at(&dir)?;
            files::sync_dir(&self.root.join("builds"))?;
        }
        Ok(())
    }
}

/// Where a directory outside of the store is about to appear.
struct NewDir {
    /// Without links in it.
    parent: PathBuf,
    path: PathBuf,
}

/// A directory of ours beside it, for as long as it isn't finished. Its lock says that somebody is
/// at it. What a killed process leaves has none, and the next one that unpacks there removes it.
struct Work {
    dir: PathBuf,
    _lock: File,
}

const WORK: &str = ".rampe-unpacking-";

impl Drop for Work {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Work {
    /// Nothing if another process took the new directory for one that was left behind.
    fn create(parent: &Path) -> Result<Option<Self>> {
        let dir = parent.join(format!("{WORK}{}", files::random_hex::<8>()?));
        DirBuilder::new().mode(0o700).create(&dir).at(&dir)?;
        let Ok(lock) = Self::open(&dir) else {
            return Ok(None);
        };
        // Some disks have no locks. Then nobody removes what is left behind there.
        if let Err(TryLockError::WouldBlock) = lock.try_lock() {
            return Ok(None);
        }
        let is = |meta: fs::Metadata| (meta.dev(), meta.ino());
        let still_there = fs::symlink_metadata(&dir).is_ok_and(|now| {
            let locked = lock.metadata().map(is);
            locked.is_ok_and(|locked| locked == is(now))
        });
        Ok(still_there.then_some(Work { dir, _lock: lock }))
    }

    fn open(dir: &Path) -> io::Result<File> {
        use rustix::fs::{Mode, OFlags, open};
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(open(dir, flags, Mode::empty())?.into())
    }

    /// Removes what killed processes of this person left in a directory.
    fn sweep(parent: &Path) {
        for name in files::names(parent).unwrap_or_default() {
            let id = name.strip_prefix(WORK).unwrap_or_default();
            if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let dir = parent.join(name);
            let Ok(lock) = Self::open(&dir) else { continue };
            let me = rustix::process::geteuid().as_raw();
            let is_mine = lock.metadata().is_ok_and(|meta| meta.uid() == me);
            if is_mine && lock.try_lock().is_ok() {
                let _ = fs::remove_dir_all(&dir);
            }
        }
    }
}

impl NewDir {
    fn at(store: &Store, path: &Path) -> Result<Self> {
        let shown = path.display();
        // `file_name` has nothing for `/`, `.` and what ends with `..`.
        let Some(name) = path.file_name() else {
            return Err(Error::invalid(format!(
                "`{shown}` doesn't name a new directory"
            )));
        };
        let parent = match path.parent() {
            Some(parent) if parent != Path::new("") => parent,
            _ => Path::new("."),
        };
        let parent = match fs::canonicalize(parent) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(Error::not_found(format!(
                    "there is no directory {}, make it first",
                    parent.display()
                )));
            }
            other => other.at(parent)?,
        };
        // By what they are and not by their names: those can differ where upper and lower case are
        // the same.
        let is = |path: &Path| fs::metadata(path).map(|m| (m.dev(), m.ino()));
        let root = is(store.root()).at(store.root())?;
        for dir in parent.ancestors() {
            if is(dir).at(dir)? == root {
                return Err(Error::invalid(format!(
                    "{shown} is inside of the store, where nothing else may be. Name a directory elsewhere"
                )));
            }
        }
        let path = parent.join(name);
        // Also a link that leads nowhere.
        if fs::symlink_metadata(&path).is_ok() {
            return Err(Error::invalid(format!(
                "{shown} exists already, name a new directory"
            )));
        }
        Ok(NewDir { parent, path })
    }

    /// On the same disk, so that what is finished can be renamed. Only the person can look into it.
    fn work(&self) -> Result<Work> {
        Work::sweep(&self.parent);
        for _ in 0..10 {
            if let Some(work) = Work::create(&self.parent)? {
                return Ok(work);
            }
        }
        let message = format!("can't keep a directory in {}", self.parent.display());
        Err(Error::new(Kind::Io, message))
    }

    /// Puts it into place, unless something else is there by now.
    fn appear(self, finished: &Path) -> Result<PathBuf> {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        use rustix::io::Errno;
        let path = &self.path;
        let exists = || Error::invalid(format!("{} exists by now", path.display()));
        match renameat_with(CWD, finished, CWD, path, RenameFlags::NOREPLACE) {
            Ok(()) => {}
            Err(Errno::EXIST) => return Err(exists()),
            // Not every file system can do that. What could be lost without it is an empty
            // directory that somebody has made since this look.
            Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => {
                if fs::symlink_metadata(path).is_ok() {
                    return Err(exists());
                }
                fs::rename(finished, path).at(path)?;
            }
            Err(e) => return Err(io::Error::from(e)).at(path),
        }
        files::sync_dir(&self.parent)?;
        Ok(self.path)
    }
}

/// A file that is read for as long as `go_on` says so.
struct Watched<'a> {
    file: File,
    go_on: &'a dyn Fn() -> bool,
}

impl Read for Watched<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match (self.go_on)() {
            true => self.file.read(buffer),
            false => Err(io::Error::other("stopped")),
        }
    }
}

/// A payload that is unpacked for as long as `progress` says so. It is there completely, and that
/// is what `progress` hears each time.
struct Stoppable<'a> {
    file: File,
    size: u64,
    progress: Progress<'a>,
    stopped: bool,
}

impl Read for Stoppable<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stopped = self.stopped || (self.progress)(self.size).is_break();
        match self.stopped {
            true => Err(io::Error::other("stopped")),
            false => self.file.read(buffer),
        }
    }
}

pub(crate) fn source_of(release: &Release) -> Result<&Payload> {
    release.record().source().ok_or_else(|| {
        Error::unavailable(format!(
            "{} doesn't carry its source",
            ReleaseRef::from(release)
        ))
    })
}

/// Downloads a payload from the byte `start` on, then checks all of it.
fn complete(
    partial: &mut Partial,
    source: &TrustedSource,
    name: &ReleaseRef,
    payload: &Payload,
    start: u64,
    progress: Progress<'_>,
) -> Result<()> {
    let refused = |e: Error| match e.kind {
        Kind::Refused => Error::refused(format!("{name} is refused: {e}")),
        _ => e,
    };
    let Partial { file, path } = partial;
    let size = payload.size;
    file.set_len(start).at(path)?;
    file.seek(SeekFrom::Start(start)).at(path)?;
    if start < size {
        let mut from = source
            .blob(name, payload, start)
            .map_err(|e| match e.kind {
                Kind::NotFound => Error::unavailable(format!(
                    "the files of {name} have expired. Publish it again, and pin what should stay"
                )),
                _ => refused(e),
            })?;
        let mut have = start;
        let mut buffer = vec![0; 64 * 1024];
        loop {
            // One byte more than promised tells a file that is too large.
            let room = usize::try_from(size + 1 - have).unwrap_or(usize::MAX);
            let room = room.min(buffer.len());
            let read = match from.read(&mut buffer[..room]) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    file.sync_all().at(path)?;
                    return Err(Error::unreachable(format!(
                        "the download of {name} stopped after {have} of {size} bytes: {e}. Start it again to go on from there"
                    )));
                }
                Ok(read) => read,
            };
            have += read as u64;
            if read == 0 && have < size {
                let message = format!("the payload ends after {have} of {size} bytes");
                return Err(refused(Error::refused(message)));
            }
            if have > size {
                let message =
                    format!("the payload is larger than the {size} bytes in the signed record");
                return Err(refused(Error::refused(message)));
            }
            if read == 0 {
                break;
            }
            file.write_all(&buffer[..read]).at(path)?;
            if progress(have).is_break() {
                file.sync_all().at(path)?;
                return Err(Error::unreachable(format!(
                    "the download of {name} was stopped after {have} of {size} bytes. Start it again to go on from there"
                )));
            }
        }
        file.sync_all().at(path)?;
    }
    file.rewind().at(path)?;
    archive::check_blob(file, &payload.sha256, size).map_err(refused)
}
