//! The GitHub repositories whose signed releases this store trusts, and the keys pinned for them.
//!
//! Each is a file `github/<name>.toml`, and never in `sources/`: an older Rampe reads everything
//! there and refuses the whole store for a file that it doesn't know. It doesn't look in here, and
//! so it can give the name of a repository to a build server. Then the build server has it, and
//! the repository counts for nothing until the name is free again.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::github::{GitHub, Repository};
use crate::keys::PublicKey;
use crate::link::ServerUrl;
use crate::linked::{LARGEST_FILE, Linked, Preparing, Rename, move_once};
use crate::model::Id;
use crate::server::Patience;
use crate::source::TrustedSource;
use crate::store::{Store, StoreLock};

/// The steps of renaming a repository, from the first to the last. Not in the `rename.json` of
/// build servers: an older Rampe would find nothing to do there and remove it half done.
pub(crate) const REPOSITORY_RENAME: &str = "github/rename.json";

/// Beside `release.json` and `run.json`: the repository that the release came from. A build server
/// and a repository can have the same key, so the key alone doesn't tell. An older Rampe leaves the
/// file alone, also where it writes `run.json` again without what it doesn't know.
const ORIGIN: &str = "repository";

/// The repository that a release or a run in this directory is from, if it is one. Fails if that
/// is said and can't be read, so that it never passes for something else.
pub(crate) fn origin_of(dir: &Path) -> Result<Option<Repository>> {
    let path = dir.join(ORIGIN);
    let bytes = match fs::read(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other.at(&path)?,
    };
    let text = String::from_utf8_lossy(&bytes);
    let repository = text.trim_end().parse();
    repository
        .map(Some)
        .map_err(|e: Error| Error::refused(format!("{}: {e}", path.display())))
}

pub(crate) fn write_origin(dir: &Path, repository: Option<&Repository>) -> Result<()> {
    let path = dir.join(ORIGIN);
    match repository {
        Some(repository) => files::replace(&path, format!("{repository}\n").as_bytes()),
        None => match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e).at(&path),
            _ => Ok(()),
        },
    }
}

/// A repository that somebody added to this store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedRepository {
    pub name: Id,
    pub repository: Repository,
    /// GitHub's own address, or that of a test.
    pub api: ServerUrl,
    /// Pinned when it was added. Nothing that GitHub says changes them.
    pub keys: Vec<PublicKey>,
    pub preparing: Preparing,
}

impl LinkedRepository {
    pub fn new(name: Id, repository: Repository, keys: Vec<PublicKey>) -> Self {
        LinkedRepository {
            name,
            repository,
            api: ServerUrl::github(),
            keys,
            preparing: Preparing::default(),
        }
    }

    /// Whether it is the same repository at the same address with the same keys under the same
    /// name, however it is used.
    pub fn is_same_repository(&self, other: &LinkedRepository) -> bool {
        (&self.name, &self.repository, &self.api, &self.keys)
            == (&other.name, &other.repository, &other.api, &other.keys)
    }

    /// The repository itself, over the network, with the token that this store has for it.
    pub fn online(&self, store: &Store) -> TrustedSource {
        self.online_with(store, Patience::default())
    }

    pub fn online_with(&self, store: &Store, patience: Patience) -> TrustedSource {
        self.through(&Arc::new(GitHub::new(store, self, patience)))
    }

    pub(crate) fn through(&self, github: &Arc<GitHub>) -> TrustedSource {
        TrustedSource::new(self.name.clone(), self.keys.clone(), github.clone())
            .in_repository(self.repository.clone())
    }
}

/// `github/<name>.toml`. What it says and this version doesn't know could be what makes it safe, so
/// that switches the source off. It switches off nothing else.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepositoryFile {
    repository: Repository,
    api: ServerUrl,
    keys: Vec<String>,
}

/// A source that somebody added to this store, of either kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Added {
    Server(Linked),
    GitHub(LinkedRepository),
}

impl From<Linked> for Added {
    fn from(linked: Linked) -> Self {
        Added::Server(linked)
    }
}

impl From<LinkedRepository> for Added {
    fn from(linked: LinkedRepository) -> Self {
        Added::GitHub(linked)
    }
}

impl Added {
    pub fn name(&self) -> &Id {
        match self {
            Added::Server(linked) => &linked.name,
            Added::GitHub(linked) => &linked.name,
        }
    }

    pub fn keys(&self) -> &[PublicKey] {
        match self {
            Added::Server(linked) => &linked.keys,
            Added::GitHub(linked) => &linked.keys,
        }
    }

    pub fn preparing(&self) -> &Preparing {
        match self {
            Added::Server(linked) => &linked.preparing,
            Added::GitHub(linked) => &linked.preparing,
        }
    }

    pub(crate) fn preparing_mut(&mut self) -> &mut Preparing {
        match self {
            Added::Server(linked) => &mut linked.preparing,
            Added::GitHub(linked) => &mut linked.preparing,
        }
    }

    pub fn repository(&self) -> Option<&Repository> {
        match self {
            Added::Server(_) => None,
            Added::GitHub(linked) => Some(&linked.repository),
        }
    }

    /// The source itself, over the network. The store has the token of a private repository.
    pub fn online(&self, store: &Store) -> TrustedSource {
        match self {
            Added::Server(linked) => linked.online(),
            Added::GitHub(linked) => linked.online(store),
        }
    }

    /// Whether it is the same place with the same keys under the same name, however it is used.
    pub fn is_same(&self, other: &Added) -> bool {
        match (self, other) {
            (Added::Server(one), Added::Server(other)) => one.is_same_server(other),
            (Added::GitHub(one), Added::GitHub(other)) => one.is_same_repository(other),
            _ => false,
        }
    }
}

/// A file about a repository, also one that counts for nothing.
#[derive(Clone, Debug)]
pub struct KnownRepository {
    pub name: Id,
    /// Nothing if the file can't be read.
    pub linked: Option<LinkedRepository>,
    /// Why it counts for nothing now.
    pub problem: Option<String>,
}

impl Store {
    fn repository_path(&self, name: &Id) -> PathBuf {
        self.root().join("github").join(format!("{name}.toml"))
    }

    /// Whether there is a file about a repository with this name, whatever is in it.
    pub(crate) fn has_repository(&self, name: &Id) -> Result<bool> {
        files::is_there(&self.repository_path(name))
    }

    /// The source with this name.
    pub fn added(&self, name: &Id) -> Result<Added> {
        // First, because an older Rampe can have given it the name of a repository.
        match self.source(name) {
            Err(e) if e.kind == Kind::NotFound => match self.has_repository(name)? {
                true => Ok(self.read_repository(name)?.into()),
                false => Err(e),
            },
            other => Ok(other?.into()),
        }
    }

    /// Where the files of a release are that aren't here yet. What was published here is here.
    pub fn online(&self, name: &Id) -> Result<TrustedSource> {
        match name.as_str() {
            Store::LOCAL => self.trusted(name),
            _ => Ok(self.added(name)?.online(self)),
        }
    }

    /// All sources that count, by name.
    pub fn all_added(&self) -> Result<Vec<Added>> {
        let mut all: Vec<Added> = self.sources()?.into_iter().map(Added::from).collect();
        let repositories = self.repositories()?.into_iter();
        let counting = repositories.filter(|known| known.problem.is_none());
        all.extend(counting.filter_map(|known| known.linked).map(Added::from));
        all.sort_by(|a, b| a.name().cmp(b.name()));
        Ok(all)
    }

    /// Whether this source is still here under its name. If not, whatever is said there now is
    /// about nothing in this store. One that can't be read is not gone.
    pub fn still_has_added(&self, source: &Added) -> bool {
        match self.added(source.name()) {
            Ok(now) => now.is_same(source),
            Err(e) => e.kind != Kind::NotFound,
        }
    }

    /// All files about repositories, by name.
    pub fn repositories(&self) -> Result<Vec<KnownRepository>> {
        let names = files::names(&self.root().join("github"))?;
        let ids = names
            .iter()
            .filter_map(|n| n.strip_suffix(".toml")?.parse::<Id>().ok());
        let known = ids.map(|name| -> Result<_> {
            let (linked, mut problem) = match self.read_repository(&name) {
                Ok(linked) => (Some(linked), None),
                Err(e) => (None, Some(e.message)),
            };
            if self.has_source(&name)? {
                problem = Some(format!(
                    "a build server has the name `{name}` now, so this counts for nothing. Rename the build server with `rampe source rename {name} NEW_NAME`"
                ));
            }
            Ok(KnownRepository {
                name,
                linked,
                problem,
            })
        });
        known.collect()
    }

    fn read_repository(&self, name: &Id) -> Result<LinkedRepository> {
        let path = self.repository_path(name);
        let bad = |e: String| Error::invalid(format!("{}: {e}", path.display()));
        let text = files::read_small(&path, LARGEST_FILE)?;
        let text = std::str::from_utf8(&text).map_err(|e| bad(e.to_string()))?;
        let file: RepositoryFile = toml::from_str(text).map_err(|e| bad(e.to_string()))?;
        let keys = file.keys.iter().map(|key| key.parse());
        let keys: Vec<PublicKey> = keys.collect::<Result<_>>().map_err(|e| bad(e.message))?;
        if keys.is_empty() {
            return Err(bad("it names no key".into()));
        }
        let mut linked = LinkedRepository {
            name: name.clone(),
            repository: file.repository,
            api: file.api,
            keys,
            preparing: Preparing::default(),
        };
        linked.preparing = self.preparing_of(&linked.clone().into());
        Ok(linked)
    }

    /// Trusts the signed releases in a repository from now on.
    pub fn add_repository(&self, linked: &LinkedRepository) -> Result<()> {
        if linked.keys.is_empty() {
            return Err(Error::invalid(
                "a repository can't be trusted without a key",
            ));
        }
        let lock = self.lock()?;
        self.finish_renames(&lock)?;
        self.check_free(&linked.name)?;
        let dir = self.root().join("github");
        fs::create_dir_all(&dir).at(&dir)?;
        self.forget_removed(&lock, &linked.name, &|_, _| false)?;
        self.forget_building(&lock, &linked.name)?;
        self.forget_token(&lock, &linked.name)?;
        self.write_preparing(&lock, &linked.clone().into())?;
        let file = RepositoryFile {
            repository: linked.repository.clone(),
            api: linked.api.clone(),
            keys: linked.keys.iter().map(ToString::to_string).collect(),
        };
        self.write_toml(&lock, &self.repository_path(&linked.name), &file)
    }

    /// Forgets the source with this name, its key and its releases. Its runs stay. A build server
    /// goes before a repository whose name it has taken.
    pub fn remove_added(&self, name: &Id) -> Result<()> {
        if self.has_source(name)? || !self.has_repository(name)? {
            return self.remove_source(name);
        }
        self.remove_repository(name)
    }

    /// The same for a repository only. Whoever asked about that means no build server that has
    /// taken its name since.
    pub fn remove_repository(&self, name: &Id) -> Result<()> {
        let lock = self.lock()?;
        self.finish_repository_rename(&lock)?;
        if self.has_source(name)? || !self.has_repository(name)? {
            return Err(crate::linked::gone(name));
        }
        self.forget_source(&lock, name, &self.repository_path(name))
    }

    /// Gives a source of either kind another name on this computer, see
    /// [`rename_source`](Store::rename_source).
    pub fn rename_added(&self, from: &Id, to: &Id) -> Result<Added> {
        if self.has_source(from)? || !self.has_repository(from)? {
            return Ok(self.rename_source(from, to)?.into());
        }
        self.rename_repository(from, to)
    }

    /// The same for a repository only, see [`remove_repository`](Store::remove_repository).
    pub fn rename_repository(&self, from: &Id, to: &Id) -> Result<Added> {
        let lock = self.lock()?;
        self.finish_renames(&lock)?;
        let Added::GitHub(_) = self.added(from)? else {
            return Err(crate::linked::gone(from));
        };
        self.check_free(to)?;
        self.check_movable(&lock, from, to)?;
        self.note_rename(&lock, REPOSITORY_RENAME, from, to)?;
        self.finish_repository_rename(&lock)?;
        self.added(to)
    }

    /// Does what is left of renaming a repository. Each step is done or not, so it can start
    /// anywhere. The file about it goes after its releases, and the runs go last.
    ///
    /// Since it began, an older Rampe can have given either name to a build server.
    pub(crate) fn finish_repository_rename(&self, lock: &StoreLock) -> Result<()> {
        let path = self.root().join(REPOSITORY_RENAME);
        let bytes = match fs::read(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other.at(&path)?,
        };
        let done = || {
            fs::remove_file(&path).at(&path)?;
            files::sync_dir(&self.root().join("github"))
        };
        let Ok(Rename { from, to }) = serde_json::from_slice(&bytes) else {
            return done();
        };
        if self.has_repository(&from)? {
            // It keeps its old name. Releases that were moved already are where that server has its
            // own. Its key decides about them, and the next sync brings them back to their place.
            if self.has_source(&to)? {
                self.return_token(&from, &to)?;
                return done();
            }
            if let Err(e) = self.move_repository(&from, &to) {
                self.return_token(&from, &to)?;
                if !self.has_source(&from)? {
                    self.move_back(&from, &to)?;
                }
                done()?;
                return Err(e);
            }
        }
        // Also if a build server has the name now: the runs belong to the repository all the same,
        // and each of them says so. One that can't be read has none that could be told.
        if self.has_repository(&to)?
            && let Ok(linked) = self.read_repository(&to)
        {
            self.rename_runs(lock, &from, &linked.into())?;
        }
        done()
    }

    fn move_repository(&self, from: &Id, to: &Id) -> Result<()> {
        // Only a repository has one, so it is this one's also if a build server has a name of it.
        move_once(&self.token_path(from), &self.token_path(to))?;
        // What lies there now is that of a build server, if one has the old name.
        if !self.has_source(from)? {
            files::remove_empty(&self.releases_of(to));
            move_once(&self.releases_of(from), &self.releases_of(to))?;
            move_once(&self.prepare_path(from), &self.prepare_path(to))?;
            move_once(&self.building_path(from), &self.building_path(to))?;
        }
        move_once(&self.repository_path(from), &self.repository_path(to))
    }

    /// Takes back that a token was moved, for a repository that keeps its name.
    fn return_token(&self, from: &Id, to: &Id) -> Result<()> {
        match self.token_path(from).exists() {
            true => Ok(()),
            false => move_once(&self.token_path(to), &self.token_path(from)),
        }
    }
}
