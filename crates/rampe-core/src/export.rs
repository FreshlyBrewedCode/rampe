//! A release as plain files, for a place that keeps files and signs nothing: `release.json`,
//! `release.sig` and each payload under its SHA-256. Whoever has the key of the release can check
//! all of it.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::Path;

use crate::archive::copy_checked;
use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::github::{RECORD, SIGNATURE};
use crate::model::PayloadKind;
use crate::release::Release;
use crate::store::{ReleaseRef, Store};

/// What was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exported {
    /// The names and sizes of the files: the record, its signature, and the payloads in its order.
    pub files: Vec<(String, u64)>,
    /// Whether the source is among them. Whoever can read the files can read that.
    pub has_source: bool,
}

impl Store {
    /// Writes a release into `dir`, which must not exist yet. All of its files must be here, and
    /// each is checked against the signed record on the way. After an error there is no `dir`.
    pub fn export(&self, release: &Release, dir: &Path) -> Result<Exported> {
        let there = |_| Error::invalid(format!("{} exists already", dir.display()));
        fs::symlink_metadata(dir).map_or(Ok(()), |meta| Err(there(meta)))?;
        let name = dir
            .file_name()
            .ok_or_else(|| Error::invalid(format!("{} can't be a new directory", dir.display())))?;
        let mut unfinished = OsString::from(".");
        unfinished.push(name);
        unfinished.push(format!(".{}", files::random_hex::<4>()?));
        let unfinished = dir.with_file_name(unfinished);
        fs::create_dir(&unfinished).at(&unfinished)?;
        let done = self.export_into(release, &unfinished).and_then(|done| {
            // An empty directory would be replaced, and that is no loss.
            fs::rename(&unfinished, dir).at(dir)?;
            Ok(done)
        });
        if done.is_err() {
            let _ = fs::remove_dir_all(&unfinished);
        }
        done
    }

    fn export_into(&self, release: &Release, dir: &Path) -> Result<Exported> {
        let signed = release.signed();
        let mut written = Vec::new();
        for (name, bytes) in [(RECORD, &signed.record), (SIGNATURE, &signed.signature)] {
            files::write_synced(&dir.join(name), bytes)?;
            written.push((name.to_owned(), bytes.len() as u64));
        }
        let payloads = &release.record().payloads;
        for payload in payloads {
            // Two platforms can have the same build.
            if written
                .iter()
                .any(|(name, _)| name == payload.sha256.as_str())
            {
                continue;
            }
            let path = self.blob_path(&payload.sha256);
            let from = match File::open(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let name = ReleaseRef::from(release);
                    return Err(Error::new(
                        Kind::Unavailable,
                        format!(
                            "{name} has a file that isn't on this computer: {}. Export it where it was published, before its files are cleaned up",
                            payload.sha256
                        ),
                    ));
                }
                other => other.at(&path)?,
            };
            let path = dir.join(payload.sha256.as_str());
            let to = File::create_new(&path).at(&path)?;
            copy_checked(from, &to, &payload.sha256, payload.size)?;
            to.sync_all().at(&path)?;
            written.push((payload.sha256.to_string(), payload.size));
        }
        files::sync_dir(dir)?;
        Ok(Exported {
            files: written,
            has_source: payloads.iter().any(|p| p.kind == PayloadKind::Source),
        })
    }
}
