//! Files that git doesn't have, from the build of a verified release.
//!
//! They are compiled from files of the repository. So a release fits if its commit has the same as
//! the worktree at the paths that the manifest names, whatever else is different.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{At, Error, Kind, Misfit, NoFit, Result};
use crate::files as disk;
use crate::git::{self, Content};
use crate::manifest::{CheckoutFile, Manifest};
use crate::model::{PlainPath, Target, size_text};
use crate::release::Release;
use crate::source::Listing;
use crate::store::{ReleaseRef, State as ReleaseState};

use super::git::{Patience, text};
use super::open::Offered;
use super::tree::{State, Tree, is_ancestor, shown};
use super::{gone, is_commit, there};

/// So many of the newest releases are asked for at the remote if their commits aren't here.
const MOST_ASKED: usize = 5;

/// How many releases are looked at to find the nearest.
const MOST_COMPARED: usize = 50;

/// How well a file fits to the worktree that it is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Fit {
    /// Its release was made from the same files.
    Same,
    /// The same as far as the commit says. The release was made with changes that nobody has
    /// committed.
    Uncommitted,
    /// It was made from something else, and somebody wanted it anyway.
    Other,
}

/// A file from a release in a worktree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placed {
    pub release: ReleaseRef,
    /// Where it was in the build. The manifest can name another file since.
    #[serde(default)]
    pub from: String,
    pub fit: Fit,
    pub sha256: String,
    /// What git calls the files that it was made from.
    #[serde(default)]
    pub made_from: Vec<String>,
    /// How the manifest of its commit says that it is made, as a [key](crate::manifest::Recipe).
    /// Nothing if that couldn't be read, or an older Rampe has put it there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<String>,
}

/// A file that is about to be put in place.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Placing {
    to: String,
    /// Next to it, until all of it is there.
    new: PathBuf,
    file: Placed,
}

/// A release that has the build that is needed.
struct Candidate {
    release: Release,
    commit: String,
    dirty: bool,
    ready: bool,
}

/// One of the releases that a file can come from.
struct Fitting {
    candidate: Candidate,
    fit: Fit,
    /// How its manifest says that the file is made.
    recipe: Option<String>,
    /// The worktree's manifest says the same.
    is_alike: bool,
}

/// Where a file goes, and what is there.
struct Spot<'a> {
    to: &'a PlainPath,
    /// What the worktree has at the paths that it is made from.
    content: Option<&'a Content>,
    /// The release that the one is from that is there.
    here: Option<&'a ReleaseRef>,
    /// That one was made from the same.
    fits: bool,
}

/// The files of a release were cleaned up.
struct Expired;

/// That no release has a file that fits.
struct Nothing {
    why: NoFit,
    /// The same in words, for a terminal.
    words: String,
    nearest: Option<Candidate>,
}

pub(super) fn hash_of(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        _ => return Ok(None),
    }
    let mut hash = Sha256::new();
    let mut file = File::open(path).at(path)?;
    let mut buffer = vec![0; 128 * 1024];
    loop {
        match file.read(&mut buffer).at(path)? {
            0 => return Ok(Some(hex::encode(hash.finalize()))),
            read => hash.update(&buffer[..read]),
        }
    }
}

/// What is opened once new commits are there.
#[derive(Clone, Copy)]
pub(super) struct Opens<'a> {
    pub release: &'a Release,
    pub anyway: bool,
}

impl Spot<'_> {
    fn made_from(&self) -> Vec<String> {
        self.content
            .into_iter()
            .flatten()
            .flatten()
            .cloned()
            .collect()
    }
}

impl Tree<'_> {
    /// Puts everything in place that the manifest says for this platform, if it isn't there.
    /// `anyway` also takes what was made from something else, or does without. If a release is
    /// opened, its own build comes before all others. Returns what a person should know about it.
    pub fn place_files(
        &mut self,
        manifest: &Manifest,
        state: &State,
        anyway: bool,
        opened: Option<&Release>,
        offered: &Offered<'_>,
        patience: Patience<'_>,
    ) -> Result<Vec<String>> {
        let target = Target::current();
        let checkout = manifest.checkout.iter();
        let files: Vec<_> = checkout
            .flat_map(|c| &c.files)
            .filter(|f| f.target == target)
            .collect();
        let mut remarks = Vec::new();
        let mut listing = None;
        for file in files {
            let to = PlainPath::try_from(&file.to)?;
            self.check_target(&to, patience)?;
            let here = self.dir().join(to.as_path());
            let hash = hash_of(&here)?;
            let placed = self.record.placed.get(to.as_str()).cloned();
            if hash.is_some() && hash != placed.as_ref().map(|placed| placed.sha256.clone()) {
                self.record.placed.remove(to.as_str());
                self.save()?;
                remarks.push(format!(
                    "{to} is there and not from a release, so it stays. Remove it to get the one that fits"
                ));
                continue;
            }
            let content = self.content_of(file, state, patience)?;
            let wanted = manifest.recipe(file).map(|recipe| recipe.key());
            let here = placed.filter(|p| hash.is_some() && p.from == file.from.as_str());
            // It was made from the same, as far as the paths in the manifest say.
            let fits = here.as_ref().is_some_and(|here| {
                let content = content.as_ref();
                here.fit == Fit::Same
                    && content.is_some_and(|c| here.made_from.iter().eq(c.iter().flatten()))
            });
            let is_alike = fits && here.as_ref().is_some_and(|here| here.recipe == wanted);
            let own = match (opened, &content) {
                (Some(release), Some(content)) => {
                    self.own_build(release, file, content, wanted.as_ref(), patience)?
                }
                _ => None,
            };
            let is_own = |here: &Placed| {
                own.as_ref()
                    .is_none_or(|own| ReleaseRef::from(&own.candidate.release) == here.release)
            };
            if is_alike && here.as_ref().is_some_and(is_own) {
                continue;
            }
            let listing = match &mut listing {
                Some(listing) => listing,
                None => {
                    let sources = self.projects.store.all_trusted()?;
                    listing.insert(Listing::merged(&sources)?)
                }
            };
            if let (true, Some(here), Some(own)) = (is_alike, &here, &own)
                && self.is_of_a_later(here, &own.candidate.release, listing, patience)?
            {
                continue;
            }
            let found = self.choose(manifest, file, content.as_ref(), listing, patience)?;
            let mut fitting = match (found, &own) {
                (Ok(found), _) => found,
                (Err(_), Some(_)) => Vec::new(),
                (Err(Nothing { words, nearest, .. }), None) if anyway => {
                    let Some(nearest) = nearest else {
                        remarks.push(format!("{to} is missing or old: {words}"));
                        continue;
                    };
                    let name = ReleaseRef::from(&nearest.release);
                    remarks.push(format!(
                        "{to} is from {name}, which was made from something else: {words}"
                    ));
                    vec![Fitting {
                        candidate: nearest,
                        fit: Fit::Other,
                        recipe: None,
                        is_alike: true,
                    }]
                }
                (Err(nothing), None) => return Err(no_fit(file, &to, nothing)?),
            };
            if let Some(own) = own {
                let is_other = |f: &Fitting| {
                    ReleaseRef::from(&f.candidate.release)
                        != ReleaseRef::from(&own.candidate.release)
                };
                fitting.retain(is_other);
                fitting.insert(0, own);
            }
            let spot = Spot {
                to: &to,
                content: content.as_ref(),
                here: here.as_ref().map(|here| &here.release),
                fits,
            };
            remarks.extend(self.use_best(file, &spot, fitting, offered, patience)?);
        }
        Ok(remarks)
    }

    /// Whether [`place_files`](Tree::place_files) would find something for everything once the
    /// folder is at this commit. It asks no server for a file.
    pub fn check_files(
        &self,
        manifest: &Manifest,
        commit: &str,
        opens: Opens<'_>,
        patience: Patience<'_>,
    ) -> Result<()> {
        if opens.anyway {
            return Ok(());
        }
        let target = Target::current();
        let files = manifest.checkout.iter().flat_map(|c| &c.files);
        let mut listing = None;
        for file in files.filter(|f| f.target == target) {
            let to = PlainPath::try_from(&file.to)?;
            let hash = hash_of(&self.dir().join(to.as_path()))?;
            let placed = self.record.placed.get(to.as_str());
            if hash.is_some() && hash.as_ref() != placed.map(|placed| &placed.sha256) {
                // It is the person's, and stays.
                continue;
            }
            let paths = plain(file)?;
            let content = self.contents(&[commit], &paths, patience)?.remove(commit);
            let content = content.unwrap_or_default();
            check_all_there(file, &paths, &content)?;
            let wanted = manifest.recipe(file).map(|recipe| recipe.key());
            let is_here = |here: &Placed| {
                here.from == file.from.as_str()
                    && here.fit == Fit::Same
                    && here.made_from.iter().eq(content.iter().flatten())
                    && here.recipe == wanted
            };
            if hash.is_some() && placed.is_some_and(is_here) {
                continue;
            }
            let own = self.own_build(opens.release, file, &content, wanted.as_ref(), patience)?;
            if own.is_some() {
                continue;
            }
            let listing = match &mut listing {
                Some(listing) => listing,
                None => {
                    let sources = self.projects.store.all_trusted()?;
                    listing.insert(Listing::merged(&sources)?)
                }
            };
            if let Err(nothing) = self.choose(manifest, file, Some(&content), listing, patience)? {
                return Err(no_fit(file, &to, nothing)?);
            }
        }
        Ok(())
    }

    /// The build of the release that is opened, if the file can come from there.
    fn own_build(
        &self,
        release: &Release,
        file: &CheckoutFile,
        content: &Content,
        wanted: Option<&String>,
        patience: Patience<'_>,
    ) -> Result<Option<Fitting>> {
        let Some(candidate) = self.candidate(release, &file.target).ok().flatten() else {
            return Ok(None);
        };
        // The folder can be further than the release, with something else to compile.
        let commit = candidate.commit.as_str();
        let known = self.contents(&[commit], &plain(file)?, patience)?;
        if candidate.dirty || known.get(commit) != Some(content) {
            return Ok(None);
        }
        let recipe = self.recipes(file, &[commit], patience)?.remove(commit);
        Ok((recipe.as_ref() == wanted).then_some(Fitting {
            candidate,
            fit: Fit::Same,
            recipe,
            is_alike: true,
        }))
    }

    /// Whether a file is from a release that came after the one that is opened, and that is in the
    /// folder too. Opening the older one takes nothing back.
    fn is_of_a_later(
        &self,
        here: &Placed,
        opened: &Release,
        listing: &Listing,
        patience: Patience<'_>,
    ) -> Result<bool> {
        let mut all = listing.releases.iter();
        let Some(of) = all.find(|r| ReleaseRef::from(*r) == here.release) else {
            return Ok(false);
        };
        let commit = of.record().commit.as_ref();
        let Some(commit) = commit.filter(|c| is_commit(&c.id)) else {
            return Ok(false);
        };
        Ok(of.record().created > opened.record().created
            && self.is_in_folder(&commit.id, patience)?)
    }

    /// Whether the folder goes on from a commit. The clone has a `HEAD` too, which is another one.
    fn is_in_folder(&self, commit: &str, patience: Patience<'_>) -> Result<bool> {
        is_ancestor(&self.call(patience), commit, "HEAD")
    }

    /// How the manifests of these commits say that a file is made. Nothing about one that isn't
    /// here or says nothing.
    fn recipes(
        &self,
        file: &CheckoutFile,
        commits: &[&str],
        patience: Patience<'_>,
    ) -> Result<BTreeMap<String, String>> {
        let manifests = self
            .projects
            .manifests(&self.project.name, commits, patience)?;
        let recipes = manifests.into_iter().filter_map(|(commit, manifest)| {
            let recipe = manifest.ok()?.recipe(file)?.key();
            Some((commit, recipe))
        });
        Ok(recipes.collect())
    }

    /// Puts the file there from the first of these that can be had, or leaves the one that is
    /// there. Returns what a person should know about it.
    fn use_best(
        &mut self,
        file: &CheckoutFile,
        spot: &Spot<'_>,
        fitting: Vec<Fitting>,
        offered: &Offered<'_>,
        patience: Patience<'_>,
    ) -> Result<Option<String>> {
        let &Spot { to, here, .. } = spot;
        let other_way = |name: &ReleaseRef| {
            format!(
                "{to} is from {name}, and `[build.{}]` or its `[[checkout.file]]` in the manifest was another one there. No release here was built as this branch says",
                file.target
            )
        };
        let mut missed: Option<(ReleaseRef, Error)> = None;
        let mut is_away = false;
        for found in fitting {
            let name = ReleaseRef::from(&found.candidate.release);
            if here == Some(&name) {
                if let Some(placed) = self.record.placed.get_mut(to.as_str()) {
                    placed.fit = found.fit;
                    placed.made_from = spot.made_from();
                    placed.recipe = found.recipe.clone();
                    self.save()?;
                }
            } else if spot.fits && !found.is_alike {
                // It is no better than the one that is there.
                break;
            } else if is_away && !found.candidate.ready {
                continue;
            } else {
                match self.place(file, spot, &found, offered) {
                    Err(e) if can_be_another(&e) && !has_stopped(offered, patience) => {
                        is_away |= e.kind == Kind::Unreachable;
                        missed.get_or_insert((name, e));
                        continue;
                    }
                    placed => placed?,
                }
            }
            return Ok(match (missed, found.fit) {
                (Some((missed, e)), _) => {
                    Some(format!("{to} is from {name} and not from {missed}: {e}"))
                }
                (_, Fit::Uncommitted) => Some(format!(
                    "{to} is from {name}, which was made with changes that nobody has committed. No other release fits"
                )),
                _ if !found.is_alike => Some(other_way(&name)),
                _ => None,
            });
        }
        match (here.filter(|_| spot.fits), missed) {
            (Some(name), Some((missed, e))) => Ok(Some(format!(
                "{to} is still from {name} and not from {missed}: {e}"
            ))),
            (Some(name), None) => Ok(Some(other_way(name))),
            (_, Some((_, e))) => Err(e),
            // There is always one, or this isn't called.
            (_, None) => Ok(None),
        }
    }

    /// Whether a file can be put there at all: it stays in the worktree, no link leads to it, and
    /// git ignores it. Otherwise it would come back as a change of the person's.
    fn check_target(&self, to: &PlainPath, patience: Patience<'_>) -> Result<()> {
        let refuse = |what: &str| {
            Err(Error::refused(format!(
                "the manifest wants to put a file from a release to `{to}`, and {what}"
            )))
        };
        let mut path = self.dir().to_owned();
        let parts: Vec<_> = to.as_path().components().collect();
        for (index, part) in parts.iter().enumerate() {
            let Component::Normal(part) = part else {
                return refuse("that is no path in the worktree");
            };
            path.push(part);
            let is_last = index + 1 == parts.len();
            match there(fs::symlink_metadata(&path)).at(&path)? {
                None => break,
                Some(meta) if meta.is_symlink() => return refuse("there is a link on the way"),
                Some(meta) if is_last && !meta.is_file() => {
                    return refuse("there is no file there");
                }
                Some(meta) if !is_last && !meta.is_dir() => {
                    return refuse("something on the way is no directory");
                }
                Some(_) => {}
            }
        }
        let call = self.call(patience);
        let tracked = call.run(["ls-files", "-z", "--cached", "--", to.as_str()])?;
        if !tracked.or(Kind::Io, "look for a file")?.is_empty() {
            return refuse("git tracks that. It would be sent as a change");
        }
        // This one can't be told to take names literally. Behind `./` nothing has a meaning to it.
        let plain = format!("./{}", to.as_str());
        let ask = ["--no-literal-pathspecs", "check-ignore", "--quiet", "--"];
        let ignored = call.run(ask.into_iter().chain([plain.as_str()]))?;
        match ignored.code() {
            Some(0) => Ok(()),
            Some(1) => refuse("git doesn't ignore that. It would be sent as a change"),
            _ => Err(ignored.error(Kind::Io, "ask whether a file is ignored")),
        }
    }

    /// What the worktree has at the paths that a file is made from. None if the person has changed
    /// something there, which no release can have.
    fn content_of(
        &self,
        file: &CheckoutFile,
        state: &State,
        patience: Patience<'_>,
    ) -> Result<Option<Content>> {
        let paths = plain(file)?;
        let is_below =
            |changed: &Path| paths.iter().any(|path| changed.starts_with(path.as_path()));
        if state.changed.iter().any(|(changed, _)| is_below(changed)) {
            return Ok(None);
        }
        let mut found = self.contents(&["HEAD"], &paths, patience)?;
        let content = found.remove("HEAD").unwrap_or_default();
        check_all_there(file, &paths, &content)?;
        Ok(Some(content))
    }

    /// What each of these commits has at some paths. Nothing for a commit that isn't here.
    fn contents(
        &self,
        commits: &[&str],
        paths: &[PlainPath],
        patience: Patience<'_>,
    ) -> Result<BTreeMap<String, Content>> {
        let questions = git::ask_contents(commits, paths);
        let call = self.call(patience);
        let out = call.ask(git::CONTENTS, questions.into_bytes())?;
        let out = text(&out.or(Kind::Io, "compare files with those of releases")?);
        Ok(git::read_contents(&out, commits, paths))
    }

    /// The release to take a file from, or why there is none and which is the nearest.
    /// The releases that a file can come from, the best first.
    fn choose(
        &self,
        manifest: &Manifest,
        file: &CheckoutFile,
        content: Option<&Content>,
        listing: &Listing,
        patience: Patience<'_>,
    ) -> Result<std::result::Result<Vec<Fitting>, Nothing>> {
        let app = &manifest.app.id;
        let mut expired = 0;
        let mut candidates = Vec::new();
        for release in listing
            .releases
            .iter()
            .filter(|r| r.record().app.id == *app)
        {
            match self.candidate(release, &file.target) {
                Ok(candidate) => candidates.extend(candidate),
                Err(Expired) => expired += 1,
            }
        }
        if candidates.is_empty() {
            let (why, words) = match expired {
                0 => (
                    NoFit::Unknown,
                    format!(
                        "this computer knows no release of `{app}` with a build for {}",
                        file.target
                    ),
                ),
                n => (
                    NoFit::Expired,
                    format!("the files of all {n} releases of `{app}` have expired"),
                ),
            };
            return Ok(Err(Nothing {
                why,
                words,
                nearest: None,
            }));
        }
        let paths = plain(file)?;
        let commits: Vec<&str> = candidates.iter().map(|c| c.commit.as_str()).collect();
        let mut known = self.contents(&commits, &paths, patience)?;
        let fits = |known: &BTreeMap<String, Content>, candidate: &Candidate| {
            content.is_some() && known.get(&candidate.commit) == content
        };
        if content.is_some() && !candidates.iter().any(|c| fits(&known, c)) {
            // A branch that was rewritten doesn't have the commit of a release any more, and the
            // remote often does.
            let missing = commits.iter().copied();
            let missing = missing.filter(|commit| !known.contains_key(*commit));
            let missing: Vec<_> = missing.take(MOST_ASKED).collect();
            for commit in missing {
                let args = ["fetch", "--progress", "--no-tags", "--no-write-fetch-head"];
                let args = args
                    .into_iter()
                    .chain(["--no-recurse-submodules", "origin", commit]);
                if self.call(patience).over_network(args)?.code() == Some(0) {
                    known.extend(self.contents(&[commit], &paths, patience)?);
                }
            }
        }
        if candidates.iter().any(|c| fits(&known, c)) {
            candidates.retain(|c| fits(&known, c));
            let commits: Vec<&str> = candidates.iter().map(|c| c.commit.as_str()).collect();
            let recipes = self.recipes(file, &commits, patience)?;
            let wanted = manifest.recipe(file).map(|recipe| recipe.key());
            let fitting = candidates.into_iter().map(|candidate| {
                let recipe = recipes.get(&candidate.commit).cloned();
                Fitting {
                    fit: match candidate.dirty {
                        true => Fit::Uncommitted,
                        false => Fit::Same,
                    },
                    is_alike: recipe == wanted,
                    recipe,
                    candidate,
                }
            });
            // In order: what was committed, then what was built as the worktree says, then the
            // newest. Whether it is here already doesn't count: two people would have different
            // files for the same commit.
            let mut fitting: Vec<_> = fitting.collect();
            fitting.sort_by_key(|f| (f.candidate.dirty, !f.is_alike));
            return Ok(Ok(fitting));
        }
        let (why, words) = match content {
            None => (
                NoFit::Changed,
                format!(
                    "there are changes in what it is made from ({})",
                    names(&paths)
                ),
            ),
            Some(_) => (
                NoFit::Other,
                format!(
                    "none was made from what this branch has in {}",
                    names(&paths)
                ),
            ),
        };
        // The newest that the worktree goes on from, or the newest of all.
        let mut nearest = 0;
        for (index, candidate) in candidates.iter().enumerate().take(MOST_COMPARED) {
            if known.contains_key(&candidate.commit)
                && self.is_in_folder(&candidate.commit, patience)?
            {
                nearest = index;
                break;
            }
        }
        Ok(Err(Nothing {
            why,
            words,
            nearest: Some(candidates.swap_remove(nearest)),
        }))
    }

    /// A release that has a build for this platform and says its commit.
    fn candidate(
        &self,
        release: &Release,
        target: &Target,
    ) -> std::result::Result<Option<Candidate>, Expired> {
        // Any text can be there, and git would take some of it for something else.
        let commit = release.record().commit.as_ref();
        let Some(commit) = commit.filter(|c| is_commit(&c.id)) else {
            return Ok(None);
        };
        let ready = match self.projects.store.state(release, target) {
            ReleaseState::Ready => true,
            ReleaseState::Available => false,
            ReleaseState::Expired => return Err(Expired),
            _ => return Ok(None),
        };
        Ok(Some(Candidate {
            release: release.clone(),
            commit: commit.id.clone(),
            dirty: commit.dirty,
            ready,
        }))
    }

    /// Takes a file out of a build, which is the end of the chain that checks a release.
    fn place(
        &mut self,
        file: &CheckoutFile,
        spot: &Spot<'_>,
        found: &Fitting,
        offered: &Offered<'_>,
    ) -> Result<()> {
        let (to, candidate) = (spot.to, &found.candidate);
        let store = &self.projects.store;
        let release = &candidate.release;
        let name = ReleaseRef::from(release);
        if !candidate.ready {
            let size = release.record().build(&file.target).map_or(0, |p| p.size);
            (offered.tell)(&format!("getting the build of {name}, {}", size_text(size)));
            let source = store.online(release.source())?;
            store.download(&source, release, &file.target, &mut |_| (offered.go_on)())?;
        }
        let build = store.prepare(&store.trusted(release.source())?, release, &file.target)?;
        let root = fs::canonicalize(build.dir()).at(build.dir())?;
        let from = root.join(PlainPath::try_from(&file.from)?.as_path());
        let real = fs::canonicalize(&from).ok();
        let real = real.filter(|real| real.starts_with(&root) && real.is_file());
        let real = real.ok_or_else(|| {
            Error::unavailable(format!("the build of {name} has no file `{}`", file.from))
        })?;
        let sha256 = hash_of(&real)?.unwrap_or_default();
        let here = self.dir().join(to.as_path());
        let parent = here.parent().unwrap_or(self.dir());
        fs::create_dir_all(parent).at(parent)?;
        let mut new = here.file_name().unwrap_or_default().to_owned();
        new.push(".rampe-new");
        let new = here.with_file_name(new);
        let placing = Placing {
            to: to.as_str().to_owned(),
            new: new.clone(),
            file: Placed {
                release: name,
                from: file.from.as_str().to_owned(),
                fit: found.fit,
                sha256,
                made_from: spot.made_from(),
                recipe: found.recipe.clone(),
            },
        };
        self.record.placing = Some(placing.clone());
        self.save()?;
        let copied = copy(&real, &new).and_then(|()| fs::rename(&new, &here).at(&here));
        self.record.placing = None;
        match copied {
            Ok(()) => {
                self.record.placed.insert(placing.to, placing.file);
            }
            Err(_) => gone(fs::remove_file(&new), &new)?,
        }
        self.save()?;
        copied
    }

    /// Finishes what [`place`](Tree::place) could not.
    pub fn settle_file(&mut self, placing: Placing) -> Result<()> {
        gone(fs::remove_file(&placing.new), &placing.new)?;
        let hash = hash_of(&self.dir().join(&placing.to))?;
        if hash.as_ref() == Some(&placing.file.sha256) {
            self.record.placed.insert(placing.to, placing.file);
        }
        Ok(())
    }
}

/// Whether the same file of another release helps: the server is away, or hasn't this one any more.
/// Not if something is wrong with what came.
fn can_be_another(e: &Error) -> bool {
    matches!(
        e.kind,
        Kind::Unreachable | Kind::NotFound | Kind::Unavailable
    )
}

fn has_stopped(offered: &Offered<'_>, patience: Patience<'_>) -> bool {
    patience.has_stopped() || (offered.go_on)().is_break()
}

/// Never over a file that is there: a program that has it open would see it change, and a Mac
/// ends one whose library does.
fn copy(from: &Path, to: &Path) -> Result<()> {
    gone(fs::remove_file(to), to)?;
    let mut source = File::open(from).at(from)?;
    let mode = source.metadata().at(from)?.permissions().mode();
    let mut file = File::create_new(to).at(to)?;
    io::copy(&mut source, &mut file).at(to)?;
    file.flush().at(to)?;
    let mode = if mode & 0o100 != 0 { 0o755 } else { 0o644 };
    file.set_permissions(fs::Permissions::from_mode(mode))
        .at(to)?;
    file.sync_all().at(to)?;
    drop(file);
    disk::sync_dir(to.parent().unwrap_or(to))
}

/// Why no release has the file, for somebody who can decide to open it all the same.
fn no_fit(file: &CheckoutFile, to: &PlainPath, nothing: Nothing) -> Result<Error> {
    let nearest = nothing.nearest;
    let nearest = nearest.map(|nearest| ReleaseRef::from(&nearest.release));
    let with = nearest.as_ref().map_or_else(String::new, |nearest| {
        format!(" with the nearest one, {nearest}")
    });
    let error = Error::unavailable(format!(
        "{to} isn't in git, and no release has one that fits: {}. `rampe sync` asks for new releases, and --anyway opens it{with}",
        nothing.words
    ));
    let made_from = plain(file)?.iter().map(ToString::to_string).collect();
    let misfit = Some(Box::new(Misfit {
        file: to.to_string(),
        why: nothing.why,
        made_from,
        nearest,
    }));
    Ok(Error { misfit, ..error })
}

fn check_all_there(file: &CheckoutFile, paths: &[PlainPath], content: &Content) -> Result<()> {
    match content.iter().position(Option::is_none) {
        None => Ok(()),
        Some(missing) => Err(Error::invalid(format!(
            "the manifest says that `{}` is made from `{}`, and that isn't in the branch",
            file.to, paths[missing]
        ))),
    }
}

fn plain(file: &CheckoutFile) -> Result<Vec<PlainPath>> {
    file.made_from.iter().map(PlainPath::try_from).collect()
}

fn names(paths: &[PlainPath]) -> String {
    super::tree::some_of(paths.iter().map(|path| shown(path.as_path())))
}
