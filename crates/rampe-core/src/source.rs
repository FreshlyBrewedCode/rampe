//! Where releases come from, and the one place where they become trusted.
//!
//! A [`Source`] only fetches bytes and may be wrong or hostile. A [`TrustedSource`] pairs it with
//! the keys pinned for it and hands out nothing but verified [`Release`]s.

use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;

use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::keys::PublicKey;
use crate::model::{BlobId, Id};
use crate::release::{RECORD_LIMIT, Release, Unverified};
use crate::store::{ReleaseRef, Store};

/// Fetches bytes. Implementations check nothing, everything they return is checked by the caller.
pub trait Source {
    /// The app and release ids on offer.
    fn releases(&self) -> Result<Vec<(Id, Id)>>;
    fn signed_record(&self, app: &Id, release: &Id) -> Result<Unverified>;
    /// A payload file. The error kind `NotFound` means that the source no longer has it.
    fn blob(&self, blob: &BlobId) -> Result<Box<dyn Read>>;
}

/// The releases published into a store on this machine.
pub struct Directory {
    root: PathBuf,
}

impl Directory {
    pub fn new(store_root: impl Into<PathBuf>) -> Self {
        let root = store_root.into();
        Directory { root }
    }

    fn published(&self) -> PathBuf {
        self.root.join("releases").join(Store::LOCAL)
    }
}

impl Source for Directory {
    fn releases(&self) -> Result<Vec<(Id, Id)>> {
        let mut found = Vec::new();
        // Other names in there are not releases, a Finder file for example.
        for app in files::names(&self.published())? {
            let Ok(app_id) = app.parse::<Id>() else {
                continue;
            };
            for release in files::names(&self.published().join(app))? {
                if let Ok(release) = release.parse() {
                    found.push((app_id.clone(), release));
                }
            }
        }
        Ok(found)
    }

    fn signed_record(&self, app: &Id, release: &Id) -> Result<Unverified> {
        let dir = self.published().join(app.as_str()).join(release.as_str());
        read_signed(&dir).map_err(|e| {
            if dir.is_dir() {
                return e;
            }
            Error::not_found(format!(
                "there is no release {app}/{release}, see `rampe releases list`"
            ))
        })
    }

    fn blob(&self, blob: &BlobId) -> Result<Box<dyn Read>> {
        let path = self.root.join("blobs").join(blob.as_str());
        match File::open(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Err(Error::not_found(format!("no payload {blob}")))
            }
            file => Ok(Box::new(file.at(&path)?)),
        }
    }
}

/// Reads the two files of a release directory.
pub(crate) fn read_signed(dir: &std::path::Path) -> Result<Unverified> {
    Ok(Unverified {
        record: files::read_small(&dir.join("release.json"), RECORD_LIMIT)?,
        signature: files::read_small(&dir.join("release.sig"), 4096)?,
    })
}

/// A release that a source offers and that must not run, with the reason.
#[derive(Clone, Debug)]
pub struct Refused {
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

/// A source and the keys pinned for it.
pub struct TrustedSource {
    id: Id,
    keys: Vec<PublicKey>,
    source: Box<dyn Source>,
}

impl TrustedSource {
    pub fn new(id: Id, keys: Vec<PublicKey>, source: impl Source + 'static) -> Self {
        let source = Box::new(source);
        TrustedSource { id, keys, source }
    }

    /// What was published on this machine, trusted through this machine's own key.
    pub fn local(store: &Store) -> Result<Self> {
        let keys = match store.public_key() {
            Ok(key) => vec![key],
            Err(e) if e.kind == Kind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        let id = Store::LOCAL.parse()?;
        Ok(Self::new(id, keys, Directory::new(store.root())))
    }

    pub fn id(&self) -> &Id {
        &self.id
    }

    pub fn release(&self, app: &Id, release: &Id) -> Result<Release> {
        self.source
            .signed_record(app, release)?
            .verify(&self.id, &self.keys, app, release)
            .map_err(|e| Error::new(e.kind, format!("{app}/{release} is refused: {e}")))
    }

    pub fn releases(&self) -> Result<Listing> {
        let mut listing = Listing::default();
        for (app, release) in self.source.releases()? {
            let verified = self
                .source
                .signed_record(&app, &release)
                .and_then(|signed| signed.verify(&self.id, &self.keys, &app, &release));
            match verified {
                Ok(release) => listing.releases.push(release),
                // Removed since the names were read.
                Err(e) if e.kind == Kind::NotFound => {}
                Err(e) => listing.refused.push(Refused {
                    app,
                    release,
                    reason: e.message,
                }),
            }
        }
        listing.releases.sort_by(|a, b| {
            let key = |r: &Release| (r.record().created, r.record().release.clone());
            key(b).cmp(&key(a))
        });
        Ok(listing)
    }

    pub(crate) fn blob(&self, blob: &BlobId) -> Result<Box<dyn Read>> {
        self.source.blob(blob)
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
