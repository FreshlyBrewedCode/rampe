//! The build servers that this store knows, and the keys pinned for them.
//!
//! Each is a file `sources/<name>.toml`. The name is chosen on this computer and also names the
//! directory with the source's releases, so a key only ever counts for its own source.

use std::fs;

use serde::{Deserialize, Serialize};

use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::keys::PublicKey;
use crate::link::ServerUrl;
use crate::model::Id;
use crate::server::BuildServer;
use crate::source::{Directory, TrustedSource};
use crate::store::{ReleaseRef, Store};

/// A build server that somebody added to this store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Linked {
    pub name: Id,
    pub url: ServerUrl,
    /// Pinned when it was added. Nothing the server says changes them.
    pub keys: Vec<PublicKey>,
    /// Whether reports of runs go back to it.
    pub reports: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceFile {
    url: ServerUrl,
    keys: Vec<String>,
    #[serde(default = "yes")]
    reports: bool,
}

fn yes() -> bool {
    true
}

impl Linked {
    /// The server itself, over the network.
    pub fn online(&self) -> TrustedSource {
        TrustedSource::new(self.name.clone(), self.keys.clone(), self.server())
    }

    /// For what a source can't do: reports and storage.
    pub fn server(&self) -> BuildServer {
        BuildServer::new(self.url.clone())
    }
}

impl Store {
    fn source_path(&self, name: &Id) -> std::path::PathBuf {
        self.root().join("sources").join(format!("{name}.toml"))
    }

    /// Trusts a build server from now on.
    pub fn add_source(&self, linked: &Linked) -> Result<()> {
        let name = &linked.name;
        if name.as_str() == Store::LOCAL {
            return Err(Error::invalid(format!(
                "`{name}` is what was published on this computer, choose another name"
            )));
        }
        let lock = self.lock()?;
        let path = self.source_path(name);
        if path.exists() {
            return Err(Error::invalid(format!(
                "there is a source `{name}` already. Choose another name, or remove it with `rampe source remove {name}`"
            )));
        }
        let file = SourceFile {
            url: linked.url.clone(),
            keys: linked.keys.iter().map(ToString::to_string).collect(),
            reports: linked.reports,
        };
        let text = toml::to_string(&file)
            .map_err(|e| Error::invalid(format!("can't write the source: {e}")))?;
        let dir = self.root().join("sources");
        fs::create_dir_all(&dir).at(&dir)?;
        self.replace(&lock, &path, text.as_bytes())
    }

    /// All build servers, by name.
    pub fn sources(&self) -> Result<Vec<Linked>> {
        let names = files::names(&self.root().join("sources"))?;
        let ids = names
            .iter()
            .filter_map(|n| n.strip_suffix(".toml")?.parse().ok());
        ids.map(|id| self.source(&id)).collect()
    }

    pub fn source(&self, name: &Id) -> Result<Linked> {
        let path = self.source_path(name);
        if !path.exists() {
            return Err(Error::not_found(format!(
                "there is no source `{name}`, see `rampe source list`"
            )));
        }
        let bad = |e: String| Error::invalid(format!("{}: {e}", path.display()));
        let text = files::read_small(&path, 64 * 1024)?;
        let file: SourceFile =
            toml::from_str(&String::from_utf8_lossy(&text)).map_err(|e| bad(e.to_string()))?;
        let keys = file
            .keys
            .iter()
            .map(|key| key.parse())
            .collect::<Result<_>>();
        Ok(Linked {
            name: name.clone(),
            url: file.url,
            reports: file.reports,
            keys: keys.map_err(|e| bad(e.message))?,
        })
    }

    pub(crate) fn has_source(&self, name: &Id) -> bool {
        self.source_path(name).exists()
    }

    /// Forgets a source with its key and its releases. Its runs stay. Fails before it changes
    /// anything if a release is pinned or in use.
    pub fn remove_source(&self, name: &Id) -> Result<()> {
        self.source(name)?;
        let of_source = || -> Result<Vec<ReleaseRef>> {
            let mut refs = self.release_refs()?;
            refs.retain(|r| r.source == *name);
            Ok(refs)
        };
        let lock = self.lock()?;
        for release in of_source()? {
            self.check_removable(&lock, &release)?;
        }
        let path = self.source_path(name);
        fs::remove_file(&path).at(&path)?;
        drop(lock);
        for release in of_source()? {
            self.remove(&release)?;
        }
        Ok(())
    }

    /// What this store has from a source, without any network. A source that isn't known any more
    /// has no trusted key, so all of its releases are refused.
    pub fn trusted(&self, name: &Id) -> Result<TrustedSource> {
        if name.as_str() == Store::LOCAL {
            return TrustedSource::local(self);
        }
        let keys = match self.source(name) {
            Ok(linked) => linked.keys,
            Err(e) if e.kind == Kind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        let directory = Directory::new(self.root(), name.clone());
        Ok(TrustedSource::new(name.clone(), keys, directory))
    }

    /// [`trusted`](Store::trusted) for everything that has releases here.
    pub fn all_trusted(&self) -> Result<Vec<TrustedSource>> {
        let mut names: Vec<Id> = self.release_refs()?.into_iter().map(|r| r.source).collect();
        names.push(Store::LOCAL.parse()?);
        names.sort();
        names.dedup();
        names.iter().map(|name| self.trusted(name)).collect()
    }
}
