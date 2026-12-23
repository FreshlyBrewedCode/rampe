//! Where releases come from, and the one place where they become trusted.
//!
//! A [`Source`] only fetches bytes and may be wrong or hostile. A [`TrustedSource`] pairs it with
//! the keys pinned for it and hands out nothing but verified [`Release`]s.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::github::Repository;
use crate::keys::PublicKey;
use crate::model::{BlobId, Id, Payload};
use crate::release::{RECORD_LIMIT, Release, SIGNATURE_LIMIT, Unverified};
use crate::repositories::origin_of;
use crate::store::{ReleaseRef, Store};

/// Fetches bytes. Implementations check nothing, everything they return is checked by the caller.
pub trait Source: Send {
    /// The app and release ids on offer.
    fn releases(&self) -> Result<Vec<(Id, Id)>>;
    fn signed_record(&self, app: &Id, release: &Id) -> Result<Unverified>;
    /// The bytes of a payload file of this release from the position `from` on. The error kind
    /// `NotFound` means that the source no longer has it.
    fn blob(&self, app: &Id, release: &Id, payload: &Payload, from: u64) -> Result<Box<dyn Read>>;
}

/// What a store on this machine has from one source: what was published into it, or what was
/// synced from a build server.
pub struct Directory {
    root: PathBuf,
    source: Id,
    /// If only what came from the source as it is now counts: the repository that it is, or
    /// nothing for a build server.
    origin: Option<Option<Repository>>,
}

impl Directory {
    pub fn new(store_root: impl Into<PathBuf>, source: Id) -> Self {
        let root = store_root.into();
        Directory {
            root,
            source,
            origin: None,
        }
    }

    /// Refuses what came from another kind of source with the same name. Its key can be the same.
    pub(crate) fn only_from(self, repository: Option<Repository>) -> Self {
        let origin = Some(repository);
        Directory { origin, ..self }
    }

    fn check_origin(&self, dir: &Path) -> Result<()> {
        let Some(now) = &self.origin else {
            return Ok(());
        };
        let before = origin_of(dir)?;
        if before == *now {
            return Ok(());
        }
        let words = |what: &Option<Repository>| match what {
            Some(repository) => format!("the repository {repository} on GitHub"),
            None => "a build server".to_owned(),
        };
        Err(Error::refused(format!(
            "it came from {}, and `{}` is {} now. It counts again when that has it too",
            words(&before),
            self.source,
            words(now)
        )))
    }

    fn records(&self) -> PathBuf {
        self.root.join("releases").join(self.source.as_str())
    }

    /// A payload file in the store.
    pub fn file(&self, blob: &BlobId) -> Result<File> {
        let path = self.root.join("blobs").join(blob.as_str());
        match File::open(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e).at(&path),
            Ok(file) => Ok(file),
            Err(_) if self.source.as_str() == Store::LOCAL => {
                Err(Error::not_found(format!("no payload {blob}")))
            }
            // The build server may still have it, so nobody should hear that it has expired.
            Err(_) => Err(Error::unavailable(format!(
                "its files are not on this computer yet, get them from `{}` with `rampe fetch`",
                self.source
            ))),
        }
    }
}

impl Source for Directory {
    fn releases(&self) -> Result<Vec<(Id, Id)>> {
        let mut found = Vec::new();
        // Other names in there are not releases, a Finder file for example.
        for app in files::names(&self.records())? {
            let Ok(app_id) = app.parse::<Id>() else {
                continue;
            };
            for release in files::names(&self.records().join(app))? {
                if let Ok(release) = release.parse() {
                    found.push((app_id.clone(), release));
                }
            }
        }
        Ok(found)
    }

    fn signed_record(&self, app: &Id, release: &Id) -> Result<Unverified> {
        let dir = self.records().join(app.as_str()).join(release.as_str());
        let read = self.check_origin(&dir).and_then(|()| read_signed(&dir));
        read.map_err(|e| {
            if dir.is_dir() {
                return e;
            }
            Error::not_found(format!(
                "there is no release {app}/{release}, see `rampe releases list`"
            ))
        })
    }

    fn blob(&self, _: &Id, _: &Id, payload: &Payload, from: u64) -> Result<Box<dyn Read>> {
        let mut file = self.file(&payload.sha256)?;
        file.seek(SeekFrom::Start(from)).at(&self.root)?;
        Ok(Box::new(file))
    }
}

/// Reads the two files of a release directory.
pub(crate) fn read_signed(dir: &Path) -> Result<Unverified> {
    Ok(Unverified {
        record: files::read_small(&dir.join("release.json"), RECORD_LIMIT)?,
        signature: files::read_small(&dir.join("release.sig"), SIGNATURE_LIMIT)?,
    })
}

/// A release that a source offers and that must not run, with the reason.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Refused {
    pub source: Id,
    pub app: Id,
    pub release: Id,
    pub reason: String,
}

/// What a source offers, newest first.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub releases: Vec<Release>,
    pub refused: Vec<Refused>,
}

impl Listing {
    fn sort(&mut self) {
        let key = |r: &Release| (r.record().created, r.record().release.clone());
        self.releases.sort_by_key(|r| std::cmp::Reverse(key(r)));
    }

    /// One listing of several sources.
    pub fn merged(sources: &[TrustedSource]) -> Result<Self> {
        let mut all = Listing::default();
        for source in sources {
            let listing = source.releases()?;
            all.releases.extend(listing.releases);
            all.refused.extend(listing.refused);
        }
        all.sort();
        Ok(all)
    }
}

/// A source and the keys pinned for it.
pub struct TrustedSource {
    id: Id,
    keys: Vec<PublicKey>,
    /// If it is one on GitHub.
    repository: Option<Repository>,
    source: Box<dyn Source>,
}

impl TrustedSource {
    pub fn new(id: Id, keys: Vec<PublicKey>, source: impl Source + 'static) -> Self {
        TrustedSource {
            id,
            keys,
            repository: None,
            source: Box::new(source),
        }
    }

    /// The same for what is or was in this repository on GitHub. Its releases say so.
    pub(crate) fn in_repository(self, repository: Repository) -> Self {
        let repository = Some(repository);
        TrustedSource { repository, ..self }
    }

    /// What was published on this machine, trusted through this machine's own key.
    pub fn local(store: &Store) -> Result<Self> {
        let keys = match store.public_key() {
            Ok(key) => vec![key],
            Err(e) if e.kind == Kind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        let id: Id = Store::LOCAL.parse()?;
        let directory = Directory::new(store.root(), id.clone());
        Ok(Self::new(id, keys, directory))
    }

    pub fn id(&self) -> &Id {
        &self.id
    }

    pub(crate) fn keys(&self) -> &[PublicKey] {
        &self.keys
    }

    pub(crate) fn repository(&self) -> Option<&Repository> {
        self.repository.as_ref()
    }

    /// Without the name in the error, for callers that say it themselves.
    pub(crate) fn verified(&self, app: &Id, release: &Id) -> Result<Release> {
        let signed = self.source.signed_record(app, release)?;
        let release = signed.verify(&self.id, &self.keys, app, release)?;
        Ok(release.in_repository(self.repository.clone()))
    }

    pub fn release(&self, app: &Id, release: &Id) -> Result<Release> {
        self.verified(app, release).map_err(|e| match e.kind {
            Kind::Refused => Error::refused(format!("{app}/{release} is refused: {e}")),
            _ => e,
        })
    }

    pub fn releases(&self) -> Result<Listing> {
        let mut listing = Listing::default();
        for (app, release) in self.source.releases()? {
            match self.verified(&app, &release) {
                Ok(release) => listing.releases.push(release),
                // Removed since the names were read.
                Err(e) if e.kind == Kind::NotFound => {}
                Err(e) if e.kind == Kind::Unreachable => return Err(e),
                Err(e) => listing.refused.push(Refused {
                    source: self.id.clone(),
                    app,
                    release,
                    reason: e.message,
                }),
            }
        }
        listing.sort();
        Ok(listing)
    }

    pub(crate) fn blob(
        &self,
        name: &ReleaseRef,
        payload: &Payload,
        from: u64,
    ) -> Result<Box<dyn Read>> {
        self.source.blob(&name.app, &name.release, payload, from)
    }
}

impl From<&Release> for ReleaseRef {
    fn from(release: &Release) -> Self {
        ReleaseRef {
            source: release.source().clone(),
            app: release.record().app.id.clone(),
            release: release.record().release.clone(),
        }
    }
}
