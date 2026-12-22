//! The build servers that this store knows, and the keys pinned for them.
//!
//! Each is a file `sources/<name>.toml`. The name is chosen on this computer and also names the
//! directory with the source's releases, so a key only ever counts for its own source.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::keys::PublicKey;
use crate::link::ServerUrl;
use crate::model::Id;
use crate::server::BuildServer;
use crate::source::{Directory, TrustedSource};
use crate::store::{ReleaseRef, Store, StoreLock};

/// A build server that somebody added to this store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Linked {
    pub name: Id,
    pub url: ServerUrl,
    /// Pinned when it was added. Nothing the server says changes them.
    pub keys: Vec<PublicKey>,
    /// Whether reports of runs go back to it.
    pub reports: bool,
    pub preparing: Preparing,
}

/// Which releases of an app a launcher downloads before anybody asks for them. It never starts one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Preparation {
    #[default]
    Nothing,
    Newest,
    All,
}

impl Preparation {
    pub fn as_str(self) -> &'static str {
        match self {
            Preparation::Nothing => "nothing",
            Preparation::Newest => "newest",
            Preparation::All => "all",
        }
    }
}

impl fmt::Display for Preparation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Preparation {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        let all = [Preparation::Nothing, Preparation::Newest, Preparation::All];
        let found = all.into_iter().find(|one| one.as_str() == text);
        found.ok_or_else(|| {
            let text = text.escape_debug();
            Error::invalid(format!("`{text}` is not `nothing`, `newest` or `all`"))
        })
    }
}

/// What is prepared of a build server's apps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preparing {
    /// For apps that nothing was said about.
    pub new_apps: Preparation,
    pub apps: BTreeMap<Id, Preparation>,
}

impl Preparing {
    pub fn of(&self, app: &Id) -> Preparation {
        self.apps.get(app).copied().unwrap_or(self.new_apps)
    }
}

/// What to change about a source. What isn't given stays.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceChange {
    pub reports: Option<bool>,
    /// For apps that appear from now on. Those that are known go on as they are.
    pub new_apps: Option<Preparation>,
    pub apps: BTreeMap<Id, Preparation>,
}

/// `sources/<name>.toml`. Older versions of Rampe refuse one with a field that they don't know, so
/// what isn't used is left out.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceFile {
    url: ServerUrl,
    keys: Vec<String>,
    #[serde(default = "yes")]
    reports: bool,
    #[serde(default, skip_serializing_if = "is_usual")]
    prepare_new_apps: Preparation,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    prepare: BTreeMap<Id, Preparation>,
}

/// `rename.json` in the store, from the first step of a rename to the last.
#[derive(Serialize, Deserialize)]
struct Rename {
    from: Id,
    to: Id,
}

const RENAME: &str = "rename.json";

fn yes() -> bool {
    true
}

fn is_usual(preparation: &Preparation) -> bool {
    *preparation == Preparation::default()
}

impl Linked {
    /// As somebody adds it who changes nothing about it.
    pub fn new(name: Id, url: ServerUrl, keys: Vec<PublicKey>) -> Self {
        Linked {
            name,
            url,
            keys,
            reports: true,
            preparing: Preparing::default(),
        }
    }

    /// Whether it is the same server with the same keys under the same name, however it is used.
    pub fn is_same_server(&self, other: &Linked) -> bool {
        (&self.name, &self.url, &self.keys) == (&other.name, &other.url, &other.keys)
    }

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
        let lock = self.lock()?;
        self.finish_rename(&lock)?;
        self.check_free(&linked.name)?;
        let dir = self.root().join("sources");
        fs::create_dir_all(&dir).at(&dir)?;
        self.write_source(&lock, linked)
    }

    /// Whether a source can get this name.
    fn check_free(&self, name: &Id) -> Result<()> {
        if name.as_str() == Store::LOCAL {
            return Err(Error::invalid(format!(
                "`{name}` is what was published on this computer, choose another name"
            )));
        }
        if self.has_source(name) {
            return Err(Error::invalid(format!(
                "there is a source `{name}` already. Choose another name, or remove it with `rampe source remove {name}`"
            )));
        }
        Ok(())
    }

    fn write_source(&self, lock: &StoreLock, linked: &Linked) -> Result<()> {
        let file = SourceFile {
            url: linked.url.clone(),
            keys: linked.keys.iter().map(ToString::to_string).collect(),
            reports: linked.reports,
            prepare_new_apps: linked.preparing.new_apps,
            prepare: linked.preparing.apps.clone(),
        };
        let text = toml::to_string(&file)
            .map_err(|e| Error::invalid(format!("can't write the source: {e}")))?;
        self.replace(lock, &self.source_path(&linked.name), text.as_bytes())
    }

    /// The apps of a source that have a release here.
    pub fn apps_of(&self, source: &Id) -> Result<BTreeSet<Id>> {
        let refs = self.release_refs()?.into_iter();
        Ok(refs
            .filter(|r| r.source == *source)
            .map(|r| r.app)
            .collect())
    }

    /// Changes how a source is used. Where it is and which keys it has never changes. Comments in
    /// its file are lost.
    pub fn change_source(&self, name: &Id, change: &SourceChange) -> Result<Linked> {
        let lock = self.lock()?;
        let old = self.source(name)?;
        let mut new = old.clone();
        let known = self.apps_of(name)?;
        for app in change.apps.keys() {
            if !known.contains(app) && !old.preparing.apps.contains_key(app) {
                return Err(Error::not_found(format!(
                    "`{name}` has no app `{app}`, see `rampe releases list`"
                )));
            }
        }
        if let Some(new_apps) = change.new_apps {
            for app in known {
                let as_before = old.preparing.of(&app);
                new.preparing.apps.entry(app).or_insert(as_before);
            }
            new.preparing.new_apps = new_apps;
        }
        let apps = change.apps.iter().map(|(app, what)| (app.clone(), *what));
        new.preparing.apps.extend(apps);
        new.reports = change.reports.unwrap_or(old.reports);
        if new != old {
            self.write_source(&lock, &new)?;
        }
        Ok(new)
    }

    /// Gives a source another name on this computer. Its releases and its runs go with it. Fails
    /// before it changes anything if the name is taken, or if something of it runs or is being
    /// fetched, because whoever does that knows it by the old name.
    ///
    /// That takes several steps. A file says so before the first one, and whoever next locks the
    /// store after a crash does the rest.
    pub fn rename_source(&self, from: &Id, to: &Id) -> Result<Linked> {
        let lock = self.lock()?;
        self.finish_rename(&lock)?;
        self.source(from)?;
        self.check_free(to)?;
        let refs = self.release_refs()?;
        // Of a source that was removed while something crashed. No key counts for these now, and
        // the one of this source must not start to.
        if refs.iter().any(|r| r.source == *to) {
            return Err(Error::invalid(format!(
                "there are still releases of an earlier source `{to}`. Choose another name, or remove them with `rampe releases remove`"
            )));
        }
        let mut live = self.live_releases()?;
        live.retain(|r| r.source == *from);
        for release in refs.into_iter().filter(|r| r.source == *from) {
            if self.is_leased(&lock, &release)? {
                live.insert(release);
            }
        }
        if let Some(release) = live.first() {
            return Err(Error::busy(format!(
                "{release} is running or being fetched, rename `{from}` when that has ended"
            )));
        }
        let rename = Rename {
            from: from.clone(),
            to: to.clone(),
        };
        let bytes = serde_json::to_vec(&rename)
            .map_err(|e| Error::invalid(format!("can't write {RENAME}: {e}")))?;
        self.replace(&lock, &self.root().join(RENAME), &bytes)?;
        self.finish_rename(&lock)?;
        self.source(to)
    }

    pub(crate) fn is_renaming(&self) -> bool {
        self.root().join(RENAME).exists()
    }

    /// Does what is left of a rename. Each step is done or not, so it can start anywhere.
    pub(crate) fn finish_rename(&self, lock: &StoreLock) -> Result<()> {
        let path = self.root().join(RENAME);
        let bytes = match fs::read(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other.at(&path)?,
        };
        let step = |from: PathBuf, to: PathBuf| -> Result<()> {
            if from.exists() && !to.exists() {
                fs::rename(&from, &to).at(&to)?;
                to.parent().map_or(Ok(()), files::sync_dir)?;
            }
            Ok(())
        };
        // It is written in one step. So one that can't be read is nobody's rename.
        if let Ok(Rename { from, to }) = serde_json::from_slice(&bytes) {
            let releases = |name: &Id| self.root().join("releases").join(name.as_str());
            // Removing releases leaves the directories that they were in.
            files::remove_empty(&releases(&to));
            step(releases(&from), releases(&to))?;
            step(self.source_path(&from), self.source_path(&to))?;
            if let Ok(linked) = self.source(&to) {
                self.rename_runs(lock, &from, &linked)?;
            }
        }
        fs::remove_file(&path).at(&path)?;
        files::sync_dir(self.root())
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
            preparing: Preparing {
                new_apps: file.prepare_new_apps,
                apps: file.prepare,
            },
            keys: keys.map_err(|e| bad(e.message))?,
        })
    }

    pub(crate) fn has_source(&self, name: &Id) -> bool {
        self.source_path(name).exists()
    }

    /// Forgets a source with its key and its releases. Its runs stay. Fails before it changes
    /// anything if a release is pinned or in use.
    pub fn remove_source(&self, name: &Id) -> Result<()> {
        self.finish_rename(&self.lock()?)?;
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
