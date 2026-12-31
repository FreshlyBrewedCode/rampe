//! Opening a release as the branch that it names. `docs/adr/0004-a-release-can-be-a-branch.md` has
//! the decisions.
//!
//! A release only says which branch and which commit. What is opened is the commit that a project
//! has, which a person added, and only if its remote has it on a branch that people work on. The
//! address in the release is never asked for anything.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Serialize;

use crate::error::{Error, Kind, Result};
use crate::manifest::Manifest;
use crate::model::{Id, shell_word};
use crate::release::Release;
use crate::source::Listing;
use crate::store::ReleaseRef;

use super::aside::Aside;
use super::files::Opens;
use super::get::{Getting, Goal, Got, Way};
use super::git::{Call, Patience, text};
use super::names::is_side;
use super::open::{HowToOpen, Offered, Opened, Opening, how};
use super::tree::{Record, Tree, Worktree, check_place, count, is_ancestor};
use super::{Address, BranchRelease, Held, Project, Projects, REMOTE, Refs, is_commit};

/// Of the releases of a branch, so many of the newest are compared with a worktree.
const MOST_COMPARED: usize = 50;

/// How a release was opened.
pub struct OpenedRelease {
    pub project: Id,
    pub branch: String,
    /// What came of bringing the commit into the folder. Nothing if that was made for it.
    pub got: Option<Got>,
    /// What was set aside for it.
    pub aside: Option<Aside>,
    /// The program. It wasn't started if there is a conflict or the branch was rewritten: the
    /// folder is as it was then, and [`again`](Projects::again) is a way on.
    pub opened: Option<Opened>,
}

/// What is known here of the commit of a release. Nobody was asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Whereabouts {
    /// No project here is for this app.
    NoProject,
    /// A project is for the app and doesn't know the commit. Opening asks its remote.
    NotHere,
    /// It can be opened.
    OnBranch,
    /// The branch is at the remote and doesn't have it. Most often it was rewritten.
    NotOnBranch,
    /// It is here, and on no branch that people work on.
    OnNoBranch,
}

/// How a release that names a branch stands to the projects on this computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Standing {
    pub release: ReleaseRef,
    pub branch: String,
    pub commit: Whereabouts,
    /// The project that it would be opened in, or the one that could have it.
    pub project: Option<Id>,
    /// The app's own words for it. Nothing if the commit isn't known here.
    #[serde(skip)]
    pub how: Option<HowToOpen>,
    /// The folder of the branch, with everything that isn't sent.
    pub worktree: Option<Worktree>,
    /// So many commits come into the folder if it is opened. Nothing without a folder.
    pub brings: Option<usize>,
    /// The folder has the commit. So [`open`](Projects::open) opens it as it is, also if the
    /// release can't be opened any more because the branch was merged with squash or rewritten.
    pub in_folder: bool,
    /// Where the publisher has the repository from. Text for a person who has no project for it.
    pub repository: Option<Address>,
    /// Somebody else is at work in the clone, most often asking the remote. The commit can be here
    /// already, and its branch or its files not yet. So don't tell a person who hasn't heard it
    /// before that the branch lacks it.
    #[serde(skip)]
    pub is_unsettled: bool,
}

/// What a release says about its branch.
struct Wanted {
    release: ReleaseRef,
    app: Id,
    branch: String,
    commit: String,
    repository: Option<Address>,
}

/// Where a clone has the commit of a release.
enum Place {
    /// On its branch at the remote, or on another one if that is gone. `tip` is where that one is.
    There {
        tip: String,
        how: HowToOpen,
    },
    NotOnBranch,
    OnNoBranch,
    /// Its `rampe.toml` isn't one of this app, for a sentence that begins with the commit.
    OfAnotherApp(String),
    NotHere,
}

impl Place {
    /// Whether it can look like this only because git is fetching: the commits come first, then
    /// their files, and the branches last.
    fn is_doubtful(&self) -> bool {
        matches!(
            self,
            Place::NotOnBranch | Place::OnNoBranch | Place::OfAnotherApp(_)
        )
    }
}

/// The releases that a store has, for whoever shows what a branch or a worktree is about. The
/// newest first.
#[derive(Clone, Default)]
pub(super) struct Known(Vec<KnownRelease>);

#[derive(Clone)]
struct KnownRelease {
    commit: String,
    branch: Option<String>,
    about: BranchRelease,
}

impl Wanted {
    fn of(release: &Release) -> Option<Self> {
        let record = release.record();
        let checkout = record.checkout.as_ref()?;
        let commit = record.commit.as_ref();
        let commit = commit.filter(|commit| !commit.dirty && is_commit(&commit.id))?;
        // The record was read, so both were checked. They become arguments of git here.
        let branch = checkout.branch.to_string();
        (!is_side(&branch)).then(|| Wanted {
            release: release.into(),
            app: record.app.id.clone(),
            branch,
            commit: commit.id.clone(),
            repository: checkout.repository.clone(),
        })
    }

    fn short(&self) -> &str {
        &self.commit[..10]
    }
}

impl Known {
    /// One that can't be read is left out: there is just no title.
    pub fn read(projects: &Projects) -> Result<Self> {
        let mut all = Vec::new();
        for source in projects.store().all_trusted()? {
            let listing: Listing = source.releases().unwrap_or_default();
            all.extend(listing.releases);
        }
        all.sort_by_key(|r| std::cmp::Reverse((r.record().created, r.record().release.clone())));
        let known = all.iter().filter_map(|release| {
            let record = release.record();
            let commit = record.commit.as_ref().filter(|commit| !commit.dirty)?;
            Some(KnownRelease {
                commit: commit.id.clone(),
                branch: record.checkout.as_ref().map(|c| c.branch.to_string()),
                about: BranchRelease {
                    name: release.into(),
                    title: record.title.clone(),
                },
            })
        });
        Ok(Known(known.collect()))
    }

    /// The names of those of a branch, which are others if there is something new to say.
    pub fn of<'a>(&'a self, branch: &'a str) -> impl Iterator<Item = String> + 'a {
        let of = self.0.iter();
        let of = of.filter(move |r| r.branch.as_deref() == Some(branch));
        of.take(MOST_COMPARED).map(|r| r.about.name.to_string())
    }

    /// The newest release of a branch that is in `at`: one that names the branch, or one that was
    /// made from exactly this commit.
    pub fn newest(&self, call: &Call<'_>, branch: &str, at: &str) -> Result<Option<BranchRelease>> {
        let mut compared = 0;
        for release in &self.0 {
            if release.commit != at {
                if release.branch.as_deref() != Some(branch) || compared == MOST_COMPARED {
                    continue;
                }
                compared += 1;
                // One that isn't here is no ancestor either.
                if !is_commit(&release.commit) || !is_ancestor(call, &release.commit, at)? {
                    continue;
                }
            }
            return Ok(Some(release.about.clone()));
        }
        Ok(None)
    }
}

/// Whether two addresses are about the same repository, as far as they say so: it has one for
/// https and one for ssh.
fn is_same(one: &Address, other: &Address) -> bool {
    let place = |address: &Address| {
        let text = address.as_str();
        let text = text.split_once("://").map_or(text, |(_, rest)| rest);
        let text = text.rsplit_once('@').map_or(text, |(_, rest)| rest);
        let text = text.trim_end_matches('/');
        let text = text.strip_suffix(".git").unwrap_or(text);
        text.replacen(':', "/", 1).to_lowercase()
    };
    place(one) == place(other)
}

impl Projects {
    /// Opens a release as the branch that it names: brings the folder of the branch to the commit
    /// of the release, or makes it there, and starts the program that the manifest names. A folder
    /// that has the commit already is opened as it is.
    ///
    /// A release adds no trust. It is opened only from a project that a person added, if the
    /// commit is about the same app and on that branch at the project's own remote.
    pub fn open_release(
        &self,
        release: &Release,
        opening: Opening<'_>,
        offered: &Offered<'_>,
        patience: Patience<'_>,
    ) -> Result<OpenedRelease> {
        let wanted = Wanted::of(release).ok_or_else(|| {
            let name = ReleaseRef::from(release);
            Error::unavailable(format!(
                "{name} doesn't say which branch it was made from, so it can't be opened as one"
            ))
        })?;
        let mut remarks = Vec::new();
        let (project, goal) = self.find(&wanted, offered, &mut remarks, patience)?;
        let (name, branch) = (&project.name, wanted.branch.as_str());
        self.finish_closing(&project, branch, patience)?;
        let is_new = Record::read(&self.tree_home(name, branch))?.is_none();
        let refs = self.refs(name, patience)?;
        let mut tree = match is_new {
            false => self.hold_tree(&project, branch, patience)?,
            true => {
                let tree = Tree::plan(self, &project, branch, &goal.to, &refs, patience)?;
                remarks.extend(tree.sent_elsewhere(&refs, patience)?);
                tree
            }
        };
        if tree.is_running()? && !tree.has(&goal.to, patience)? {
            return Err(Error::busy(format!(
                "`{branch}` is still open, and the release has commits that are not in it. Close it first, then open the release"
            )));
        }
        let running = tree.start_running()?;
        let got = match is_new {
            true => None,
            false => {
                let getting = Getting {
                    aside: opening.aside,
                    words: opening.words,
                };
                let anyway = opening.anyway;
                let way = Way {
                    getting,
                    opens: Some(Opens { release, anyway }),
                };
                let got = tree.bring_release(&goal, way, offered, patience);
                Some(tree.telling(got)?)
            }
        };
        let aside = tree.finished_aside(patience)?;
        let opened = match got {
            Some(Got::Conflict { .. } | Got::Rewritten { .. }) => None,
            _ => {
                if is_new {
                    (offered.tell)(&format!("making {}", tree.dir().display()));
                }
                let release = Some(release);
                let opened = tree.open(running, opening, release, offered, remarks, patience);
                let opened = opened.map_err(|mut e| {
                    if let Some(Got::Again { side, before }) = &got {
                        e.message = format!(
                            "{e}\nThe folder has started again on {side}, and what was sent of your commits stays on {before}"
                        );
                    }
                    e
                })?;
                // It only says what is new to somebody. The program runs, whatever comes of it.
                let _ = self.store().set_opened(&wanted.release);
                Some(opened)
            }
        };
        Ok(OpenedRelease {
            project: project.name,
            branch: wanted.branch,
            got,
            aside,
            opened,
        })
    }

    /// The project to open it from, after its remote was asked.
    fn find(
        &self,
        wanted: &Wanted,
        offered: &Offered<'_>,
        remarks: &mut Vec<String>,
        patience: Patience<'_>,
    ) -> Result<(Project, Goal)> {
        let projects = self.list()?;
        let known = self.known_in(&projects, wanted, patience)?;
        let candidates = match known {
            Some(index) => vec![projects[index].clone()],
            None => self.likely(&projects, wanted, patience)?,
        };
        if candidates.is_empty() {
            return Err(no_project(wanted, &projects));
        }
        let mut refusals = Vec::new();
        for project in candidates {
            (offered.tell)("asking the repository what is new");
            // As for a branch: nobody has to wait for a network that isn't there, if it is here.
            let limit = known.map(|_| Duration::from_secs(20));
            match self.fetch_for(&project.name, &wanted.branch, limit, patience) {
                Err(e) if patience.has_stopped() => return Err(e),
                Err(e) if e.kind == Kind::Unreachable && known.is_some() => {
                    remarks.push(format!(
                        "opened with what was known, without asking the repository: {e}"
                    ));
                }
                Err(e) if e.kind == Kind::Unreachable => {
                    refusals.push((1, e));
                    continue;
                }
                other => other?,
            }
            let refs = self.refs(&project.name, patience)?;
            let place = self.places(&project.name, &[wanted], &refs, patience)?;
            match place.into_iter().next().unwrap_or(Place::NotHere) {
                Place::There { tip, .. } => {
                    let to = wanted.commit.clone();
                    return Ok((project, Goal { to, tip }));
                }
                place => refusals.push(self.refusal(&project, wanted, &place, patience)?),
            }
        }
        refusals.sort_by_key(|(order, _)| *order);
        let first = refusals.into_iter().next().map(|(_, error)| error);
        Err(first.unwrap_or_else(|| no_project(wanted, &projects)))
    }

    /// Which of these has the commit where it can be opened, as far as is known here. If there are
    /// several, the one with the branch open, and then the one that the release names.
    fn known_in(
        &self,
        projects: &[Project],
        wanted: &Wanted,
        patience: Patience<'_>,
    ) -> Result<Option<usize>> {
        let mut found = Vec::new();
        for (index, project) in projects.iter().enumerate() {
            let refs = self.refs(&project.name, patience)?;
            let places = self.places(&project.name, &[wanted], &refs, patience)?;
            if matches!(places[..], [Place::There { .. }]) {
                found.push((self.order(project, wanted)?, index));
            }
        }
        Ok(found.into_iter().min().map(|(_, index)| index))
    }

    fn order(&self, project: &Project, wanted: &Wanted) -> Result<(bool, bool)> {
        let is_open = Record::read(&self.tree_home(&project.name, &wanted.branch))?.is_some();
        let is_named = (wanted.repository.as_ref()).is_some_and(|url| is_same(url, &project.url));
        Ok((!is_open, !is_named))
    }

    /// The projects that could have a commit that nobody here knows: those that are for the app on
    /// any of their branches, or from the address that the release names.
    fn likely(
        &self,
        projects: &[Project],
        wanted: &Wanted,
        patience: Patience<'_>,
    ) -> Result<Vec<Project>> {
        let mut likely = Vec::new();
        for project in projects {
            let order = self.order(project, wanted)?;
            if !order.1 || self.is_for(&project.name, &wanted.app, patience)? {
                likely.push((order, project.clone()));
            }
        }
        likely.sort_by_key(|(order, _)| *order);
        Ok(likely.into_iter().map(|(_, project)| project).collect())
    }

    fn is_for(&self, name: &Id, app: &Id, patience: Patience<'_>) -> Result<bool> {
        let refs = self.refs(name, patience)?;
        let branches = refs.remote.iter().filter(|(name, _)| !is_side(name));
        let commits: Vec<&str> = branches.map(|(_, commit)| commit.as_str()).collect();
        let manifests = self.manifests(name, &commits, patience)?;
        let mut manifests = manifests.values().flatten();
        Ok(manifests.any(|manifest| manifest.app.id == *app))
    }

    /// Where a clone has the commits of these releases, by what is known of the remote.
    fn places(
        &self,
        name: &Id,
        all: &[&Wanted],
        refs: &Refs,
        patience: Patience<'_>,
    ) -> Result<Vec<Place>> {
        let repository = self.repository(name);
        let call = self.git.nowhere(patience).in_repository(&repository);
        let commits: Vec<&str> = all.iter().map(|wanted| wanted.commit.as_str()).collect();
        let manifests = self.manifests(name, &commits, patience)?;
        let place = |wanted: &&Wanted| {
            let Some(manifest) = manifests.get(&wanted.commit) else {
                return Ok(Place::NotHere);
            };
            let format = "--format=%(objectname) %(symref) %(refname)";
            let args = ["for-each-ref", "--contains", &wanted.commit, format, REMOTE];
            let found = call.run(args)?.or(Kind::Io, "look for a commit")?;
            let found = text(&found);
            // One that only points to another has something in the middle.
            let found = found.lines().filter_map(|line| line.split_once("  "));
            let found = found
                .filter_map(|(tip, name)| Some((name.strip_prefix(REMOTE)?, tip)))
                .filter(|(name, _)| !is_side(name));
            let found: BTreeMap<&str, &str> = found.collect();
            // First, because nothing else about such a project helps.
            let manifest = match manifest {
                Ok(manifest) if manifest.app.id == wanted.app => manifest,
                Ok(manifest) => {
                    return Ok(Place::OfAnotherApp(format!(
                        "is about the app `{}` and not `{}`",
                        manifest.app.id, wanted.app
                    )));
                }
                Err(what) => return Ok(Place::OfAnotherApp(what.clone())),
            };
            let tip = match found.get(wanted.branch.as_str()) {
                Some(tip) => tip,
                None if refs.remote.contains_key(&wanted.branch) => {
                    return Ok(Place::NotOnBranch);
                }
                // The branch was removed, as many are after they were merged.
                None => match found.values().next() {
                    Some(tip) => tip,
                    None => return Ok(Place::OnNoBranch),
                },
            };
            let tip = (*tip).to_owned();
            Ok(Place::There {
                tip,
                how: how(manifest),
            })
        };
        all.iter().map(place).collect()
    }

    /// Whether the folder of the branch has the commit of a release.
    fn is_in_folder(
        &self,
        project: &Project,
        wanted: &Wanted,
        patience: Patience<'_>,
    ) -> Result<bool> {
        let Some(record) = Record::read(&self.tree_home(&project.name, &wanted.branch))? else {
            return Ok(false);
        };
        if check_place(&record.dir, &self.repository(&project.name)).is_err() {
            return Ok(false);
        }
        let call = self.git.nowhere(patience).in_tree(&record.dir);
        is_ancestor(&call, &wanted.commit, "HEAD")
    }

    /// Why a release isn't opened from this project, and how much that explains.
    fn refusal(
        &self,
        project: &Project,
        wanted: &Wanted,
        place: &Place,
        patience: Patience<'_>,
    ) -> Result<(u8, Error)> {
        let Wanted {
            release, branch, ..
        } = wanted;
        let (name, short) = (&project.name, wanted.short());
        let words = shell_word(branch);
        // Nobody needs the remote for what is here already.
        let in_folder = match self.is_in_folder(project, wanted, patience)? {
            true => format!(
                ". Its folder here has it, and `rampe project open {name} {words}` opens that as it is"
            ),
            false => String::new(),
        };
        Ok(match place {
            Place::There { .. } | Place::NotOnBranch => {
                let is_open = Record::read(&self.tree_home(name, branch));
                let is_open = is_open.is_ok_and(|record| record.is_some());
                let way = match is_open {
                    true => format!(
                        "`rampe project again {name} {words}` starts where the branch is now, and what you sent stays"
                    ),
                    false => format!("`rampe project open {name} {words}` opens it as it is now"),
                };
                let message = format!(
                    "`{branch}` at the remote of `{name}` doesn't have the commit {short} of {release}. Most often it was rewritten since{in_folder}. {way}"
                );
                (0, Error::unavailable(message))
            }
            Place::OfAnotherApp(what) => {
                let message = format!(
                    "{release} isn't opened from `{name}`: its commit {short} there {what}"
                );
                (2, Error::unavailable(message))
            }
            Place::OnNoBranch => {
                let message = format!(
                    "the commit {short} of {release} is on no branch at the remote of `{name}` that people work on, so the release isn't opened{in_folder}"
                );
                (3, Error::unavailable(message))
            }
            Place::NotHere => {
                let message = format!(
                    "the remote of `{name}` has the commit {short} of {release} on no branch, so it can't be opened. Whoever published it can push `{branch}`"
                );
                (4, Error::unavailable(message))
            }
        })
    }

    /// How these releases stand to the projects here, one for each that names a branch. Asks no
    /// remote and changes nothing. `trees` are the worktrees as somebody has just seen them, such
    /// as those of a [`Watcher`](super::Watcher) or [`all_worktrees`](Projects::all_worktrees).
    pub fn standings(
        &self,
        releases: &[&Release],
        trees: &[Worktree],
        patience: Patience<'_>,
    ) -> Result<Vec<Standing>> {
        let all: Vec<Wanted> = releases.iter().filter_map(|r| Wanted::of(r)).collect();
        let wanted: Vec<&Wanted> = all.iter().collect();
        /// Where to look first: how good the place is, whether the branch isn't open there, and
        /// whether the project has another address than the release says.
        type Order = (u8, bool, bool);
        let mut best = Vec::new();
        best.resize_with(all.len(), || None::<(Order, Project, Place)>);
        let mut unsettled = vec![false; all.len()];
        if !all.is_empty() {
            for project in self.list()? {
                let refs = self.refs(&project.name, patience)?;
                let mut places = self.places(&project.name, &wanted, &refs, patience)?;
                if places.iter().any(Place::is_doubtful) {
                    // Nobody fetches while this has the lock.
                    let path = self.home_of(&project.name).join("lock");
                    let at_once = Patience {
                        lock: Duration::ZERO,
                        ..patience
                    };
                    if let Some(_held) = Held::take(&path, &at_once)? {
                        let refs = self.refs(&project.name, patience)?;
                        places = self.places(&project.name, &wanted, &refs, patience)?;
                    } else {
                        for (place, unsettled) in places.iter_mut().zip(&mut unsettled) {
                            *unsettled |= place.is_doubtful();
                            if matches!(place, Place::OfAnotherApp(_)) {
                                *place = Place::NotHere;
                            }
                        }
                    }
                }
                let mut apps: BTreeMap<&Id, bool> = BTreeMap::new();
                for ((wanted, place), best) in all.iter().zip(places).zip(&mut best) {
                    let (is_closed, is_other) = self.order(&project, wanted)?;
                    let rank = match &place {
                        Place::There { .. } => 0,
                        Place::NotOnBranch => 1,
                        Place::OnNoBranch => 2,
                        Place::OfAnotherApp(_) => continue,
                        Place::NotHere => {
                            let is_for = match apps.get(&wanted.app) {
                                Some(is_for) => *is_for,
                                None => self.is_for(&project.name, &wanted.app, patience)?,
                            };
                            apps.insert(&wanted.app, is_for);
                            if is_other && !is_for {
                                continue;
                            }
                            3
                        }
                    };
                    let order = (rank, is_closed, is_other);
                    if best.as_ref().is_none_or(|(known, ..)| order < *known) {
                        *best = Some((order, project.clone(), place));
                    }
                }
            }
        }
        type Best = Option<(Order, Project, Place)>;
        let standing = |((wanted, best), is_unsettled): ((Wanted, Best), bool)| {
            let mut standing = Standing {
                release: wanted.release,
                branch: wanted.branch,
                commit: Whereabouts::NoProject,
                project: None,
                how: None,
                worktree: None,
                brings: None,
                in_folder: false,
                repository: wanted.repository,
                is_unsettled,
            };
            let Some((_, project, place)) = best else {
                return Ok(standing);
            };
            let is_it =
                |tree: &&Worktree| tree.project == project.name && tree.branch == standing.branch;
            standing.worktree = trees.iter().find(is_it).cloned();
            let mut is_here = true;
            standing.commit = match place {
                Place::There { how, .. } => {
                    // Whatever goes on in another project.
                    standing.is_unsettled = false;
                    standing.how = Some(how);
                    Whereabouts::OnBranch
                }
                Place::NotOnBranch => Whereabouts::NotOnBranch,
                Place::OnNoBranch => Whereabouts::OnNoBranch,
                Place::NotHere | Place::OfAnotherApp(_) => {
                    is_here = false;
                    Whereabouts::NotHere
                }
            };
            let head = standing.worktree.as_ref().and_then(|t| t.commit.as_ref());
            if let Some(head) = head.filter(|_| is_here) {
                let repository = self.repository(&project.name);
                let call = self.git.nowhere(patience).in_repository(&repository);
                match count(&call, &wanted.commit, &[head]) {
                    Ok(brings) => {
                        standing.brings = Some(brings);
                        standing.in_folder = brings == 0;
                    }
                    // What it goes on from can still be on its way.
                    Err(_) if standing.is_unsettled => {}
                    Err(e) => return Err(e),
                }
            }
            standing.project = Some(project.name);
            Ok(standing)
        };
        let all = all.into_iter().zip(best).zip(unsettled);
        all.map(standing).collect()
    }

    /// The manifest that each of these commits has at its top, or what is wrong with it, for a
    /// sentence that begins with the commit. Nothing about one that isn't here.
    pub(super) fn manifests(
        &self,
        name: &Id,
        commits: &[&str],
        patience: Patience<'_>,
    ) -> Result<BTreeMap<String, std::result::Result<Manifest, String>>> {
        let repository = self.repository(name);
        let call = self.git.nowhere(patience).in_repository(&repository);
        super::open::manifests(&call, commits)
    }
}

/// What to do about a release whose branch no project here has.
fn no_project(wanted: &Wanted, projects: &[Project]) -> Error {
    let Wanted {
        release, branch, ..
    } = wanted;
    let start = match projects.is_empty() {
        true => "there is no project on this computer yet",
        false => "no project on this computer is about this app",
    };
    let (from, url) = match &wanted.repository {
        Some(url) => (format!(" of {url}"), shell_word(url.as_str())),
        None => (String::new(), "URL".to_owned()),
    };
    Error::not_found(format!(
        "{release} is the branch `{branch}`{from}, and {start}. If you trust everybody who can push there, `rampe project add {url}` adds one"
    ))
}

impl Tree<'_> {
    /// Whether the worktree goes on from a commit.
    fn has(&self, commit: &str, patience: Patience<'_>) -> Result<bool> {
        if check_place(self.dir(), &self.repository).is_err() {
            return Ok(false);
        }
        match self.state_to_open(patience)?.commit {
            Some(head) => self.is_ancestor(commit, &head, patience),
            None => Ok(false),
        }
    }

    /// Brings the commit of a release in, if it isn't there. Whoever calls this is the one who has
    /// the program.
    fn bring_release(
        &mut self,
        goal: &Goal,
        way: Way<'_>,
        offered: &Offered<'_>,
        patience: Patience<'_>,
    ) -> Result<Got> {
        self.settle(patience)?;
        // Somebody can have removed the folder. It comes back as it was, and goes on from there.
        self.make(patience)?;
        // As with a branch, also one that somebody is changing with git.
        if self.arrived.is_none() && self.has(&goal.to, patience)? {
            return Ok(Got::Unchanged);
        }
        (offered.tell)("bringing in the commits of the release");
        self.get(goal, way, patience)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_repository_has_several_addresses() {
        let is_same =
            |one: &str, other: &str| super::is_same(&one.parse().unwrap(), &other.parse().unwrap());
        let https = "https://example.com/Owner/game";
        for other in [
            "https://example.com/owner/game.git",
            "git@example.com:owner/game.git",
            "ssh://git@example.com/owner/game/",
        ] {
            assert!(is_same(https, other), "{other}");
        }
        for other in [
            "https://example.com/other/game",
            "https://example.org/owner/game",
            "/owner/game",
        ] {
            assert!(!is_same(https, other), "{other}");
        }
    }
}
