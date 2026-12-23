//! The build servers that this store knows, and the keys pinned for them. The GitHub repositories
//! are in [`repositories`](crate::repositories).
//!
//! Each is a file `sources/<name>.toml`. The name is chosen on this computer and also names the
//! directory with the source's releases, so a key only ever counts for its own source.
//!
//! What is prepared of a source is in `prepare/<name>.toml`. Older versions of Rampe refuse a
//! source file with a field that they don't know, and with it the whole store. Whether its releases
//! may be built here is in `building/<name>.toml`, see [`building`](crate::building).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::github::Repository;
use crate::keys::PublicKey;
use crate::link::ServerUrl;
use crate::model::Id;
use crate::repositories::{Added, REPOSITORY_RENAME};
use crate::server::BuildServer;
use crate::source::{Directory, TrustedSource};
use crate::store::{Store, StoreLock};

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

/// What is prepared of a source's apps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preparing {
    /// For apps that nothing was said about.
    pub new_apps: Preparation,
    pub apps: BTreeMap<Id, Preparation>,
}

impl Preparing {
    pub fn is_nothing(&self) -> bool {
        let mut all = self.apps.values().chain([&self.new_apps]);
        all.all(|what| *what == Preparation::Nothing)
    }

    pub fn of(&self, app: &Id) -> Preparation {
        self.apps.get(app).copied().unwrap_or(self.new_apps)
    }

    /// Forgets what is said about an app that would be so anyway.
    fn tidy(&mut self) {
        let new_apps = self.new_apps;
        self.apps.retain(|_, what| *what != new_apps);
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

/// `sources/<name>.toml`. Never gets another field: every version of Rampe has to read it, and the
/// older ones refuse what they don't know.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceFile {
    url: ServerUrl,
    keys: Vec<String>,
    #[serde(default = "yes")]
    reports: bool,
    /// Versions that were never released wrote these two here. They are moved, never written.
    #[serde(default, skip_serializing)]
    prepare_new_apps: Option<Preparation>,
    #[serde(default, skip_serializing)]
    prepare: Option<BTreeMap<Id, Preparation>>,
}

/// `prepare/<name>.toml`, only while something is prepared. It says for which source, because an
/// older Rampe removes one and gives its name to another without knowing this file. That of a
/// repository has no `url`. Before that was built no Rampe wrote one, and those that read it all
/// the same can't, so they prepare nothing.
#[derive(PartialEq, Serialize, Deserialize)]
struct PrepareFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<ServerUrl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repository: Option<Repository>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api: Option<ServerUrl>,
    keys: Vec<String>,
    #[serde(default)]
    new_apps: Preparation,
    #[serde(default)]
    apps: BTreeMap<Id, Preparation>,
}

impl PrepareFile {
    /// What it has to say if it is about this source.
    fn of(source: &Added, preparing: Preparing) -> Self {
        let (url, repository, api) = match source {
            Added::Server(linked) => (Some(linked.url.clone()), None, None),
            Added::GitHub(linked) => (
                None,
                Some(linked.repository.clone()),
                Some(linked.api.clone()),
            ),
        };
        PrepareFile {
            url,
            repository,
            api,
            keys: source.keys().iter().map(ToString::to_string).collect(),
            new_apps: preparing.new_apps,
            apps: preparing.apps,
        }
    }
}

/// `rename.json` in the store, from the first step of a rename to the last.
#[derive(Serialize, Deserialize)]
pub(crate) struct Rename {
    pub from: Id,
    pub to: Id,
}

const RENAME: &str = "rename.json";

/// More than any file about a source needs.
pub(crate) const LARGEST_FILE: u64 = 64 * 1024;

fn yes() -> bool {
    true
}

/// Moves a file or directory, unless that was done before. Never onto something else.
pub(crate) fn move_once(from: &Path, to: &Path) -> Result<()> {
    let is_there = |path: &Path| fs::symlink_metadata(path).is_ok();
    match (is_there(from), is_there(to)) {
        (true, true) => Err(in_the_way(to)),
        (true, false) => {
            fs::rename(from, to).at(to)?;
            to.parent().map_or(Ok(()), files::sync_dir)
        }
        (false, _) => Ok(()),
    }
}

pub(crate) fn gone(name: &Id) -> Error {
    Error::not_found(format!(
        "the source `{name}` was removed, or has another name now"
    ))
}

pub(crate) fn in_the_way(path: &Path) -> Error {
    Error::invalid(format!(
        "{} is in the way. Move it away, or choose another name",
        path.display()
    ))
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

    fn key_texts(&self) -> Vec<String> {
        self.keys.iter().map(ToString::to_string).collect()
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
    fn source_path(&self, name: &Id) -> PathBuf {
        self.root().join("sources").join(format!("{name}.toml"))
    }

    pub(crate) fn prepare_path(&self, name: &Id) -> PathBuf {
        self.root().join("prepare").join(format!("{name}.toml"))
    }

    pub(crate) fn releases_of(&self, name: &Id) -> PathBuf {
        self.root().join("releases").join(name.as_str())
    }

    /// The store lock, for something that is only right while this source is what it was when it
    /// was read. Between a question to a server and its answer another one can get its name.
    pub(crate) fn lock_for(&self, source: &Added) -> Result<StoreLock> {
        let lock = self.lock()?;
        self.finish_rename(&lock)?;
        let name = source.name();
        match self.added(name) {
            Ok(now) if now.is_same(source) => Ok(lock),
            Err(e) if e.kind != Kind::NotFound => Err(e),
            _ => Err(gone(name)),
        }
    }

    /// Whether this source is still here under its name. If not, whatever its server says now is
    /// about nothing in this store. One that can't be read is not gone.
    pub fn still_has(&self, linked: &Linked) -> bool {
        match self.source(&linked.name) {
            Ok(now) => now.is_same_server(linked),
            Err(e) => e.kind != Kind::NotFound,
        }
    }

    /// Fails if this source isn't trusted under its name any more, or another one is now.
    pub(crate) fn check_trusted(&self, source: &TrustedSource) -> Result<()> {
        self.check_same_source(source.id(), source.keys(), source.repository())
    }

    pub(crate) fn check_same_source(
        &self,
        name: &Id,
        keys: &[PublicKey],
        repository: Option<&Repository>,
    ) -> Result<()> {
        if name.as_str() == Store::LOCAL {
            return Ok(());
        }
        match self.added(name) {
            Ok(now) if now.keys() == keys && now.repository() == repository => Ok(()),
            Err(e) if e.kind != Kind::NotFound => Err(e),
            _ => Err(gone(name)),
        }
    }

    /// Trusts a build server from now on.
    pub fn add_source(&self, linked: &Linked) -> Result<()> {
        let lock = self.lock()?;
        self.finish_renames(&lock)?;
        self.check_free(&linked.name)?;
        let dir = self.root().join("sources");
        fs::create_dir_all(&dir).at(&dir)?;
        self.forget_removed(&lock, &linked.name, &|_, _| false)?;
        self.forget_building(&lock, &linked.name)?;
        self.forget_token(&lock, &linked.name)?;
        self.write_preparing(&lock, &linked.clone().into())?;
        self.write_source(&lock, linked)
    }

    /// Both kinds, for whoever gives a source a name. Until a rename is finished it isn't sure
    /// which names are free.
    pub(crate) fn finish_renames(&self, lock: &StoreLock) -> Result<()> {
        self.finish_rename(lock)?;
        self.finish_repository_rename(lock)
    }

    /// Whether a source can get this name.
    pub(crate) fn check_free(&self, name: &Id) -> Result<()> {
        if name.as_str() == Store::LOCAL {
            return Err(Error::invalid(format!(
                "`{name}` is what was published on this computer, choose another name"
            )));
        }
        if self.has_source(name)? || self.has_repository(name)? {
            return Err(Error::invalid(format!(
                "there is a source `{name}` already. Choose another name, or remove it with `rampe source remove {name}`"
            )));
        }
        Ok(())
    }

    fn write_source(&self, lock: &StoreLock, linked: &Linked) -> Result<()> {
        let file = SourceFile {
            url: linked.url.clone(),
            keys: linked.key_texts(),
            reports: linked.reports,
            prepare_new_apps: None,
            prepare: None,
        };
        self.write_toml(lock, &self.source_path(&linked.name), &file)
    }

    /// Writes down what is prepared of a source. No file says that nothing is.
    pub(crate) fn write_preparing(&self, lock: &StoreLock, source: &Added) -> Result<()> {
        let path = self.prepare_path(source.name());
        let mut preparing = source.preparing().clone();
        preparing.tidy();
        if preparing == Preparing::default() {
            return match fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e).at(&path),
                _ => Ok(()),
            };
        }
        let file = PrepareFile::of(source, preparing);
        let dir = self.root().join("prepare");
        fs::create_dir_all(&dir).at(&dir)?;
        self.write_toml(lock, &path, &file)
    }

    pub(crate) fn write_toml(
        &self,
        lock: &StoreLock,
        path: &Path,
        file: &impl Serialize,
    ) -> Result<()> {
        let text = toml::to_string(file)
            .map_err(|e| Error::invalid(format!("can't write {}: {e}", path.display())))?;
        self.replace(lock, path, text.as_bytes())
    }

    /// Takes what is prepared out of source files that an unreleased version wrote it into, so that
    /// older versions can read them again.
    pub(crate) fn move_preparing(&self) -> Result<()> {
        let is_old = |name: &Id| self.read_source(name).is_ok_and(|(_, is_old)| is_old);
        if !self.source_names()?.iter().any(is_old) {
            return Ok(());
        }
        let lock = self.lock()?;
        for name in self.source_names()? {
            if let Ok((linked, true)) = self.read_source(&name) {
                self.write_source_anew(&lock, &linked)?;
            }
        }
        Ok(())
    }

    /// The apps of a source that have a release here.
    pub fn apps_of(&self, source: &Id) -> Result<BTreeSet<Id>> {
        let refs = self.release_refs()?.into_iter();
        Ok(refs
            .filter(|r| r.source == *source)
            .map(|r| r.app)
            .collect())
    }

    /// Both files, also if one of them says the same as before. What is prepared goes first: without
    /// it, whoever reads the other one would take that for all there is.
    fn write_source_anew(&self, lock: &StoreLock, linked: &Linked) -> Result<()> {
        self.write_preparing(lock, &linked.clone().into())?;
        self.write_source(lock, linked)
    }

    /// Changes how a source is used. Where it is and which keys it has never changes. Comments in
    /// a file that has to be written again are lost. A repository takes no reports, so nothing can
    /// be said about them.
    pub fn change_source(&self, name: &Id, change: &SourceChange) -> Result<Added> {
        let lock = self.lock()?;
        self.finish_renames(&lock)?;
        let mut new = self.added(name)?;
        let old = new.preparing().clone();
        let known = self.apps_of(name)?;
        for app in change.apps.keys() {
            if !known.contains(app) && !old.apps.contains_key(app) {
                return Err(Error::not_found(format!(
                    "`{name}` has no app `{app}`, see `rampe releases list`"
                )));
            }
        }
        let mut preparing = old.clone();
        if let Some(new_apps) = change.new_apps {
            for app in known {
                let as_before = old.of(&app);
                preparing.apps.entry(app).or_insert(as_before);
            }
            preparing.new_apps = new_apps;
        }
        let apps = change.apps.iter().map(|(app, what)| (app.clone(), *what));
        preparing.apps.extend(apps);
        preparing.tidy();
        let is_other = preparing != old;
        *new.preparing_mut() = preparing;
        match (&mut new, change.reports) {
            (Added::Server(linked), reports) => {
                let reports = reports.unwrap_or(linked.reports);
                let was = std::mem::replace(&mut linked.reports, reports);
                // One that says in itself what is prepared is written again as it should be.
                if self.read_source(name)?.1 {
                    self.write_source_anew(&lock, linked)?;
                    return Ok(new);
                }
                if was != reports {
                    self.write_source(&lock, linked)?;
                }
            }
            (Added::GitHub(linked), Some(_)) => {
                return Err(Error::invalid(format!(
                    "`{name}` is {} on GitHub, and nobody takes reports there",
                    linked.repository
                )));
            }
            (Added::GitHub(_), None) => {}
        }
        if is_other {
            self.write_preparing(&lock, &new)?;
        }
        Ok(new)
    }

    /// Gives a source another name on this computer. Its releases and its runs go with it. Fails
    /// before it changes anything if the name is taken, if something lies where its releases have
    /// to go, or if something of it runs or is being fetched, because whoever does that knows it by
    /// the old name.
    ///
    /// That takes several steps. A file says so before the first one, and whoever next locks the
    /// store after a crash does the rest.
    pub fn rename_source(&self, from: &Id, to: &Id) -> Result<Linked> {
        let lock = self.lock()?;
        self.finish_renames(&lock)?;
        self.source(from)?;
        self.check_free(to)?;
        self.check_movable(&lock, from, to)?;
        self.note_rename(&lock, RENAME, from, to)?;
        self.finish_rename(&lock)?;
        self.source(to)
    }

    /// Writes down that a rename begins, in this file.
    pub(crate) fn note_rename(
        &self,
        lock: &StoreLock,
        file: &str,
        from: &Id,
        to: &Id,
    ) -> Result<()> {
        let rename = Rename {
            from: from.clone(),
            to: to.clone(),
        };
        let bytes = serde_json::to_vec(&rename)
            .map_err(|e| Error::invalid(format!("can't write {file}: {e}")))?;
        self.replace(lock, &self.root().join(file), &bytes)
    }

    /// Whether the releases of `from` can go where those of `to` belong, which is no source.
    pub(crate) fn check_movable(&self, lock: &StoreLock, from: &Id, to: &Id) -> Result<()> {
        let refs = self.release_refs()?;
        // Of a source that was removed while something crashed. No key counts for these now, and
        // the one of this source must not start to.
        if refs.iter().any(|r| r.source == *to) {
            return Err(Error::invalid(format!(
                "there are still releases of an earlier source `{to}`. Choose another name, or remove them with `rampe releases remove`"
            )));
        }
        self.clear_name(lock, to)?;
        let mut live = self.live_releases()?;
        live.retain(|r| r.source == *from);
        for release in refs.into_iter().filter(|r| r.source == *from) {
            if self.is_leased(lock, &release)? {
                live.insert(release);
            }
        }
        if let Some(release) = live.first() {
            return Err(Error::busy(format!(
                "`{from}` can't be renamed now, {release} is running or being fetched"
            )));
        }
        Ok(())
    }

    pub(crate) fn is_renaming(&self) -> bool {
        let journals = [RENAME, REPOSITORY_RENAME];
        journals.iter().any(|name| self.root().join(name).exists())
    }

    /// Removes what is nobody's from where a source with this name will have its things, and fails
    /// if something else is there. No source may have the name.
    fn clear_name(&self, lock: &StoreLock, name: &Id) -> Result<()> {
        let releases = self.releases_of(name);
        // What a crash left while a source was removed.
        self.forget_removed(lock, name, &|_, _| false)?;
        // Removing releases leaves the directories that they were in.
        files::remove_empty(&releases);
        if let Some(path) = files::first_in(&releases) {
            return Err(in_the_way(&path));
        }
        // What was allowed and prepared of a source that is gone, and what read it.
        self.forget_building(lock, name)?;
        self.forget_token(lock, name)?;
        let path = self.prepare_path(name);
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e).at(&path),
            _ => Ok(()),
        }
    }

    /// Does what is left of a rename. Each step is done or not, so it can start anywhere.
    ///
    /// Until the source file has its new name all of it can be taken back, and is if a step can't
    /// be done. After that only the runs are left.
    pub(crate) fn finish_rename(&self, lock: &StoreLock) -> Result<()> {
        let path = self.root().join(RENAME);
        let bytes = match fs::read(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other.at(&path)?,
        };
        let done = || {
            fs::remove_file(&path).at(&path)?;
            files::sync_dir(self.root())
        };
        // It is written in one step. So one that can't be read is nobody's rename.
        let Ok(Rename { from, to }) = serde_json::from_slice(&bytes) else {
            return done();
        };
        if self.has_source(&from)?
            && let Err(e) = self.move_source(&from, &to)
        {
            self.move_back(&from, &to)?;
            done()?;
            return Err(e);
        }
        match self.source(&to) {
            Ok(linked) => self.rename_runs(lock, &from, &linked.into())?,
            // Somebody removed it by hand.
            Err(e) if e.kind == Kind::NotFound => {}
            Err(e) => return Err(e),
        }
        done()
    }

    /// The source file goes last. Until then its releases have no key and are refused.
    fn move_source(&self, from: &Id, to: &Id) -> Result<()> {
        if self.has_source(to)? {
            return Err(in_the_way(&self.source_path(to)));
        }
        files::remove_empty(&self.releases_of(to));
        move_once(&self.releases_of(from), &self.releases_of(to))?;
        move_once(&self.prepare_path(from), &self.prepare_path(to))?;
        move_once(&self.building_path(from), &self.building_path(to))?;
        move_once(&self.source_path(from), &self.source_path(to))
    }

    /// Takes back what was moved. What is still in its place wasn't.
    pub(crate) fn move_back(&self, from: &Id, to: &Id) -> Result<()> {
        for path in [Self::releases_of, Self::prepare_path, Self::building_path] {
            let (old, new) = (path(self, from), path(self, to));
            if !old.exists() {
                move_once(&new, &old)?;
            }
        }
        Ok(())
    }

    /// All build servers, by name.
    pub fn sources(&self) -> Result<Vec<Linked>> {
        let names = self.source_names()?;
        names.iter().map(|name| self.source(name)).collect()
    }

    fn source_names(&self) -> Result<Vec<Id>> {
        let names = files::names(&self.root().join("sources"))?;
        let ids = names
            .iter()
            .filter_map(|n| n.strip_suffix(".toml")?.parse().ok());
        Ok(ids.collect())
    }

    pub fn source(&self, name: &Id) -> Result<Linked> {
        Ok(self.read_source(name)?.0)
    }

    /// Also says whether what is prepared was still in the source file.
    fn read_source(&self, name: &Id) -> Result<(Linked, bool)> {
        let path = self.source_path(name);
        if !files::is_there(&path)? {
            return Err(Error::not_found(format!(
                "there is no source `{name}`, see `rampe source list`"
            )));
        }
        let bad = |e: String| Error::invalid(format!("{}: {e}", path.display()));
        let text = files::read_small(&path, LARGEST_FILE)?;
        let file: SourceFile =
            toml::from_str(&String::from_utf8_lossy(&text)).map_err(|e| bad(e.to_string()))?;
        let keys = file
            .keys
            .iter()
            .map(|key| key.parse())
            .collect::<Result<_>>();
        let mut linked = Linked {
            name: name.clone(),
            url: file.url,
            reports: file.reports,
            preparing: Preparing::default(),
            keys: keys.map_err(|e| bad(e.message))?,
        };
        let is_old = file.prepare_new_apps.is_some() || file.prepare.is_some();
        linked.preparing = match is_old {
            true => Preparing {
                new_apps: file.prepare_new_apps.unwrap_or_default(),
                apps: file.prepare.unwrap_or_default(),
            },
            false => self.preparing_of(&linked.clone().into()),
        };
        Ok((linked, is_old))
    }

    /// Nothing if the file is about another source or can't be read, for example because a newer
    /// Rampe wrote it. Then nothing is prepared, and everything else about the source works.
    pub(crate) fn preparing_of(&self, source: &Added) -> Preparing {
        let read = || -> Option<PrepareFile> {
            let text = files::read_small(&self.prepare_path(source.name()), LARGEST_FILE).ok()?;
            toml::from_str(std::str::from_utf8(&text).ok()?).ok()
        };
        let Some(file) = read() else {
            return Preparing::default();
        };
        let preparing = Preparing {
            new_apps: file.new_apps,
            apps: file.apps.clone(),
        };
        match file == PrepareFile::of(source, preparing.clone()) {
            true => preparing,
            false => Preparing::default(),
        }
    }

    /// Whether there is a file about a build server with this name.
    pub(crate) fn has_source(&self, name: &Id) -> Result<bool> {
        files::is_there(&self.source_path(name))
    }

    /// Forgets a source with its key and its releases. Its runs stay. Fails before it changes
    /// anything if a release is pinned or in use.
    pub fn remove_source(&self, name: &Id) -> Result<()> {
        let lock = self.lock()?;
        self.finish_rename(&lock)?;
        self.source(name)?;
        self.forget_source(&lock, name, &self.source_path(name))
    }

    /// Removes the file of a source and all that was here because of it, except for its runs.
    pub(crate) fn forget_source(&self, lock: &StoreLock, name: &Id, file: &Path) -> Result<()> {
        let mut releases = self.release_refs()?;
        releases.retain(|r| r.source == *name);
        for release in &releases {
            self.check_removable(lock, release)?;
        }
        // A repository that a build server has hidden is there again after this, with its token.
        let is_hiding = self.has_source(name)? && self.has_repository(name)?;
        // First, so that nothing is allowed for whoever has the name after a crash.
        self.forget_building(lock, name)?;
        if !is_hiding {
            self.forget_token(lock, name)?;
        }
        for path in [file, &self.prepare_path(name)] {
            match fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e).at(path),
                _ => {}
            }
        }
        // Under the same lock, or they could be those of another server that got the name.
        for release in &releases {
            self.remove_release(lock, release)?;
        }
        // Without the file of the source, nobody could tell what that had for its releases.
        self.discard_strays(lock)?;
        // Whoever adds one with this name again starts anew.
        self.forget_removed(lock, name, &|_, _| false)
    }

    /// What this store has from a source, without any network. A source that isn't known any more
    /// has no trusted key, so all of its releases are refused.
    pub fn trusted(&self, name: &Id) -> Result<TrustedSource> {
        if name.as_str() == Store::LOCAL {
            return TrustedSource::local(self);
        }
        let directory = Directory::new(self.root(), name.clone());
        match self.added(name) {
            Ok(added) => {
                let repository = added.repository().cloned();
                let directory = directory.only_from(repository.clone());
                let source = TrustedSource::new(name.clone(), added.keys().into(), directory);
                Ok(match repository {
                    Some(repository) => source.in_repository(repository),
                    None => source,
                })
            }
            // A file about a repository that can't be read is no reason to stop anything else.
            Err(e) if e.kind == Kind::NotFound || matches!(self.has_source(name), Ok(false)) => {
                Ok(TrustedSource::new(name.clone(), Vec::new(), directory))
            }
            Err(e) => Err(e),
        }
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
