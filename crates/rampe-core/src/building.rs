//! Whether releases of a source may be built on this computer, and started after that.
//!
//! A person allows it for one source at a time, and that is a file `building/<name>.toml`. It is
//! there only while it is allowed, and says for which address or repository and for which keys. So
//! another source that gets the name later has no permission from it, also if an older Rampe gave
//! it the name and doesn't know the file. A file that can't be read allows nothing.
//!
//! It outlasts one thing: an older Rampe leaves it here when it removes the source. If the same
//! address or repository gets the same name with the same keys again, also from an older Rampe, it
//! is allowed without a question. When this version removes or adds a source, the file goes.

use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::github::Repository;
use crate::keys::PublicKey;
use crate::link::ServerUrl;
use crate::linked::{LARGEST_FILE, gone};
use crate::model::Id;
use crate::release::Release;
use crate::repositories::Added;
use crate::source::TrustedSource;
use crate::store::{ReleaseRef, Store, StoreLock};

/// `building/<name>.toml`. What this version doesn't know in it could be what limits it, so then
/// it allows nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildingFile {
    /// Of a build server. What was published on this computer has neither this nor the next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<ServerUrl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repository: Option<Repository>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api: Option<ServerUrl>,
    keys: Vec<String>,
}

fn texts(keys: &[PublicKey]) -> Vec<String> {
    keys.iter().map(ToString::to_string).collect()
}

/// What a person has to agree to before anything of a source is built here. Made from the source as
/// it is now, and good for nothing once that is another one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildingQuestion {
    source: Id,
    about: BuildingFile,
    /// Whether what a failed build printed goes back to the source.
    reports: bool,
}

impl BuildingQuestion {
    pub fn source(&self) -> &Id {
        &self.source
    }

    /// The same if somebody changes in one go whether reports are sent.
    pub fn with_reports(self, reports: bool) -> Self {
        let reports = reports && self.about.url.is_some();
        BuildingQuestion { reports, ..self }
    }

    /// What it means, in full. Whoever asks shows all of it. Each line is a paragraph.
    pub fn text(&self) -> String {
        let name = &self.source;
        let (whose, only, key) = match name.as_str() {
            Store::LOCAL => (
                "releases that were published here".to_owned(),
                "these".to_owned(),
                "your",
            ),
            _ => (format!("releases of `{name}`"), format!("`{name}`"), "its"),
        };
        let mut text = format!(
            "This lets Rampe build {whose} on this computer and start what was built. Both run programs from the release, and programs that are on this computer already, with all your rights: they can read, change and send anything that you can.\n\
             Rampe makes sure that this happens only for {only}, only with source that is signed with {key} key, and only when you ask for it or something that acts for you does. It doesn't check what these programs do, and it doesn't hold them back.\n\
             Taking this back stops new builds and starts. It doesn't end what is running, and it doesn't undo what ran."
        );
        if self.reports {
            text += &format!(
                "\nIf a build fails, what it printed goes back to `{name}`. That often has paths of this computer in it, and can have more."
            );
        }
        text
    }
}

/// Which source it was that somebody trusted a release from.
#[derive(Clone, Debug)]
pub(crate) struct Trust {
    source: Id,
    keys: Vec<PublicKey>,
    repository: Option<Repository>,
}

impl Trust {
    /// Fails if the release isn't one that this source vouches for.
    pub fn of(source: &TrustedSource, release: &Release) -> Result<Self> {
        let is_its = source.id() == release.source()
            && source.repository() == release.repository()
            && source.keys().contains(release.key());
        if !is_its {
            return Err(Error::refused(format!(
                "{} is not from the source `{}` as it is now",
                ReleaseRef::from(release),
                source.id()
            )));
        }
        Ok(Trust {
            source: source.id().clone(),
            keys: source.keys().to_vec(),
            repository: source.repository().cloned(),
        })
    }
}

impl Store {
    pub(crate) fn building_path(&self, name: &Id) -> PathBuf {
        self.root().join("building").join(format!("{name}.toml"))
    }

    /// What a permission for this source has to say, as the source is now.
    fn building_file(&self, name: &Id) -> Result<BuildingFile> {
        let mut file = BuildingFile {
            url: None,
            repository: None,
            api: None,
            keys: Vec::new(),
        };
        if name.as_str() == Store::LOCAL {
            file.keys = texts(&[self.public_key()?]);
            return Ok(file);
        }
        let added = self.added(name)?;
        file.keys = texts(added.keys());
        match added {
            Added::Server(linked) => file.url = Some(linked.url),
            Added::GitHub(linked) => {
                file.repository = Some(linked.repository);
                file.api = Some(linked.api);
            }
        }
        Ok(file)
    }

    /// Whether somebody allowed to build releases of this source here, and to start what that made.
    /// Whoever does one of these asks again with the store locked.
    pub fn allows_building(&self, name: &Id) -> bool {
        let read = || -> Option<BuildingFile> {
            let text = files::read_small(&self.building_path(name), LARGEST_FILE).ok()?;
            toml::from_str(std::str::from_utf8(&text).ok()?).ok()
        };
        // Most sources have none, and then there is no reason to read anything else.
        read().is_some_and(|said| self.building_file(name).is_ok_and(|now| now == said))
    }

    /// Fails unless building is allowed at this moment for the source that a release was trusted
    /// from. It may have been removed or renamed since then, or another one may have its name.
    pub(crate) fn check_building(&self, _lock: &StoreLock, trust: &Trust) -> Result<()> {
        let name = &trust.source;
        self.check_same_source(name, &trust.keys, trust.repository.as_ref())?;
        // That says nothing about this computer's own key, which could be a new one.
        if self.allows_building(name) && self.building_file(name)?.keys == texts(&trust.keys) {
            return Ok(());
        }
        Err(Error::unavailable(format!(
            "building isn't allowed for the releases of `{name}`, and neither is starting what was built from them. `rampe source set {name} --build on` says what that means and asks"
        )))
    }

    /// What identifies a source, whatever its name is on this computer: its address or repository,
    /// and its keys. What was published here has only its key. In a form to make a hash of.
    pub(crate) fn place_of(&self, name: &Id) -> Result<String> {
        let BuildingFile {
            url,
            repository,
            api,
            keys,
        } = self.building_file(name)?;
        serde_json::to_string(&(url, repository, api, keys))
            .map_err(|e| Error::new(Kind::Io, format!("can't write what `{name}` is: {e}")))
    }

    /// The question to ask before [`allow_building`](Store::allow_building).
    pub fn building_question(&self, name: &Id) -> Result<BuildingQuestion> {
        let about = self.building_file(name)?;
        let reports = about.url.is_some() && self.source(name)?.reports;
        Ok(BuildingQuestion {
            source: name.clone(),
            about,
            reports,
        })
    }

    /// Allows what somebody has just agreed to. Fails if the source is another one by now. Returns
    /// whether that is new.
    pub fn allow_building(&self, agreed: &BuildingQuestion) -> Result<bool> {
        let name = &agreed.source;
        let lock = self.lock()?;
        self.finish_renames(&lock)?;
        match self.building_file(name) {
            Ok(now) if now == agreed.about => {}
            Err(e) if e.kind != Kind::NotFound => return Err(e),
            _ => return Err(gone(name)),
        }
        if self.allows_building(name) {
            return Ok(false);
        }
        let dir = self.root().join("building");
        fs::create_dir_all(&dir).at(&dir)?;
        self.write_toml(&lock, &self.building_path(name), &agreed.about)?;
        Ok(true)
    }

    /// Takes the permission back. What was built stays until its release goes, and can't be started.
    /// Returns whether there was one.
    pub fn forbid_building(&self, name: &Id) -> Result<bool> {
        let lock = self.lock()?;
        self.finish_renames(&lock)?;
        if name.as_str() != Store::LOCAL
            && let Err(e) = self.added(name)
            && e.kind == Kind::NotFound
        {
            return Err(e);
        }
        let was = self.allows_building(name);
        self.forget_building(&lock, name)?;
        Ok(was)
    }

    pub(crate) fn forget_building(&self, _lock: &StoreLock, name: &Id) -> Result<()> {
        let path = self.building_path(name);
        match fs::remove_file(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).at(&path),
            // A power cut must not bring it back.
            Ok(()) => path.parent().map_or(Ok(()), files::sync_dir),
        }
    }
}
