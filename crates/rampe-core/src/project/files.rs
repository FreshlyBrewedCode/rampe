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
use crate::manifest::{CheckoutFile, Manifest};
use crate::model::{PlainPath, Target, size_text};
use crate::release::Release;
use crate::source::Listing;
use crate::store::{ReleaseRef, State as ReleaseState};

use super::git::{Patience, text};
use super::open::Offered;
use super::tree::{State, Tree, shown};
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

/// That no release has a file that fits.
struct Nothing {
    why: NoFit,
    /// The same in words, for a terminal.
    words: String,
    nearest: Option<Candidate>,
}

/// What `made_from` names, as git calls it in some commit.
type Content = Vec<Option<String>>;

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

impl Tree<'_> {
    /// Puts everything in place that the manifest says for this platform, if it isn't there.
    /// `anyway` also takes what was made from something else, or does without. Returns what a
    /// person should know about it.
    pub fn place_files(
        &mut self,
        manifest: &Manifest,
        state: &State,
        anyway: bool,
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
            if let (Some(placed), Some(content), true) = (&placed, &content, hash.is_some())
                && placed.fit == Fit::Same
                && placed.from == file.from.as_str()
                && placed.made_from.iter().eq(content.iter().flatten())
            {
                continue;
            }
            let listing = match &mut listing {
                Some(listing) => listing,
                None => {
                    let sources = self.projects.store.all_trusted()?;
                    listing.insert(Listing::merged(&sources)?)
                }
            };
            let found = self.choose(manifest, file, content.as_ref(), listing, patience)?;
            let (candidate, fit) = match found {
                Ok(found) => found,
                Err(Nothing { words, nearest, .. }) if anyway => {
                    let Some(nearest) = nearest else {
                        remarks.push(format!("{to} is missing or old: {words}"));
                        continue;
                    };
                    let name = ReleaseRef::from(&nearest.release);
                    remarks.push(format!(
                        "{to} is from {name}, which was made from something else: {words}"
                    ));
                    (nearest, Fit::Other)
                }
                Err(Nothing {
                    why,
                    words,
                    nearest,
                }) => {
                    let nearest = nearest.map(|nearest| ReleaseRef::from(&nearest.release));
                    let with = nearest.as_ref().map_or_else(String::new, |nearest| {
                        format!(" with the nearest one, {nearest}")
                    });
                    let error = Error::unavailable(format!(
                        "{to} isn't in git, and no release has one that fits: {words}. `rampe sync` asks for new releases, and --anyway opens it{with}"
                    ));
                    let made_from = plain(file)?.iter().map(ToString::to_string).collect();
                    let file = to.to_string();
                    let misfit = Some(Box::new(Misfit {
                        file,
                        why,
                        made_from,
                        nearest,
                    }));
                    return Err(Error { misfit, ..error });
                }
            };
            let name = ReleaseRef::from(&candidate.release);
            if fit == Fit::Uncommitted {
                remarks.push(format!(
                    "{to} is from {name}, which was made with changes that nobody has committed. No other release fits"
                ));
            }
            let is_it = |p: &Placed| p.release == name && p.from == file.from.as_str();
            let is_there = placed.as_ref().is_some_and(is_it) && hash.is_some();
            if !is_there {
                self.place(file, &to, &candidate, fit, content.as_ref(), offered)?;
            } else if let Some(placed) = self.record.placed.get_mut(to.as_str()) {
                placed.fit = fit;
                placed.made_from = content.into_iter().flatten().flatten().collect();
                self.save()?;
            }
        }
        Ok(remarks)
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
        if let Some(missing) = content.iter().position(Option::is_none) {
            return Err(Error::invalid(format!(
                "the manifest says that `{}` is made from `{}`, and that isn't in the branch",
                file.to, paths[missing]
            )));
        }
        Ok(Some(content))
    }

    /// What each of these commits has at some paths. Nothing for a commit that isn't here.
    fn contents(
        &self,
        commits: &[&str],
        paths: &[PlainPath],
        patience: Patience<'_>,
    ) -> Result<BTreeMap<String, Content>> {
        let mut questions = String::new();
        for commit in commits {
            questions += &format!("{commit}^{{commit}}\n");
            for path in paths {
                questions += &format!("{commit}:{path}\n");
            }
        }
        let args = ["cat-file", "--batch-check=%(objectname) %(objecttype)"];
        let out = self.call(patience).ask(args, questions.into_bytes())?;
        let out = text(&out.or(Kind::Io, "compare files with those of releases")?);
        let answers: Vec<Option<String>> = out
            .lines()
            .map(|line| {
                let (object, kind) = line.split_once(' ')?;
                let is_known = is_commit(object) && matches!(kind, "blob" | "tree" | "commit");
                is_known.then(|| object.to_owned())
            })
            .collect();
        let each = answers.chunks(paths.len() + 1).zip(commits);
        let known = each.filter(|(answers, _)| answers[0].is_some());
        Ok(known
            .map(|(answers, commit)| ((*commit).to_owned(), answers[1..].to_vec()))
            .collect())
    }

    /// The release to take a file from, or why there is none and which is the nearest.
    fn choose(
        &self,
        manifest: &Manifest,
        file: &CheckoutFile,
        content: Option<&Content>,
        listing: &Listing,
        patience: Patience<'_>,
    ) -> Result<std::result::Result<(Candidate, Fit), Nothing>> {
        let app = &manifest.app.id;
        let store = &self.projects.store;
        let mut expired = 0;
        let mut candidates = Vec::new();
        for release in listing
            .releases
            .iter()
            .filter(|r| r.record().app.id == *app)
        {
            // Any text can be there, and git would take some of it for something else.
            let commit = release
                .record()
                .commit
                .as_ref()
                .filter(|c| is_commit(&c.id));
            let Some(commit) = commit else { continue };
            match store.state(release, &file.target) {
                state @ (ReleaseState::Ready | ReleaseState::Available) => {
                    candidates.push(Candidate {
                        release: release.clone(),
                        commit: commit.id.clone(),
                        dirty: commit.dirty,
                        ready: state == ReleaseState::Ready,
                    });
                }
                ReleaseState::Expired => expired += 1,
                _ => {}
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
        // In order: what was committed, then what is here already, then the newest.
        let order = |c: &Candidate| (c.dirty, !c.ready);
        let fitting = candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| fits(&known, c));
        if let Some((index, _)) = fitting.min_by_key(|(index, c)| (order(c), *index)) {
            let found = candidates.swap_remove(index);
            let fit = match found.dirty {
                true => Fit::Uncommitted,
                false => Fit::Same,
            };
            return Ok(Ok((found, fit)));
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
                && self.is_ancestor(&candidate.commit, "HEAD", patience)?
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

    /// Takes a file out of a build, which is the end of the chain that checks a release.
    fn place(
        &mut self,
        file: &CheckoutFile,
        to: &PlainPath,
        candidate: &Candidate,
        fit: Fit,
        content: Option<&Content>,
        offered: &Offered<'_>,
    ) -> Result<()> {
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
                fit,
                sha256,
                made_from: content.into_iter().flatten().flatten().cloned().collect(),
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

fn plain(file: &CheckoutFile) -> Result<Vec<PlainPath>> {
    file.made_from.iter().map(PlainPath::try_from).collect()
}

fn names(paths: &[PlainPath]) -> String {
    super::tree::some_of(paths.iter().map(|path| shown(path.as_path())))
}
