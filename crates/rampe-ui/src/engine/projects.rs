//! Projects: one thread looks at them again and again, a second one asks their repositories and
//! sends what goes by itself, and each thing that somebody asks for has one of its own. So nobody
//! sees old files because a repository doesn't answer.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use rampe_core::login::SearchPath;
use rampe_core::model::Id;
use rampe_core::project::{
    self as core, Address, Agreed, Aside, BroughtBack, Closed, Getting, Got, HowToOpen, Offered,
    OnlyHere, Opened, Opening, Patience, Sending, SettingAside, Standing, Watched, Watcher,
    Whereabouts, Worktree,
};
use rampe_core::release::Release;
use rampe_core::run::{self, Outcome};
use rampe_core::store::{ReleaseRef, Store};
use rampe_core::{Error, Kind, Result};

use super::{Event, Flag, LAST_RUNS, LOG_LINES, Wake, locked, words};
use crate::model;
use crate::project::{
    self, Adding, At, Branch, Decision, Do, Here, Leaving, Left, NotAdded, Problem, Project,
    Projects, Removable, Stand, Tip, Undo, Work,
};

/// New commits that are listed. There can be hundreds, and nobody reads those here.
const NEW_SHOWN: usize = 8;

/// How often a program that has ended is asked again whether something that it started goes on.
const LET_GO: usize = 5;

/// What was fetched so short a time ago may still be on its way into the clone.
const FRESH: i64 = 5;

#[derive(Clone, Copy, Debug)]
pub struct Pace {
    /// Between two looks at the files.
    pub look: Duration,
    /// Between two looks at whether something is due over the network.
    pub care: Duration,
    /// How often a repository is asked, and how soon changes go by themselves.
    pub network: core::Pace,
}

impl Default for Pace {
    fn default() -> Self {
        Pace {
            look: Duration::from_millis(1500),
            care: Duration::from_secs(3),
            network: core::Pace::default(),
        }
    }
}

/// How to reach the two threads, and what they share.
#[derive(Clone)]
pub(super) struct Threads {
    look: mpsc::Sender<()>,
    ask: mpsc::Sender<Id>,
    /// The `PATH` with this person's git. Locked while the shell is asked for it.
    path: Arc<Mutex<Option<SearchPath>>>,
    /// Held while words are written, so that the last ones stay.
    writing: Arc<Mutex<()>>,
}

pub(super) struct Nudged {
    look: mpsc::Receiver<()>,
    ask: mpsc::Receiver<Id>,
}

impl Threads {
    pub fn new() -> (Self, Nudged) {
        let (look, looks) = mpsc::channel();
        let (ask, asks) = mpsc::channel();
        let threads = Threads {
            look,
            ask,
            path: Arc::default(),
            writing: Arc::default(),
        };
        let nudged = Nudged {
            look: looks,
            ask: asks,
        };
        (threads, nudged)
    }
}

/// What this window knows of the projects, and what it is doing with them.
#[derive(Default)]
pub(super) struct Live {
    known: BTreeMap<Id, Known>,
    /// Whether anybody has looked.
    looked: bool,
    /// The releases that name a branch, and how they stand to the projects.
    releases: Arc<Vec<Release>>,
    stands: BTreeMap<ReleaseRef, Stand>,
    /// Those that a repository was asked for, because nobody here knew their commits.
    sought: BTreeSet<ReleaseRef>,
    /// The release that this window has opened last as each of these branches.
    opened: BTreeMap<At, ReleaseRef>,
    /// Why they can't be read.
    problem: Option<String>,
    /// Counts what this window has done, so that a look from before that doesn't undo it.
    clock: u64,
    /// When this window last did something with a project or a branch.
    done: BTreeMap<(Id, Option<String>), u64>,
    working: BTreeMap<At, (Work, Flag)>,
    /// How far the work with a branch is over the network.
    how_far: BTreeMap<At, String>,
    failed: BTreeMap<At, Failed>,
    remarks: BTreeMap<At, Vec<String>>,
    /// What was discarded last, until somebody goes on.
    undo: BTreeMap<At, Undo>,
    /// Where the folder has started again without the person's work.
    left: BTreeMap<At, Left>,
    /// The side branches that something set aside went to.
    sent_as_it_was: BTreeMap<At, Vec<String>>,
    ended: BTreeMap<At, u64>,
    /// Typed words that aren't on the disk yet.
    typed: BTreeMap<At, String>,
    said: BTreeMap<At, u64>,
    adding: Option<(Adding, Flag)>,
    not_added: Option<NotAdded>,
    /// Projects that something is being done with as a whole.
    busy: BTreeSet<Id>,
    asked: BTreeMap<Id, Asked>,
    log: Option<At>,
    /// The window closes. Nothing begins by itself any more.
    stop: Flag,
    /// The second thread is at it.
    caring: bool,
}

/// A project as it was at the last look.
#[derive(Clone, Debug, PartialEq)]
struct Known {
    project: core::Project,
    problem: Option<String>,
    asked: Option<Timestamp>,
    tips: Vec<(String, Tip)>,
    /// By commit.
    how: BTreeMap<String, HowToOpen>,
    trees: BTreeMap<String, Tree>,
}

#[derive(Clone, Debug, PartialEq)]
struct Tree {
    here: Here,
    how: HowToOpen,
}

/// What came of the second thread's work.
#[derive(Default, PartialEq)]
struct Asked {
    error: Option<String>,
    not_sent: BTreeMap<String, (String, Option<Decision>)>,
}

struct Failed {
    problem: Problem,
    /// What it was about.
    work: Option<Work>,
    /// The release that was opened, if it was one.
    release: Option<ReleaseRef>,
    /// Changes were set aside for it all the same.
    aside: bool,
    between: Between,
}

/// The commits that something came between: the one here, and where the branch was in the
/// repository. A press fetches first, and this window can hear only later what that brought. So
/// where the branch was before counts too, until the window has caught up.
struct Between {
    here: Option<String>,
    tips: Vec<Option<String>>,
}

/// What came of something that somebody asked for.
enum Done {
    Nothing,
    Say(String),
    Conflict(Vec<String>),
    Rewritten,
    /// This was set aside and doesn't fit into the folder because of these files.
    Unfit(Id, Vec<String>),
    /// This can be brought back with a press.
    Discarded(Undo),
    /// Somebody can decide about this now.
    Ask(Leaving),
    Program(Opened),
    /// That, but in another project than the one that was likely.
    In(At, Box<Done>),
}

/// The releases that name a branch, read again only when one came or went, and compared with the
/// projects only when something has changed there.
#[derive(Default)]
struct Named {
    refs: Vec<ReleaseRef>,
    releases: Arc<Vec<Release>>,
    compared: Option<Vec<Seen>>,
    stands: BTreeMap<ReleaseRef, Stand>,
}

/// What a stand depends on in a project.
#[derive(PartialEq)]
struct Seen {
    project: core::Project,
    tips: Vec<(String, String)>,
    trees: Vec<(String, Option<String>)>,
}

impl Seen {
    fn of(known: &Known) -> Self {
        let tips = known.tips.iter();
        let trees = known.trees.iter();
        Seen {
            project: known.project.clone(),
            tips: tips
                .map(|(b, tip)| (b.clone(), tip.commit.clone()))
                .collect(),
            trees: trees
                .map(|(b, tree)| (b.clone(), tree.here.tree.commit.clone()))
                .collect(),
        }
    }
}

impl Named {
    fn look(
        &mut self,
        projects: &core::Projects,
        found: &BTreeMap<Id, Known>,
        before: &BTreeMap<ReleaseRef, Stand>,
        patience: Patience<'_>,
    ) -> Result<()> {
        let store = projects.store();
        let refs = store.release_refs()?;
        if self.refs != refs {
            let mut releases = Vec::new();
            for source in store.all_trusted()? {
                // One that can't be read has nothing to open.
                releases.extend(source.releases().unwrap_or_default().releases);
            }
            releases.retain(|r| r.record().checkout.is_some());
            self.releases = Arc::new(releases);
            self.refs = refs;
            self.compared = None;
        }
        let now: Vec<_> = found.values().map(Seen::of).collect();
        if self.compared.as_ref() != Some(&now) {
            let trees = found.values().flat_map(|known| known.trees.values());
            let trees: Vec<_> = trees.map(|tree| tree.here.tree.clone()).collect();
            let all: Vec<_> = self.releases.iter().collect();
            let standings = projects.standings(&all, &trees, patience)?;
            // The next look asks again.
            let is_settled = !standings.iter().any(|standing| standing.is_unsettled);
            let stands = standings.into_iter();
            self.stands = stands.map(|now| stand(now, before)).collect();
            self.compared = is_settled.then_some(now);
        }
        Ok(())
    }
}

impl Known {
    fn tip(&self, branch: &str) -> Option<&Tip> {
        let mut tips = self.tips.iter();
        Some(&tips.find(|(name, _)| name == branch)?.1)
    }
}

impl Live {
    /// Whether something goes on that shouldn't be broken off when the window closes.
    pub fn is_changing(&self) -> bool {
        let mut working = self.working.values();
        !self.busy.is_empty() || working.any(|(work, _)| !matches!(work, Work::Opening { .. }))
    }

    fn is_beginning(&self) -> bool {
        let mut working = self.working.values();
        self.caring
            || self.adding.is_some()
            || working.any(|(work, _)| matches!(work, Work::Opening { .. }))
    }

    fn tree(&self, at: &At) -> Option<&Tree> {
        self.known.get(&at.project)?.trees.get(&at.branch)
    }

    /// Where the branch is in the repository, as far as this window has heard.
    fn tip(&self, at: &At) -> Option<String> {
        let tip = self.known.get(&at.project)?.tip(&at.branch)?;
        Some(tip.commit.clone())
    }

    /// `tips` are those that the branch had besides the one that is known now.
    fn between(&self, at: &At, tips: impl IntoIterator<Item = Option<String>>) -> Between {
        let tree = self.tree(at);
        Between {
            here: tree.and_then(|tree| tree.here.tree.commit.clone()),
            tips: tips.into_iter().chain([self.tip(at)]).collect(),
        }
    }

    /// Whether neither side has moved since.
    fn is_still(&self, at: &At, between: &Between) -> bool {
        let tree = self.tree(at);
        let here = tree.and_then(|tree| tree.here.tree.commit.as_ref());
        between.here.as_ref() == here && between.tips.contains(&self.tip(at))
    }

    /// Notes that this window has done something with a project or one of its branches.
    fn touch(&mut self, project: &Id, branch: Option<&str>) {
        self.clock += 1;
        let key = (project.clone(), branch.map(str::to_owned));
        self.done.insert(key, self.clock);
    }

    fn is_newer(&self, began: u64, project: &Id, branch: Option<&str>) -> bool {
        let key = (project.clone(), branch.map(str::to_owned));
        self.done.get(&key).is_some_and(|at| *at > began)
    }

    /// Takes over what a look has found that began at `began`. Says whether that is new.
    fn learn(&mut self, began: u64, mut found: BTreeMap<Id, Known>) -> bool {
        for (name, old) in &self.known {
            if self.is_newer(began, name, None) {
                match found.get_mut(name) {
                    Some(new) => new.project = old.project.clone(),
                    None => drop(found.insert(name.clone(), old.clone())),
                }
            }
            let Some(new) = found.get_mut(name) else {
                continue;
            };
            for (branch, tree) in &old.trees {
                if self.is_newer(began, name, Some(branch)) {
                    new.trees.insert(branch.clone(), tree.clone());
                }
            }
            let undone = |branch: &str| {
                self.is_newer(began, name, Some(branch)) && !old.trees.contains_key(branch)
            };
            new.trees.retain(|branch, _| !undone(branch));
        }
        // The press that adds one shows it, with everything else that this changes.
        if let Some((adding, _)) = &self.adding
            && !self.known.contains_key(&adding.name)
        {
            found.remove(&adding.name);
        }
        // One that was removed here while somebody looked.
        found.retain(|name, _| self.known.contains_key(name) || !self.is_newer(began, name, None));
        if self.known == found {
            return false;
        }
        let before = std::mem::replace(&mut self.known, found);
        for (name, known) in &before {
            for (branch, tree) in &known.trees {
                let at = At::new(name, branch);
                self.note_end(&at, tree.here.tree.running);
                let now = self.tree(&at).map(|tree| tree.here.tree.running);
                if now.is_some_and(|now| now != tree.here.tree.running) {
                    // For whoever has looked at this branch meanwhile and saw it before that.
                    self.touch(name, Some(branch));
                }
            }
        }
        self.forget_solved();
        true
    }

    /// The same for how the releases stand to the projects. Before the rest, which can note more
    /// that this window knows better.
    fn learn_stands(&mut self, began: u64, mut found: BTreeMap<ReleaseRef, Stand>) -> bool {
        for (release, old) in &self.stands {
            let is_newer = old
                .at
                .as_ref()
                .is_some_and(|at| self.is_newer(began, &at.project, Some(&at.branch)));
            if let Some(stand) = found.get_mut(release).filter(|_| is_newer) {
                *stand = old.clone();
            }
        }
        // A project can have come since.
        let done = self.done.iter();
        if done
            .filter(|((_, branch), _)| branch.is_none())
            .any(|(_, at)| *at > began)
        {
            found.retain(|_, stand| stand.commit != Whereabouts::NoProject);
        }
        std::mem::replace(&mut self.stands, found) != self.stands
    }

    /// The projects to ask for releases whose commits aren't here. Once for each of these.
    fn seek(&mut self) -> BTreeSet<Id> {
        let missing = self.stands.iter().filter_map(|(release, stand)| {
            let at = stand.at.as_ref()?;
            let is_missing = stand.commit == Whereabouts::NotHere && !self.sought.contains(release);
            is_missing.then(|| (release.clone(), at.project.clone()))
        });
        let missing: Vec<_> = missing.collect();
        let (releases, projects): (Vec<_>, _) = missing.into_iter().unzip();
        self.sought.extend(releases);
        projects
    }

    /// Takes over how one folder is, from a look that began at `began`.
    fn set_tree(&mut self, began: u64, at: &At, mut tree: Option<Tree>) {
        // Two looks can overlap the end of a program. It ends once.
        if self.is_newer(began, &at.project, Some(&at.branch))
            && let Some(known) = self.tree(at).map(|tree| tree.here.tree.running)
            && let Some(tree) = &mut tree
        {
            tree.here.tree.running = known;
        }
        self.touch(&at.project, Some(&at.branch));
        let Some(known) = self.known.get_mut(&at.project) else {
            return;
        };
        let before = match tree {
            Some(tree) => known.trees.insert(at.branch.clone(), tree),
            None => known.trees.remove(&at.branch),
        };
        let was_running = before.is_some_and(|tree| tree.here.tree.running);
        self.note_end(at, was_running);
        self.forget_solved();
    }

    fn note_end(&mut self, at: &At, was_running: bool) {
        let tree = self.tree(at);
        if was_running && tree.is_some_and(|tree| !tree.here.tree.running) {
            *self.ended.entry(at.clone()).or_default() += 1;
        }
    }

    /// Something else than a press here can have solved a problem.
    fn forget_solved(&mut self) {
        let failed = std::mem::take(&mut self.failed);
        let stays = |at: &At, failed: &Failed| {
            let tree = self.tree(at).map(|tree| &tree.here.tree);
            match (&failed.problem, &failed.work) {
                (Problem::Conflict { .. } | Problem::Rewritten, _) => {
                    self.is_still(at, &failed.between)
                }
                // It can be gone, and other changes in the folder can make room for it.
                (Problem::Unfit { aside, .. }, _) => {
                    let mut asides = tree.iter().flat_map(|tree| &tree.aside);
                    let here = tree.and_then(|tree| tree.commit.as_ref());
                    asides.any(|one| one.id == *aside) && failed.between.here.as_ref() == here
                }
                (_, Some(Work::Sending)) => tree.is_some_and(Worktree::has_unsent),
                (_, Some(Work::SettingAside | Work::Discarding)) => {
                    tree.is_some_and(|tree| !tree.changed.is_empty() || !tree.aside.is_empty())
                }
                (_, Some(Work::BringingBack | Work::SendingAside(_))) => {
                    tree.is_some_and(|tree| !tree.aside.is_empty())
                }
                (_, Some(Work::Opening { .. }) | None) => !tree.is_some_and(|tree| tree.running),
                (_, Some(_)) => tree.is_some(),
            }
        };
        self.failed = failed
            .into_iter()
            .filter(|(at, failed)| stays(at, failed))
            .collect();
    }

    /// Everything there is to show, without the log.
    pub fn shown(&self) -> Projects {
        Projects {
            all: self
                .known
                .iter()
                .map(|(name, k)| self.show(name, k))
                .collect(),
            stands: self.stands.clone(),
            looked: self.looked,
            adding: self.adding.as_ref().map(|(adding, stop)| Adding {
                stopping: stop.load(Ordering::Relaxed),
                ..adding.clone()
            }),
            not_added: self.not_added.clone(),
            problem: self.problem.clone(),
            log: None,
        }
    }

    fn show(&self, name: &Id, known: &Known) -> Project {
        let asked = self.asked.get(name);
        let trees = known.trees.iter().map(|(branch, tree)| {
            let mut here = tree.here.clone();
            let not_sent = asked.and_then(|asked| asked.not_sent.get(branch));
            let counts = known.project.auto && here.tree.has_unsent();
            here.not_sent = not_sent.filter(|_| counts).cloned();
            (branch.clone(), here)
        });
        let mut branches = project::arrange(known.tips.iter().cloned(), trees.collect(), name);
        // A release can be opened before anybody here has heard of its branch.
        let busy = self.working.keys().chain(self.failed.keys());
        for at in busy.filter(|at| at.project == *name) {
            if !branches.iter().any(|branch| branch.at == *at) {
                branches.push(Branch::unseen(at.clone()));
            }
        }
        for branch in &mut branches {
            let at = &branch.at;
            branch.how = match (known.trees.get(&at.branch), &branch.tip) {
                (Some(tree), _) => Some(tree.how.clone()),
                (None, Some(tip)) => known.how.get(&tip.commit).cloned(),
                (None, None) => None,
            };
            branch.work = self.working.get(at).map(|(work, stop)| match work {
                Work::Opening { step, release, .. } => Work::Opening {
                    release: release.clone(),
                    step: step.clone(),
                    stopping: stop.load(Ordering::Relaxed),
                },
                work => work.clone(),
            });
            branch.how_far = self.how_far.get(at).cloned();
            let failed = self.failed.get(at);
            branch.problem = failed.map(|failed| failed.problem.clone());
            branch.problem_of = failed.and_then(|failed| failed.release.clone());
            branch.aside_all_the_same = failed.is_some_and(|failed| failed.aside);
            branch.opened = self.opened.get(at).cloned();
            branch.remarks = self.remarks.get(at).cloned().unwrap_or_default();
            branch.undo = self.undo.get(at).cloned();
            branch.left = self.left.get(at).cloned();
            branch.sent_as_it_was = self.sent_as_it_was.get(at).cloned().unwrap_or_default();
            branch.ended = self.ended.get(at).copied().unwrap_or_default();
            branch.said = self.said.get(at).copied().unwrap_or_default();
        }
        Project {
            name: name.clone(),
            url: known.project.url.to_string(),
            dir: known.project.dir.clone(),
            auto: known.project.auto,
            busy: self.busy.contains(name),
            unasked: asked.and_then(|asked| asked.error.clone()),
            asked: known.asked,
            problem: known.problem.clone(),
            branches,
        }
    }
}

/// That of a person who waits. The second thread can have the same repository for a while.
fn patience(stop: &AtomicBool) -> Patience<'_> {
    Patience {
        lock: Duration::from_secs(90),
        ..Patience::of_a_person(stop)
    }
}

/// Whether its branch has left a release behind: merged with squash, or rewritten.
fn is_left(stand: &Stand) -> bool {
    matches!(
        stand.commit,
        Whereabouts::NotOnBranch | Whereabouts::OnNoBranch
    )
}

/// How a release stands, for the page. That its branch lacks it counts only once nobody is asking
/// the repository, unless that was known before.
fn stand(now: Standing, before: &BTreeMap<ReleaseRef, Stand>) -> (ReleaseRef, Stand) {
    let is_unsettled = now.is_unsettled;
    let (release, mut stand) = Stand::of(now);
    if is_unsettled && is_left(&stand) {
        match before.get(&release) {
            Some(old) if is_left(old) => {}
            Some(old) => stand = old.clone(),
            None => {
                stand.commit = Whereabouts::NotHere;
                stand.brings = None;
            }
        }
    }
    (release, stand)
}

/// How a folder is, with what the page shows of it. `before` is what was known of it.
fn tree(
    projects: &core::Projects,
    worktree: Worktree,
    before: Option<&Tree>,
    patience: Patience<'_>,
) -> Tree {
    let is_same = |old: &&Tree| {
        let old = &old.here.tree;
        (&old.commit, old.new, old.rewritten)
            == (&worktree.commit, worktree.new, worktree.rewritten)
    };
    let is_behind = worktree.new > 0 || worktree.rewritten;
    let new = match before.filter(is_same) {
        _ if !is_behind => Vec::new(),
        // The same number can be of other commits, after somebody rewrote the branch.
        Some(old) if !worktree.rewritten => old.here.new.clone(),
        _ => {
            let new = projects.new_commits(&worktree, NEW_SHOWN, patience);
            new.unwrap_or_default()
        }
    };
    let draft = projects.draft(&worktree.project, &worktree.branch);
    Tree {
        how: projects.how_to_open_tree(&worktree),
        here: Here {
            sent: projects.sent_at(&worktree),
            tree: worktree,
            new,
            // Nobody can do anything about one that can't be read.
            draft: draft.ok().flatten(),
            not_sent: None,
        },
    }
}

/// Everything about a project. The branches are listed again only when somebody has asked for them.
fn know(
    projects: &core::Projects,
    watched: Watched,
    before: Option<&Known>,
    patience: Patience<'_>,
) -> Known {
    let Watched {
        project,
        worktrees,
        error,
    } = watched;
    let name = project.name.clone();
    let asked = projects.fetched(&name);
    let now = Timestamp::now();
    let is_fresh = asked.is_none_or(|at| now.duration_since(at).as_secs().abs() < FRESH);
    let mut known = Known {
        project,
        problem: error.map(|error| model::plain(&model::sentence(&error))),
        asked,
        tips: Vec::new(),
        how: BTreeMap::new(),
        trees: BTreeMap::new(),
    };
    for seen in worktrees {
        let old = before.and_then(|before| before.trees.get(&seen.worktree.branch));
        let branch = seen.worktree.branch.clone();
        let tree = match old {
            // Somebody is at work in the folder, and the look only repeats what it saw before that.
            // What is known here can be newer. An end counts when the changes are read with it.
            Some(old) if seen.busy => old.clone(),
            _ => tree(projects, seen.worktree, old, patience),
        };
        known.trees.insert(branch, tree);
    }
    // Somebody is at work in these, and the watcher hasn't seen them before that. It leaves them out.
    for branch in projects.open_branches(&name).unwrap_or_default() {
        if known.trees.contains_key(&branch) {
            continue;
        }
        let found = match before {
            // One that is new is still being made.
            Some(before) => before.trees.get(&branch).cloned(),
            None => {
                let now = projects.status(&name, &branch, patience).ok();
                let whole = now.filter(|now| now.trouble.is_none());
                whole.map(|now| tree(projects, now, None, patience))
            }
        };
        known.trees.extend(found.map(|tree| (branch, tree)));
    }
    if let Some(before) = before.filter(|before| before.asked == asked && !is_fresh) {
        known.tips.clone_from(&before.tips);
        known.how.clone_from(&before.how);
        return known;
    }
    match projects.branches(&name, patience) {
        Ok(branches) => {
            let tips = branches.into_iter().map(|branch| {
                let tip = Tip {
                    commit: branch.commit,
                    subject: model::plain(&branch.subject),
                    author: model::plain(&branch.author),
                    committed: branch.committed,
                };
                (branch.branch, tip)
            });
            known.tips = tips.collect();
        }
        Err(e) => known.problem = Some(words(&e)),
    }
    let commits: BTreeSet<&str> = known.tips.iter().map(|(_, tip)| &*tip.commit).collect();
    let before = before.map(|before| &before.how);
    let mut asked = Vec::new();
    for commit in commits {
        match before.and_then(|before| before.get(commit)) {
            Some(how) => drop(known.how.insert(commit.to_owned(), how.clone())),
            None => asked.push(commit),
        }
    }
    // Without it the button says only “Open”.
    let how = projects.how_to_open(&name, &asked, patience);
    known.how.extend(how.unwrap_or_default());
    known
}

/// Projects on a store, made again when the store or the `PATH` is another one.
#[derive(Default)]
struct Kept(Option<(SearchPath, core::Projects)>);

impl super::Work {
    pub(super) fn follow_projects(&self, nudged: Nudged, alive: &Weak<()>) {
        let (work, still) = (self.clone(), alive.clone());
        let Nudged { look, ask } = nudged;
        thread::spawn(move || work.look_at_projects(&look, &still));
        let (work, still) = (self.clone(), alive.clone());
        thread::spawn(move || work.care_for_projects(&ask, &still));
    }

    pub(super) fn look_again(&self) {
        let _ = self.projects.look.send(());
    }

    /// With this person's git. `fresh` if a program is going to have that `PATH`.
    fn open_projects(&self, stop: &Flag, fresh: bool) -> Result<core::Projects> {
        let store = Store::open(&self.root)?;
        Ok(core::Projects::new(store, self.path_of_git(stop, fresh)))
    }

    fn path_of_git(&self, stop: &Flag, fresh: bool) -> SearchPath {
        let known = &self.projects.path;
        let mut known = known.lock().unwrap_or_else(PoisonError::into_inner);
        match &*known {
            Some(path) if !fresh => path.clone(),
            _ => {
                let path = self.search_path(stop);
                // One that was broken off says nothing.
                if !stop.load(Ordering::Relaxed) {
                    *known = Some(path.clone());
                }
                path
            }
        }
    }

    /// None if there are no projects. Then nobody has to look for a git either.
    fn kept_projects<'a>(&self, kept: &'a mut Kept) -> Result<Option<&'a core::Projects>> {
        let there = Store::exists(&self.root)
            && core::Projects::are_there(&match &kept.0 {
                Some((_, projects)) => projects.store().clone(),
                None => Store::open(&self.root)?,
            })?;
        if !there {
            kept.0 = None;
            return Ok(None);
        }
        let path = self.path_of_git(&Flag::default(), false);
        if kept.0.as_ref().is_none_or(|(old, _)| *old != path) {
            let store = Store::open(&self.root)?;
            kept.0 = Some((path.clone(), core::Projects::new(store, path)));
        }
        Ok(kept.0.as_ref().map(|(_, projects)| projects))
    }

    // Looking

    fn look_at_projects(&self, nudged: &mpsc::Receiver<()>, alive: &Weak<()>) {
        let mut kept = Kept::default();
        let mut named = Named::default();
        let mut watcher = Watcher::new(core::Pace {
            // The other thread does that.
            quiet: Duration::MAX,
            fetch: None,
            network: self.pace.projects.network.network,
        });
        while alive.strong_count() > 0 {
            let changed = match self.look_once(&mut kept, &mut named, &mut watcher) {
                Ok(changed) => changed,
                Err(e) => {
                    let problem = Some(words(&e));
                    let live = &mut locked(&self.live).projects;
                    std::mem::replace(&mut live.problem, problem.clone()) != problem
                }
            };
            if changed {
                self.wake(Wake::Show);
            }
            let _ = nudged.recv_timeout(self.pace.projects.look);
            while nudged.try_recv().is_ok() {}
        }
    }

    fn look_once(&self, kept: &mut Kept, named: &mut Named, watcher: &mut Watcher) -> Result<bool> {
        let (began, before, stands) = {
            let live = &locked(&self.live).projects;
            (live.clock, live.known.clone(), live.stands.clone())
        };
        let mut found = BTreeMap::new();
        let mut problem = None;
        let kept = self.kept_projects(kept)?;
        if let Some(projects) = kept {
            let unreadable = projects.unreadable()?.into_iter();
            let unreadable = unreadable.map(|(name, e)| format!("{name}: {}", words(&e)));
            let unreadable: Vec<_> = unreadable.collect();
            problem = (!unreadable.is_empty()).then(|| unreadable.join("\n"));
            let stop = AtomicBool::new(false);
            let patience = patience(&stop);
            for watched in watcher.look(projects, &stop)? {
                let name = watched.project.name.clone();
                let known = know(projects, watched, before.get(&name), patience);
                found.insert(name, known);
            }
            named.look(projects, &found, &stands, patience)?;
        } else {
            *named = Named::default();
        }
        let live = &mut locked(&self.live).projects;
        let is_first = !std::mem::replace(&mut live.looked, true);
        let is_new = std::mem::replace(&mut live.problem, problem.clone()) != problem;
        live.releases = named.releases.clone();
        let stands = live.learn_stands(began, named.stands.clone());
        let known = live.learn(began, found);
        for project in live.seek() {
            let _ = self.projects.ask.send(project);
        }
        Ok(is_first || is_new || stands || known)
    }

    /// Asks the repositories now and then, and sends where somebody has switched that on.
    fn care_for_projects(&self, asked: &mpsc::Receiver<Id>, alive: &Weak<()>) {
        let mut kept = Kept::default();
        let mut watcher = Watcher::new(self.pace.projects.network);
        while alive.strong_count() > 0 {
            let stop = {
                let live = &mut locked(&self.live).projects;
                live.caring = !live.stop.load(Ordering::Relaxed);
                live.stop.clone()
            };
            // Why it can't be read the other thread says.
            let projects = self.kept_projects(&mut kept).ok().flatten();
            let looked = projects.map(|projects| watcher.look(projects, &stop));
            let changed = {
                let live = &mut locked(&self.live).projects;
                live.caring = false;
                match looked {
                    Some(Ok(all)) if !stop.load(Ordering::Relaxed) => live.hear(all),
                    _ => false,
                }
            };
            if changed {
                self.wake(Wake::Show);
            }
            self.look_again();
            let mut next = asked.recv_timeout(self.pace.projects.care).ok();
            while let Some(project) = next {
                watcher.ask_now(&project);
                next = asked.try_recv().ok();
            }
        }
    }

    /// What the program of a branch has printed, if somebody is looking at that.
    pub(super) fn program_log(&self) -> Option<(At, String)> {
        let (at, path) = {
            let live = &locked(&self.live).projects;
            let at = live.log.clone()?;
            let path = live.tree(&at)?.here.tree.log.clone()?;
            (at, path)
        };
        let log = run::end_of_log(&path, LOG_LINES).ok()?;
        Some((at, model::plain(&log)))
    }

    /// Before the window closes: breaks off what has only begun. A program that was opened goes on.
    pub(super) fn stop_projects(&self) {
        let begin = Instant::now();
        loop {
            {
                let live = &locked(&self.live).projects;
                live.stop.store(true, Ordering::Relaxed);
                if let Some((_, stop)) = &live.adding {
                    stop.store(true, Ordering::Relaxed);
                }
                let working = live.working.values();
                for (_, stop) in working.filter(|(work, _)| matches!(work, Work::Opening { .. })) {
                    stop.store(true, Ordering::Relaxed);
                }
                if !live.is_beginning() || begin.elapsed() >= LAST_RUNS {
                    return;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    // Doing

    pub(super) fn project(&self, what: Do) {
        match what {
            Do::ShowLog(at) => {
                locked(&self.live).projects.log = at;
                self.wake(Wake::Show);
            }
            Do::StopAdding => {
                if let Some((_, stop)) = &locked(&self.live).projects.adding {
                    stop.store(true, Ordering::Relaxed);
                }
                self.wake(Wake::Show);
            }
            Do::StopOpening(at) => {
                let live = locked(&self.live);
                if let Some((Work::Opening { .. }, stop)) = live.projects.working.get(&at) {
                    stop.store(true, Ordering::Relaxed);
                }
                drop(live);
                self.wake(Wake::Show);
            }
            Do::Add { name, url, dir } => self.add_project(name, url, dir),
            Do::AskToRemove(name) => self.with_project(name, |_, projects, name| {
                let stop = AtomicBool::new(false);
                let files = projects.before_closing(name, None, patience(&stop))?;
                let target = Removable::Project(name.clone());
                let changes = Vec::new();
                Ok(Done::Ask(Leaving {
                    target,
                    files,
                    changes,
                }))
            }),
            Do::Remove(name, files) => self.with_project(name, move |work, projects, name| {
                let stop = AtomicBool::new(false);
                let closed = projects.remove(name, Agreed::To(&files), patience(&stop))?;
                let text = format!("{name} is removed from this computer.");
                Ok(work.removed(text, &closed))
            }),
            Do::SetAuto(name, auto) => self.with_project(name, move |work, projects, name| {
                let stop = AtomicBool::new(false);
                let project = projects.set_auto(name, auto, patience(&stop))?;
                let live = &mut locked(&work.live).projects;
                live.touch(name, None);
                if let Some(known) = live.known.get_mut(name) {
                    known.project = project;
                }
                Ok(Done::Nothing)
            }),
            Do::Ask(name) => self.with_project(name, |work, projects, name| {
                let stop = locked(&work.live).projects.stop.clone();
                projects.fetch(name, patience(&stop))?;
                locked(&work.live)
                    .projects
                    .asked
                    .entry(name.clone())
                    .or_default()
                    .error = None;
                let _ = work.projects.ask.send(name.clone());
                Ok(Done::Nothing)
            }),
            Do::Open { at, anyway } => {
                let work = Work::Opening {
                    release: None,
                    step: String::new(),
                    stopping: false,
                };
                self.with_branch(at, work, move |work, projects, at, patience| {
                    let opening = Opening {
                        anyway,
                        ..Opening::default()
                    };
                    let opened = work.telling_steps(at, patience, |offered| {
                        projects.open(&at.project, &at.branch, opening, offered, patience)
                    });
                    Ok(Done::Program(opened?))
                });
            }
            Do::OpenRelease {
                release,
                at,
                anyway,
                words,
            } => {
                let work = Work::Opening {
                    release: Some(release.clone()),
                    step: String::new(),
                    stopping: false,
                };
                self.with_branch(at, work, move |work, projects, at, patience| {
                    let opening = Opening {
                        anyway,
                        aside: true,
                        words: Some(&words).filter(|w| !w.is_empty()).map(|w| &**w),
                    };
                    work.open_release(projects, &release, at, opening, patience)
                });
            }
            Do::KeepWords(at, words) => {
                // In the order in which they come. Who writes them takes the last.
                locked(&self.live).projects.typed.insert(at.clone(), words);
                self.aside(move |work| work.write_words(&at));
            }
            Do::Send { at, words, large } => {
                self.with_branch(at, Work::Sending, move |work, projects, at, patience| {
                    let commit = |live: &Live| live.tree(at)?.here.tree.commit.clone();
                    let before = commit(&locked(&work.live).projects);
                    let sending = Sending {
                        message: Some(&words),
                        large,
                    };
                    let sent = projects.send(&at.project, &at.branch, sending, patience);
                    let is_said = match &sent {
                        Ok(sent) => sent.files > 0,
                        // It can have been committed all the same, and then the words are in it.
                        Err(_) => {
                            let now = projects.status(&at.project, &at.branch, patience);
                            now.is_ok_and(|now| now.commit.is_some() && now.commit != before)
                        }
                    };
                    if is_said {
                        work.forget_words(projects, at, &words);
                    }
                    let text = project::sent_text(&sent?);
                    Ok(text.map_or(Done::Nothing, Done::Say))
                })
            }
            Do::Get { at, words } => {
                self.with_branch(at, Work::Getting, move |_, projects, at, patience| {
                    let getting = Getting {
                        aside: true,
                        words: Some(&*words).filter(|words| !words.is_empty()),
                    };
                    let got = projects.get_new(&at.project, &at.branch, getting, patience)?;
                    Ok(match got.got {
                        Got::Conflict { files } => Done::Conflict(files),
                        Got::Rewritten { .. } => Done::Rewritten,
                        Got::Unchanged => Done::Say("There is nothing new.".into()),
                        // The page says it, for as long as somebody needs to read it.
                        Got::Again { .. } => Done::Nothing,
                        _ if got.aside.is_some() => Done::Say(
                            "The new commits are here. What you hadn't sent is set aside.".into(),
                        ),
                        Got::Moved => Done::Say("The new commits are here.".into()),
                        Got::Merged => Done::Say(
                            "The new commits are here, together with your changes.".into(),
                        ),
                    })
                });
            }
            Do::SetAside { at, words } => {
                self.with_branch(at, Work::SettingAside, move |work, projects, at, patience| {
                    let setting = SettingAside {
                        words: Some(&*words).filter(|words| !words.is_empty()),
                        ..SettingAside::default()
                    };
                    let (name, branch) = (&at.project, &at.branch);
                    let aside = projects.set_aside(name, branch, setting, patience)?;
                    work.took_words(projects, at, aside.as_ref());
                    Ok(Done::Nothing)
                });
            }
            Do::Discard { at, files, words } => {
                self.with_branch(at, Work::Discarding, move |work, projects, at, patience| {
                    let paths = files.map(|files| {
                        let files = files.into_iter().map(PathBuf::from);
                        files.collect::<Vec<_>>()
                    });
                    let setting = SettingAside {
                        paths: paths.as_deref(),
                        words: Some(&*words).filter(|words| !words.is_empty()),
                        discard: true,
                    };
                    let (name, branch) = (&at.project, &at.branch);
                    let aside = projects.set_aside(name, branch, setting, patience)?;
                    work.took_words(projects, at, aside.as_ref());
                    Ok(aside.map_or(Done::Nothing, |aside| {
                        Done::Discarded(Undo {
                            id: aside.id,
                            from_folder: true,
                        })
                    }))
                });
            }
            Do::BringBack(at, id) => {
                self.with_branch(at, Work::BringingBack, move |_, projects, at, patience| {
                    let (name, branch) = (&at.project, &at.branch);
                    let back = projects.bring_back(name, branch, Some(&id), patience)?;
                    Ok(match back {
                        BroughtBack::Back { .. } => Done::Nothing,
                        BroughtBack::Conflict { aside, files } => Done::Unfit(aside.id, files),
                    })
                });
            }
            Do::DiscardAside(at, id) => {
                self.with_branch(at, Work::Discarding, move |_, projects, at, patience| {
                    let (name, branch) = (&at.project, &at.branch);
                    let aside = projects.discard_aside(name, branch, &id, patience)?;
                    Ok(Done::Discarded(Undo {
                        id: aside.id,
                        from_folder: false,
                    }))
                });
            }
            Do::SendAside { at, id, large } => {
                let doing = Work::SendingAside(id.clone());
                self.with_branch(at, doing, move |work, projects, at, patience| {
                    let sending = Sending {
                        message: None,
                        large,
                    };
                    let (name, branch) = (&at.project, &at.branch);
                    let sent = projects.send_aside(name, branch, Some(&id), sending, patience)?;
                    let live = &mut locked(&work.live).projects;
                    let sides = live.sent_as_it_was.entry(at.clone()).or_default();
                    sides.retain(|side| *side != sent.side);
                    sides.insert(0, sent.side);
                    Ok(Done::Nothing)
                });
            }
            Do::Again(at) => self.with_branch(at, Work::StartingAgain, |_, projects, at, patience| {
                let again = projects.again(&at.project, &at.branch, patience)?;
                let branch = &at.branch;
                Ok(Done::Say(match again.new {
                    true => format!(
                        "“{branch}” is here as its newest commit has it. What you had stays on {}.",
                        again.before
                    ),
                    false => format!("“{branch}” was like that already."),
                }))
            }),
            Do::AskToClose(at) => {
                self.with_branch(at, Work::Looking, |_, projects, at, patience| {
                    let (name, branch) = (&at.project, &*at.branch);
                    let files = projects.before_discarding_and_closing(name, branch, patience)?;
                    let changes = projects.status(name, branch, patience)?;
                    let size = |path: &str| {
                        let path = changes.dir.join(path);
                        std::fs::symlink_metadata(path).map_or(0, |meta| meta.len())
                    };
                    let changed = changes.changed.iter();
                    let changes = changed.map(|c| (c.clone(), size(&c.path))).collect();
                    let target = Removable::Folder(at.clone());
                    Ok(Done::Ask(Leaving {
                        target,
                        files,
                        changes,
                    }))
                });
            }
            Do::Close(at, files, changes) => {
                self.with_branch(at, Work::Removing, move |work, projects, at, patience| {
                    let closed = close_folder(projects, at, &files, &changes, patience)?;
                    locked(&work.live).projects.sent_as_it_was.remove(at);
                    let branch = &at.branch;
                    let text = match closed.was_there {
                        true => format!("The folder of “{branch}” is removed."),
                        false => format!(
                            "The folder of “{branch}” wasn't there any more. If you moved it, it is where you put it."
                        ),
                    };
                    Ok(work.removed(text, &[closed]))
                });
            }
        }
    }

    /// What was typed is with what was set aside now, and comes back with it.
    fn took_words(&self, projects: &core::Projects, at: &At, aside: Option<&Aside>) {
        if let Some(words) = aside.and_then(|aside| aside.words.as_ref()) {
            self.forget_words(projects, at, words);
        }
    }

    fn ask_about(&self, leaving: Leaving) {
        let _ = self.events.try_send(Event::Leaving(leaving));
    }

    /// What to say after something was removed. If files are left, that stays until it is read.
    fn removed(&self, text: String, closed: &[Closed]) -> Done {
        match project::left_behind(closed) {
            Some(left) => {
                self.tell(format!("{text} {left}"), true);
                Done::Nothing
            }
            None => Done::Say(text),
        }
    }

    /// Keeps what was typed last about a branch, for the next window.
    pub(super) fn keep_words(&self, at: At, words: String) {
        locked(&self.live).projects.typed.insert(at.clone(), words);
        self.write_words(&at);
    }

    fn write_words(&self, at: &At) {
        let writing = &self.projects.writing;
        let _one = writing.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(typed) = locked(&self.live).projects.typed.remove(at) else {
            return;
        };
        let projects = self.open_projects(&Flag::default(), false);
        let kept = projects.and_then(|p| p.keep_draft(&at.project, &at.branch, &typed));
        if let Err(e) = kept {
            let text = format!(
                "What you typed about “{}” is only in this window. {}",
                at.branch,
                words(&e)
            );
            self.tell(text, true);
        }
    }

    /// These words are in a commit now. Others that were typed since stay.
    fn forget_words(&self, projects: &core::Projects, at: &At, said: &str) {
        let writing = &self.projects.writing;
        let _one = writing.lock().unwrap_or_else(PoisonError::into_inner);
        {
            let live = &mut locked(&self.live).projects;
            *live.said.entry(at.clone()).or_default() += 1;
            if live.typed.get(at).is_some_and(|typed| typed.trim() == said) {
                live.typed.remove(at);
            }
        }
        let kept = projects.draft(&at.project, &at.branch).ok().flatten();
        if kept.is_some_and(|kept| kept.trim() == said)
            && let Err(e) = projects.drop_draft(&at.project, &at.branch)
        {
            self.tell(words(&e), true);
        }
    }

    fn add_project(&self, name: Id, url: Address, dir: Option<PathBuf>) {
        let stop = Flag::default();
        {
            let live = &mut locked(&self.live).projects;
            if live.adding.is_some() || live.stop.load(Ordering::Relaxed) {
                return;
            }
            live.not_added = None;
            let adding = Adding {
                name: name.clone(),
                url: url.to_string(),
                how_far: None,
                stopping: false,
            };
            live.adding = Some((adding, stop.clone()));
        }
        self.wake(Wake::Show);
        self.aside(move |work| {
            let progress = |line: &str| {
                if let Some(how_far) = project::how_far(line) {
                    let live = &mut locked(&work.live).projects;
                    if let Some((adding, _)) = &mut live.adding {
                        adding.how_far = Some(how_far);
                    }
                    work.wake(Wake::Show);
                }
            };
            let added = work.open_projects(&stop, true).and_then(|projects| {
                let patience = patience(&stop).telling(&progress);
                let project = projects.add(&url, Some(name), dir.as_deref(), patience)?;
                let watched = Watched {
                    project,
                    worktrees: Vec::new(),
                    error: None,
                };
                // It is there now, whoever wanted to stop.
                let stop = AtomicBool::new(false);
                let patience = Patience {
                    stop: &stop,
                    ..patience
                };
                Ok(know(&projects, watched, None, patience))
            });
            {
                let live = &mut locked(&work.live).projects;
                live.adding = None;
                match added {
                    Ok(known) => {
                        // Nobody knows yet which of them it is for.
                        live.stands
                            .retain(|_, stand| stand.commit != Whereabouts::NoProject);
                        let name = known.project.name.clone();
                        live.touch(&name, None);
                        live.known.insert(name, known);
                    }
                    // Who stopped it needn't hear that it stopped.
                    Err(_) if stop.load(Ordering::Relaxed) => {}
                    Err(e) => {
                        live.not_added = Some(NotAdded {
                            url: url.to_string(),
                            reason: words(&e),
                        });
                    }
                }
            }
            // The store may be new.
            work.wake(Wake::Read);
            work.look_again();
        });
    }

    /// Does something with a whole project. One thing at a time.
    fn with_project(
        &self,
        name: Id,
        what: impl FnOnce(&Self, &core::Projects, &Id) -> Result<Done> + Send + 'static,
    ) {
        if !locked(&self.live).projects.busy.insert(name.clone()) {
            return;
        }
        self.wake(Wake::Show);
        self.aside(move |work| {
            let done = work.open_projects(&Flag::default(), false);
            let done = done.and_then(|projects| {
                let done = what(work, &projects, &name);
                let is_gone = projects.get(&name).is_err_and(|e| e.kind == Kind::NotFound);
                if is_gone {
                    let live = &mut locked(&work.live).projects;
                    live.touch(&name, None);
                    live.known.remove(&name);
                }
                done
            });
            locked(&work.live).projects.busy.remove(&name);
            match done {
                Ok(Done::Say(text)) => work.tell(text, false),
                Ok(Done::Ask(leaving)) => work.ask_about(leaving),
                Ok(_) => {}
                Err(e) => work.tell(words(&e), true),
            }
            work.wake(Wake::Show);
            work.look_again();
        });
    }

    /// Does something with a branch. One thing at a time, but several branches at once.
    fn with_branch(
        &self,
        at: At,
        doing: Work,
        what: impl FnOnce(&Self, &core::Projects, &At, Patience<'_>) -> Result<Done> + Send + 'static,
    ) {
        let stop = Flag::default();
        let is_opening = matches!(doing, Work::Opening { .. });
        let release = match &doing {
            Work::Opening { release, .. } => release.clone(),
            _ => None,
        };
        let (tip, before) = {
            let live = &mut locked(&self.live).projects;
            // A double click is one.
            if live.working.contains_key(&at) || live.stop.load(Ordering::Relaxed) {
                return;
            }
            live.failed.remove(&at);
            if doing.moves_on() {
                live.left.remove(&at);
            }
            if is_opening {
                live.remarks.remove(&at);
                match &release {
                    Some(release) => drop(live.opened.insert(at.clone(), release.clone())),
                    None => drop(live.opened.remove(&at)),
                }
            }
            let working = (doing.clone(), stop.clone());
            live.working.insert(at.clone(), working);
            let before = live.tree(&at).map(|tree| tree.here.tree.clone());
            (live.tip(&at), before)
        };
        self.wake(Wake::Show);
        self.aside(move |work| {
            let hold = is_opening.then(|| work.hold());
            let progress = |line: &str| {
                if let Some(how_far) = project::how_far(line) {
                    let live = &mut locked(&work.live).projects;
                    live.how_far.insert(at.clone(), how_far);
                    work.wake(Wake::Show);
                }
            };
            let done = work.open_projects(&stop, is_opening).map(|projects| {
                let patience = patience(&stop).telling(&progress);
                let done = what(work, &projects, &at, patience);
                (done, projects)
            });
            drop(hold);
            let (done, projects) = match done {
                Ok((done, projects)) => (done, Some(projects)),
                Err(e) => (Err(e), None),
            };
            let (asked, (at, done)) = match done {
                Ok(Done::In(other, done)) => (at, (other, Ok(*done))),
                done => (at.clone(), (at, done)),
            };
            let began = work.clock();
            let now = projects.as_ref().and_then(|p| work.look_at_branch(p, &at));
            // Also if it failed after that: the program can be what didn't start.
            let brings = matches!(doing, Work::Opening { .. } | Work::Getting);
            let before = before.filter(|_| brings && asked == at);
            let made = before.zip(now.as_ref().and_then(Option::as_ref));
            let (aside, left) = match &made {
                Some((before, now)) => what_became(before, &now.here.tree),
                None => (None, None),
            };
            if let Some(projects) = &projects {
                work.took_words(projects, &at, aside.as_ref());
            }
            let stands = projects
                .as_ref()
                .zip(now.as_ref())
                .map(|(projects, now)| work.stands_of(projects, &at, now.as_ref()));
            // Both sides of a conflict, also the one that the window hasn't heard of.
            let is_apart = matches!(done, Ok(Done::Conflict(_) | Done::Rewritten));
            let tips = projects.as_ref().filter(|_| is_apart).and_then(|projects| {
                let stop = AtomicBool::new(false);
                let branches = projects.branches(&at.project, patience(&stop)).ok()?;
                let found = branches.into_iter().find(|b| b.branch == at.branch);
                let before = (asked == at).then_some(tip);
                Some(before.into_iter().chain([found.map(|b| b.commit)]))
            });
            let tips: Vec<_> = tips.into_iter().flatten().collect();
            let mut program = None;
            let mut question = None;
            {
                let live = &mut locked(&work.live).projects;
                if let Some(mut tree) = now {
                    // It may have ended already, and that is noticed below.
                    let began = match (&done, &mut tree) {
                        (Ok(Done::Program(_)), Some(tree)) => {
                            tree.here.tree.running = true;
                            live.clock
                        }
                        _ => began,
                    };
                    live.set_tree(began, &at, tree);
                }
                live.stands.extend(stands.into_iter().flatten());
                let is_left = left.is_some();
                live.left.extend(left.map(|left| (at.clone(), left)));
                live.working.remove(&asked);
                live.how_far.remove(&asked);
                if asked != at
                    && let Some(release) = live.opened.remove(&asked)
                {
                    live.opened.insert(at.clone(), release);
                }
                let between = live.between(&at, tips);
                // Also what an earlier attempt has set aside, if this one failed too.
                let is_aside = match &done {
                    Err(e) => e.aside().is_some(),
                    Ok(_) => aside.is_some(),
                };
                let failed = |live: &mut Live, problem| {
                    let work = Some(doing.clone());
                    let failed = Failed {
                        problem,
                        work,
                        release,
                        aside: is_aside,
                        between,
                    };
                    live.failed.insert(at.clone(), failed);
                };
                if doing.moves_on()
                    && matches!(done, Ok(Done::Nothing | Done::Say(_) | Done::Program(_)))
                {
                    live.undo.remove(&at);
                }
                match done {
                    // That is only around one of the others.
                    Ok(Done::Nothing | Done::In(..)) => {}
                    Ok(Done::Say(text)) => work.tell(text, false),
                    Ok(Done::Conflict(files)) => failed(live, Problem::Conflict { files }),
                    Ok(Done::Rewritten) => failed(live, Problem::Rewritten),
                    Ok(Done::Unfit(aside, files)) => failed(live, Problem::Unfit { aside, files }),
                    Ok(Done::Discarded(undo)) => drop(live.undo.insert(at.clone(), undo)),
                    Ok(Done::Ask(leaving)) => question = Some(leaving),
                    Ok(Done::Program(opened)) => {
                        live.remarks.insert(at.clone(), spoken(opened.remarks()));
                        program = Some(opened);
                    }
                    Err(_) if stop.load(Ordering::Relaxed) => {}
                    Err(e) => {
                        let problem = problem(&doing, &e, live.tree(&at), &at, is_left);
                        failed(live, problem);
                    }
                }
            }
            // Not before the answer can begin something with the branch.
            if let Some(question) = question {
                work.ask_about(question);
            }
            work.wake(Wake::Show);
            work.look_again();
            if let (Some(program), Some(projects)) = (program, projects) {
                work.watch_program(&projects, &at, program);
            }
        });
    }

    fn clock(&self) -> u64 {
        locked(&self.live).projects.clock
    }

    /// How its folder is now, or that there is none. Nothing if that can't be said.
    fn look_at_branch(&self, projects: &core::Projects, at: &At) -> Option<Option<Tree>> {
        let stop = AtomicBool::new(false);
        let patience = patience(&stop);
        match projects.status(&at.project, &at.branch, patience) {
            Ok(worktree) => {
                // Everything is asked again. It is once, and somebody has just changed it.
                Some(Some(tree(projects, worktree, None, patience)))
            }
            Err(e) if e.kind == Kind::NotFound => Some(None),
            Err(_) => None,
        }
    }

    /// How the releases of a branch stand, now that something was done with it.
    fn stands_of(
        &self,
        projects: &core::Projects,
        at: &At,
        now: Option<&Tree>,
    ) -> BTreeMap<ReleaseRef, Stand> {
        let (releases, before, mut trees) = {
            let live = &locked(&self.live).projects;
            let trees = live.known.values().flat_map(|known| known.trees.values());
            let trees = trees.map(|tree| tree.here.tree.clone());
            let trees: Vec<_> = trees.collect();
            (live.releases.clone(), live.stands.clone(), trees)
        };
        trees.retain(|tree| tree.project != at.project || tree.branch != at.branch);
        trees.extend(now.map(|tree| tree.here.tree.clone()));
        let of_branch = releases.iter().filter(|release| {
            let checkout = release.record().checkout.as_ref();
            checkout.is_some_and(|checkout| checkout.branch.to_string() == at.branch)
        });
        let of_branch: Vec<_> = of_branch.collect();
        let stop = AtomicBool::new(false);
        // If that can't be said now, the next look says it.
        let standings = projects.standings(&of_branch, &trees, patience(&stop));
        let standings = standings.unwrap_or_default().into_iter();
        standings.map(|now| stand(now, &before)).collect()
    }

    /// Opens something, and shows each step of that.
    fn telling_steps<T>(
        &self,
        at: &At,
        patience: Patience<'_>,
        open: impl FnOnce(&Offered<'_>) -> Result<T>,
    ) -> Result<T> {
        open(&Offered {
            tell: &|line| {
                let live = &mut locked(&self.live).projects;
                live.how_far.remove(at);
                if let Some((Work::Opening { step, .. }, _)) = live.working.get_mut(at) {
                    *step = model::plain(line);
                }
                self.wake(Wake::Show);
            },
            go_on: &|| match patience.stop.load(Ordering::Relaxed) {
                true => ControlFlow::Break(()),
                false => ControlFlow::Continue(()),
            },
        })
    }

    /// Opens a release as its branch. Core decides from which project, and only from one that has
    /// its commit where it belongs.
    fn open_release(
        &self,
        projects: &core::Projects,
        name: &ReleaseRef,
        at: &At,
        opening: Opening<'_>,
        patience: Patience<'_>,
    ) -> Result<Done> {
        let source = projects.store().trusted(&name.source)?;
        let release = source.release(&name.app, &name.release)?;
        let left_behind = || {
            let trees = projects.all_worktrees(patience).ok()?;
            let now = projects.standings(&[&release], &trees, patience).ok()?;
            let (_, stand) = Stand::of(now.into_iter().next()?);
            Some(stand).filter(is_left)
        };
        // The folder as it is, and nobody asks the repository for that.
        let is_here = |stand: &Stand| stand.is_in_folder() && stand.at.as_ref() == Some(at);
        let as_it_is = || {
            let opened = self.telling_steps(at, patience, |offered| {
                projects.open(&at.project, &at.branch, opening, offered, patience)
            });
            Ok(Done::Program(opened?))
        };
        let known = locked(&self.live).projects.stands.get(name).cloned();
        if known.is_some_and(|stand| is_left(&stand)) && left_behind().is_some_and(|s| is_here(&s))
        {
            return as_it_is();
        }
        let opened = self.telling_steps(at, patience, |offered| {
            projects.open_release(&release, opening, offered, patience)
        });
        let opened = match opened {
            // That can have been found only now. Its page has its own words for it, and a way on.
            Err(e) if e.kind == Kind::Unavailable && e.misfit().is_none() => {
                return match left_behind() {
                    Some(stand) if is_here(&stand) => as_it_is(),
                    Some(_) => Ok(Done::Nothing),
                    None => Err(e),
                };
            }
            opened => opened?,
        };
        let there = At::new(&opened.project, &opened.branch);
        let done = match (opened.opened, opened.got) {
            (Some(program), _) => Done::Program(program),
            (None, Some(Got::Conflict { files })) => Done::Conflict(files),
            (None, _) => Done::Rewritten,
        };
        Ok(match there == *at {
            true => done,
            false => Done::In(there, Box::new(done)),
        })
    }

    /// Until it ends. Nobody stops it from here: it can have something in it that isn't saved.
    fn watch_program(&self, projects: &core::Projects, at: &At, program: Opened) {
        let outcome = program.wait(&AtomicBool::new(false));
        let mut began = self.clock();
        let mut now = self.look_at_branch(projects, at);
        // A git that another thread starts just now has the program's lock too, for a moment.
        for _ in 0..LET_GO {
            if !matches!(&now, Some(Some(tree)) if tree.here.tree.running) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
            began = self.clock();
            now = self.look_at_branch(projects, at);
        }
        {
            let live = &mut locked(&self.live).projects;
            if let Some(tree) = now {
                live.set_tree(began, at, tree);
            }
            // What it started can go on without it.
            let is_running = live.tree(at).is_some_and(|tree| tree.here.tree.running);
            if let Some(heading) = outcome
                .ok()
                .and_then(|o| bad_end(&o))
                .filter(|_| !is_running)
            {
                let failed = Failed {
                    problem: Problem::Ended { heading },
                    work: None,
                    release: live.opened.get(at).cloned(),
                    aside: false,
                    between: live.between(at, []),
                };
                live.failed.insert(at.clone(), failed);
            }
        }
        self.wake(Wake::Show);
        self.look_again();
    }
}

impl Live {
    /// Takes over what the second thread has found.
    fn hear(&mut self, all: Vec<Watched>) -> bool {
        let asked = all.into_iter().map(|watched| {
            let not_sent = watched.worktrees.into_iter().filter_map(|seen| {
                let why = model::plain(&model::sentence(&seen.not_sent?));
                let decision = large(&seen.worktree);
                let why = project::explain(&why, decision.as_ref());
                Some((seen.worktree.branch, (why, decision)))
            });
            let asked = Asked {
                error: watched.error.map(|e| model::plain(&model::sentence(&e))),
                not_sent: not_sent.collect(),
            };
            (watched.project.name, asked)
        });
        let asked = asked.collect();
        std::mem::replace(&mut self.asked, asked) != self.asked
    }
}

/// `now` is how the folder is after that. `is_left` if the page says what of the person's stayed on
/// another side branch.
fn problem(doing: &Work, e: &Error, now: Option<&Tree>, at: &At, is_left: bool) -> Problem {
    let decision = match doing {
        Work::Opening { .. } => e.misfit().cloned().map(Decision::OpenAnyway),
        Work::Sending if e.kind == Kind::Invalid => now.and_then(|now| large(&now.here.tree)),
        // The name of its option is all that tells this from a git that doesn't know the person.
        Work::SendingAside(id) if e.kind == Kind::Invalid && e.message.contains("--large") => {
            Some(Decision::SendAside(id.clone()))
        }
        _ => None,
    };
    Problem::Failed {
        heading: match &decision {
            Some(Decision::OpenAnyway(_)) => "No release fits this branch yet",
            _ => doing.failed(),
        },
        text: project::explain(
            &model::sentence(&project::without_kept(&without_aside(e, at, is_left))),
            decision.as_ref(),
        ),
        decision,
    }
}

/// Removes the folder of a branch with these changes in it, which somebody has agreed to. They are
/// discarded first, so they can come back for a while. If the folder stays, so do they.
fn close_folder(
    projects: &core::Projects,
    at: &At,
    files: &[OnlyHere],
    changes: &[String],
    patience: Patience<'_>,
) -> Result<Closed> {
    let (name, branch) = (&at.project, &at.branch);
    let agreed = Agreed::To(files);
    if changes.is_empty() {
        return projects.close(name, branch, agreed, patience);
    }
    let setting = SettingAside {
        discard: true,
        ..SettingAside::default()
    };
    let Some(aside) = projects.set_aside(name, branch, setting, patience)? else {
        return projects.close(name, branch, agreed, patience);
    };
    let new = aside.files.iter().map(|file| &file.path);
    let new: Vec<_> = new.filter(|path| !changes.contains(path)).collect();
    let closed = match new.first() {
        None => projects.close(name, branch, agreed, patience),
        Some(first) => Err(Error::busy(format!(
            "something else was changed in it meanwhile, such as {first}. Look at it once more"
        ))),
    };
    let Err(why) = closed else {
        return closed;
    };
    // Whoever stopped it wants them back too.
    let still = AtomicBool::new(false);
    let patience = Patience {
        stop: &still,
        ..patience
    };
    match projects.bring_back(name, branch, Some(&aside.id), patience) {
        Ok(BroughtBack::Back { .. }) => Err(why),
        _ => Err(Error::new(
            why.kind,
            format!(
                "{}. Your changes were discarded before that, and can be brought back from the menu",
                why.message
            ),
        )),
    }
}

/// Without core's words about what isn't in the folder any more. The page has that itself, with
/// buttons in place of a command.
fn without_aside(e: &Error, at: &At, is_left: bool) -> String {
    let about = e.aside().map(|aside| core::aside_text(&at.project, aside));
    // Up to the names of the files or the command, which don't stay as they are.
    let about = about
        .as_deref()
        .and_then(|text| text.split([':', '`']).next());
    let about = about.map(|text| text.trim_end_matches([' ', '.']));
    let is_said = |line: &str| {
        about.is_some_and(|about| line.starts_with(about))
            || is_left && line.starts_with("The folder has started again on ")
    };
    let text = words(e);
    let lines = text.lines().filter(|line| !is_said(line));
    lines.collect::<Vec<_>>().join("\n")
}

/// What was set aside while something new came into a folder, and whether that has started again
/// without what was sent.
fn what_became(before: &Worktree, now: &Worktree) -> (Option<Aside>, Option<Left>) {
    let is_new = |aside: &&Aside| {
        aside.discarded.is_none() && !before.aside.iter().any(|old| old.id == aside.id)
    };
    let aside = now.aside.iter().find(is_new).cloned();
    let has_moved = before.side.is_some() && now.side.is_some() && before.side != now.side;
    let left = has_moved.then(|| Left {
        // Without anything that went there, nobody would find it.
        side: before.side.clone().filter(|_| before.own > before.unsent),
        aside: aside.is_some(),
    });
    (aside, left.filter(|left| left.side.is_some() || left.aside))
}

/// Core's remarks as sentences.
fn spoken(remarks: &[String]) -> Vec<String> {
    let remarks = remarks.iter().map(|remark| project::without_kept(remark));
    let remarks = remarks.filter(|remark| !remark.is_empty());
    remarks
        .map(|remark| model::plain(&model::sentence(&remark)))
        .collect()
}

/// What core refuses to send unless somebody says so. It looks at that before anything else that
/// can be wrong with the files.
fn large(tree: &Worktree) -> Option<Decision> {
    let files = project::large(tree);
    (!files.is_empty()).then_some(Decision::SendLarge(files))
}

/// How a program ended that didn't end well. Somebody who stops it has done that on purpose.
fn bad_end(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Exited { code: 0 } | Outcome::Running | Outcome::Lost => None,
        Outcome::Exited { code } => Some(format!("It ended with error {code}")),
        Outcome::Killed { signal: 2 | 9 | 15 } => None,
        Outcome::Killed { signal } => Some(format!("It crashed with signal {signal}")),
        Outcome::Failed { error } => Some(model::sentence(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(commit: &str) -> BTreeMap<Id, Known> {
        let name: Id = "game".parse().unwrap();
        let tip = Tip {
            commit: commit.into(),
            subject: "Theirs".into(),
            author: "Agent".into(),
            committed: Timestamp::UNIX_EPOCH,
        };
        let known = Known {
            project: core::Project {
                name: name.clone(),
                url: "https://example.com/somebody/game.git".parse().unwrap(),
                dir: "/tmp/game".into(),
                auto: false,
            },
            problem: None,
            asked: None,
            tips: vec![("look".into(), tip)],
            how: BTreeMap::new(),
            trees: BTreeMap::new(),
        };
        BTreeMap::from([(name, known)])
    }

    /// A press brings the news from the repository, and the window hears of it only after that.
    #[test]
    fn a_conflict_stays_until_the_branch_moves_on() {
        let mut live = Live::default();
        let at = At::new(&"game".parse().unwrap(), "look");
        live.learn(0, known("old"));
        for problem in [Problem::Conflict { files: Vec::new() }, Problem::Rewritten] {
            live.learn(0, known("old"));
            let failed = Failed {
                problem,
                work: None,
                release: None,
                aside: false,
                between: live.between(&at, [Some("new".into())]),
            };
            live.failed.insert(at.clone(), failed);
            for commit in ["new", "old", "new"] {
                live.learn(0, known(commit));
                assert!(live.failed.contains_key(&at), "{commit}");
            }
            live.learn(0, known("newer"));
            assert!(!live.failed.contains_key(&at));
        }
    }
}
