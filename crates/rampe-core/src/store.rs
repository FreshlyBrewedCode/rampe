//! The directory where a launcher or a server keeps its files. `docs/architecture.md` describes
//! the layout.
//!
//! Everything appears by renaming a finished file or directory into place, and disappears by
//! renaming it into `tmp` first. So a crash leaves garbage in `tmp` at worst, never half a
//! release. Whoever adds or removes something holds the store lock while renaming.

use std::fmt;
use std::fs::{self, DirBuilder, File, TryLockError};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::archive;
use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::keys::{PublicKey, SecretKey};
use crate::model::{BlobId, Id, Payload, ReleaseRecord, Target};
use crate::release::{Release, Unverified};
use crate::source::{TrustedSource, read_signed};

/// The layout this version reads and writes.
const FORMAT: &str = "1\n";

pub struct Store {
    root: PathBuf,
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
        write!(f, "{}/{}", self.app, self.release)
    }
}

/// What this computer can do with a release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Ready,
    /// There was a build for this platform, but cleanup removed it.
    Expired,
    NotForThisPlatform,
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

impl Drop for Build {
    fn drop(&mut self) {
        let _ = self.lease.unlock();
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
            other => other.at(path),
        }
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        // What can't be removed now is garbage for the next workspace to remove.
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A verified and unpacked build. While it exists, cleanup leaves its release alone.
pub struct Build {
    release: Release,
    target: Target,
    dir: PathBuf,
    lease: File,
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
        for dir in ["releases", "blobs", "builds", "runs", "tmp"] {
            private.create(root.join(dir)).at(&root)?;
        }
        Ok(Store { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn lock(&self) -> Result<StoreLock> {
        let path = self.root.join("lock");
        let file = files::lock_file(&path)?;
        file.lock().at(&path)?;
        Ok(StoreLock { file })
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

    /// Removes the workspaces of processes that are gone.
    pub(crate) fn sweep(&self, _lock: &StoreLock) -> Result<()> {
        let tmp = self.root.join("tmp");
        for name in files::names(&tmp)? {
            let dir = tmp.join(name);
            if !files::is_locked(&dir.join(".lock"))? {
                let _ = fs::remove_dir_all(&dir);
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

    /// Finds the release that somebody typed: its id, the start of it, or either after `APP/`.
    pub fn find(&self, text: &str) -> Result<ReleaseRef> {
        let (app, start) = match text.split_once('/') {
            Some((app, start)) => (Some(app), start),
            None => (None, text),
        };
        let mut found = self.release_refs()?;
        found.retain(|r| {
            r.release.as_str().starts_with(start) && app.is_none_or(|app| r.app.as_str() == app)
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

    fn existing_dir(&self, release: &ReleaseRef) -> Result<PathBuf> {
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

    /// Adds a published release: first its files, then the record that makes it visible.
    pub(crate) fn add_release(
        &self,
        lock: &StoreLock,
        workspace: &Workspace,
        release: &ReleaseRef,
        signed: &Unverified,
        blobs: &[(BlobId, PathBuf)],
    ) -> Result<()> {
        for (blob, file) in blobs {
            self.add_blob(lock, blob, file)?;
        }
        self.add_record(lock, workspace, release, signed)
    }

    fn add_blob(&self, _lock: &StoreLock, blob: &BlobId, file: &Path) -> Result<()> {
        // Replacing a file of the same name is harmless: the name is its content.
        let path = self.blob_path(blob);
        fs::rename(file, &path).at(&path)?;
        files::sync_dir(&self.root.join("blobs"))
    }

    fn add_record(
        &self,
        _lock: &StoreLock,
        workspace: &Workspace,
        release: &ReleaseRef,
        signed: &Unverified,
    ) -> Result<()> {
        let dir = self.release_dir(release);
        if dir.exists() {
            if read_signed(&dir)? == *signed {
                return Ok(());
            }
            return Err(Error::refused(format!(
                "there is another release with the id {release}, and a release never changes. To take the new one, remove the old one with `rampe releases remove {release}`"
            )));
        }
        let new = workspace.path("release");
        fs::create_dir(&new).at(&new)?;
        files::write_synced(&new.join("release.json"), &signed.record)?;
        files::write_synced(&new.join("release.sig"), &signed.signature)?;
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
        let _lock = self.lock()?;
        let path = self.existing_dir(release)?.join("pinned");
        if pinned {
            return files::write_synced(&path, b"");
        }
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e).at(&path),
            _ => Ok(()),
        }
    }

    /// Removes a release with its record and the files that no other release uses. Its runs stay.
    pub fn remove(&self, release: &ReleaseRef) -> Result<()> {
        let lock = self.lock()?;
        let dir = self.existing_dir(release)?;
        if self.is_pinned(release) {
            return Err(Error::busy(format!(
                "{release} is pinned, run `rampe releases unpin {release}` first"
            )));
        }
        if self.in_use(&lock, release)? {
            return Err(Error::busy(format!(
                "{release} is running or being prepared, try again when it has ended"
            )));
        }
        // An unreadable record has no known files. Cleanup finds them.
        let mut files: Vec<BlobId> = self
            .unchecked_record(release)
            .map(|r| r.payloads.into_iter().map(|p| p.sha256).collect())
            .unwrap_or_default();
        let workspace = self.workspace(&lock)?;
        workspace.discard(&dir)?;
        for other in self.release_refs()? {
            match self.unchecked_record(&other) {
                Ok(record) => files.retain(|f| record.payloads.iter().all(|p| p.sha256 != *f)),
                // It may use any of them.
                Err(_) => files.clear(),
            }
        }
        for blob in &files {
            self.discard_payload(&lock, &workspace, blob)?;
        }
        Ok(())
    }

    pub(crate) fn discard_payload(
        &self,
        _lock: &StoreLock,
        workspace: &Workspace,
        blob: &BlobId,
    ) -> Result<()> {
        workspace.discard(&self.build_path(blob))?;
        workspace.discard(&self.blob_path(blob))
    }

    /// Whether a run or a preparation needs the release's files now.
    pub(crate) fn in_use(&self, _lock: &StoreLock, release: &ReleaseRef) -> Result<bool> {
        let path = self.release_dir(release).join("lease");
        if path.exists() {
            match files::lock_file(&path)?.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => return Ok(true),
                Err(TryLockError::Error(e)) => return Err(e).at(&path),
            }
        }
        // A run whose launcher was killed has lost its lease, but the app may still be there.
        self.has_live_run(release)
    }

    // Getting ready to run

    pub fn state(&self, release: &Release, target: &Target) -> State {
        match release.record().build(target) {
            None => State::NotForThisPlatform,
            Some(p) if self.has_payload(&p.sha256) => State::Ready,
            Some(_) => State::Expired,
        }
    }

    pub(crate) fn has_payload(&self, blob: &BlobId) -> bool {
        self.build_path(blob).is_dir() || self.blob_path(blob).is_file()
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

    /// Fetches, checks and unpacks the build for `target`, as far as that isn't done yet.
    pub fn prepare(
        &self,
        source: &TrustedSource,
        release: &Release,
        target: &Target,
    ) -> Result<Build> {
        let name = ReleaseRef::from(release);
        if source.id() != release.source() {
            let message = format!("{name} is not from the source `{}`", source.id());
            return Err(Error::invalid(message));
        }
        let Some(payload) = release.record().build(target) else {
            let targets: Vec<_> = release.record().targets().map(Target::as_str).collect();
            return Err(Error::unavailable(format!(
                "{name} has no build for {target}, only for {}",
                targets.join(", ")
            )));
        };

        let lock = self.lock()?;
        let workspace = self.workspace(&lock)?;
        self.add_record(&lock, &workspace, &name, release.signed())?;
        let path = self.release_dir(&name).join("lease");
        let lease = files::lock_file(&path)?;
        lease.lock_shared().at(&path)?;
        drop(lock);

        let dir = self.build_path(&payload.sha256);
        if !dir.is_dir() {
            self.fetch(source, &name, payload, &workspace)?;
            self.unpack(&name, payload, &workspace)?;
        }
        Ok(Build {
            release: release.clone(),
            target: target.clone(),
            dir,
            lease,
        })
    }

    fn fetch(
        &self,
        source: &TrustedSource,
        name: &ReleaseRef,
        payload: &Payload,
        workspace: &Workspace,
    ) -> Result<()> {
        if self.blob_path(&payload.sha256).is_file() {
            return Ok(());
        }
        let from = source.blob(&payload.sha256).map_err(|e| match e.kind {
            Kind::NotFound => Error::unavailable(format!(
                "the files of {name} have expired. Publish it again, and pin what should stay"
            )),
            _ => e,
        })?;
        let path = workspace.path("blob");
        let file = File::create_new(&path).at(&path)?;
        archive::copy_checked(from, &file, &payload.sha256, payload.size)
            .map_err(|e| Error::new(e.kind, format!("{name} is refused: {e}")))?;
        file.sync_all().at(&path)?;
        self.add_blob(&self.lock()?, &payload.sha256, &path)
    }

    fn unpack(&self, name: &ReleaseRef, payload: &Payload, workspace: &Workspace) -> Result<()> {
        let refused = |e: Error| Error::new(e.kind, format!("{name} is refused: {e}"));
        let path = self.blob_path(&payload.sha256);
        let mut file = File::open(&path).at(&path)?;
        // Checked again right before use, so the unpacker only ever sees signed bytes.
        archive::check_blob(&mut file, &payload.sha256, payload.size).map_err(refused)?;
        let new = workspace.path("build");
        archive::unpack(file, payload.unpacked_size, &new).map_err(refused)?;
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
