//! What a window calls again and again: how the worktrees are, what is new at the remotes, and
//! sending by itself where somebody has switched that on.

use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::Serialize;

use crate::error::{Kind, Result};
use crate::model::Id;

use crate::store::ReleaseRef;

use super::aside::{Aside, Memory};
use super::git::Patience;
use super::release::Known;
use super::send::Sending;
use super::tree::{ChangeKind, Counted, Record, Worktree, look, trace};
use super::{Project, Projects, Refs};

/// The longest pause after something that didn't work.
const LONGEST_PAUSE: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Copy, Debug)]
pub struct Pace {
    /// How long no file may have changed before they are sent.
    pub quiet: Duration,
    /// How often a remote is asked for new commits. Never if not given.
    pub fetch: Option<Duration>,
    /// The longest that one look hears nothing from the network. See [`Patience::network`].
    pub network: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Pace {
            quiet: Duration::from_secs(15),
            fetch: Some(Duration::from_secs(60)),
            network: Duration::from_secs(60),
        }
    }
}

/// A project and its worktrees, as they were at the last look.
#[derive(Clone, Debug, Serialize)]
pub struct Watched {
    #[serde(flatten)]
    pub project: Project,
    pub worktrees: Vec<Seen>,
    /// Why the remote could not be asked at the last attempt, or why the rest is missing here.
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Seen {
    #[serde(flatten)]
    pub worktree: Worktree,
    /// Somebody else is at work in it, and this is how it was before that.
    pub busy: bool,
    /// Why its changes were not sent, although that is switched on.
    pub not_sent: Option<String>,
}

/// Something that is tried again later and later.
#[derive(Default)]
struct Turn {
    next: Option<Instant>,
    pause: Duration,
    error: Option<String>,
}

impl Turn {
    fn is_due(&self) -> bool {
        self.next.is_none_or(|next| Instant::now() >= next)
    }

    fn worked(&mut self, again: Duration) {
        let next = Some(Instant::now() + again);
        *self = Turn {
            next,
            ..Turn::default()
        };
    }

    fn failed(&mut self, first: Duration, error: String) {
        self.pause = (self.pause * 2).clamp(first, LONGEST_PAUSE.max(first));
        self.next = Some(Instant::now() + self.pause);
        self.error = Some(error);
    }
}

/// Git reads every file whose time isn't the one that it has written down. A look that takes this
/// long lets it write them down again, once in a while.
const SLOW: Duration = Duration::from_millis(400);
const BETWEEN_REFRESHES: Duration = Duration::from_secs(5 * 60);

/// The changed files of a worktree. Another one if somebody has changed any of them again.
type Changes = (
    Option<String>,
    Vec<(String, ChangeKind, Option<(Timestamp, u64)>)>,
);

#[derive(Default)]
struct TreeMemory {
    counted: Option<Counted>,
    last: Option<Worktree>,
    changes: Option<Changes>,
    since: Option<Instant>,
    sending: Turn,
    refreshed: Option<Instant>,
}

/// Remembers what [`look`](Watcher::look) needs from one time to the next.
pub struct Watcher {
    pace: Pace,
    trees: BTreeMap<(Id, String), TreeMemory>,
    remotes: BTreeMap<Id, Turn>,
    /// With the names of all that there were. Their signatures are checked again if those change.
    releases: Option<(Vec<ReleaseRef>, Known)>,
    /// What was set aside in each clone. Git is asked once about each.
    asides: BTreeMap<Id, Memory>,
}

impl Default for Watcher {
    fn default() -> Self {
        Watcher::new(Pace::default())
    }
}

impl Watcher {
    pub fn new(pace: Pace) -> Self {
        Watcher {
            pace,
            trees: BTreeMap::new(),
            remotes: BTreeMap::new(),
            releases: None,
            asides: BTreeMap::new(),
        }
    }

    /// Asks the remote of a project at the next look, as somebody does who presses a button.
    pub fn ask_now(&mut self, project: &Id) {
        self.remotes.remove(project);
    }

    /// Looks at all worktrees, and does at most one thing over the network: it asks one remote or
    /// sends one worktree. A remote that doesn't answer costs [`Pace::network`], and what gets on
    /// may take as long as it needs. It is for a thread of its own, every second or two. It
    /// changes no file, waits for no other Rampe, and starts nothing but git.
    pub fn look(&mut self, projects: &Projects, stop: &AtomicBool) -> Result<Vec<Watched>> {
        let patience = Patience {
            stop,
            lock: Duration::ZERO,
            network: self.pace.network,
            local: self.pace.network,
            progress: None,
        };
        let mut used_network = false;
        let mut all = Vec::new();
        let list = projects.list()?;
        self.remotes
            .retain(|name, _| list.iter().any(|p| p.name == *name));
        self.asides
            .retain(|name, _| list.iter().any(|p| p.name == *name));
        self.trees
            .retain(|(name, _), _| list.iter().any(|p| p.name == *name));
        for project in list {
            if !used_network {
                used_network = self.ask(projects, &project, patience);
            }
            let turn = self.remotes.get(&project.name);
            let mut error = turn.and_then(|turn| turn.error.clone());
            let mut worktrees = Vec::new();
            let done = self.look_at(
                projects,
                &project,
                patience,
                &mut used_network,
                &mut worktrees,
            );
            // One that is broken takes nothing away from the others.
            if let Err(e) = done {
                error = Some(e.message);
            }
            all.push(Watched {
                project,
                worktrees,
                error,
            });
        }
        Ok(all)
    }

    fn look_at(
        &mut self,
        projects: &Projects,
        project: &Project,
        patience: Patience<'_>,
        used_network: &mut bool,
        worktrees: &mut Vec<Seen>,
    ) -> Result<()> {
        let records = projects.records(&project.name)?;
        self.trees.retain(|(name, branch), _| {
            *name != project.name || records.iter().any(|record| record.branch == *branch)
        });
        let mut refs = projects.refs(&project.name, patience)?;
        let releases = match records.is_empty() {
            true => Known::default(),
            false => self.releases(projects)?,
        };
        let known = self.asides.entry(project.name.clone()).or_default();
        let mut asides = projects.known_asides(&project.name, &refs, known, patience)?;
        // Nobody has to hear of it if that doesn't work. It comes again at the next look.
        if projects
            .forget_old(&project.name, &asides, patience)
            .unwrap_or(false)
        {
            refs = projects.refs(&project.name, patience)?;
            asides = projects.known_asides(&project.name, &refs, known, patience)?;
        }
        for record in records {
            let key = (project.name.clone(), record.branch.clone());
            let memory = self.trees.entry(key).or_default();
            let known = About {
                refs: &refs,
                releases: &releases,
                asides: &asides,
            };
            let seen = memory.look(projects, project, &record, known, patience)?;
            let Some(mut seen) = seen else { continue };
            if project.auto && !*used_network && memory.is_quiet(&seen, self.pace.quiet) {
                *used_network = true;
                let quiet = self.pace.quiet;
                memory.send(projects, project, &record.branch, patience, quiet);
                refs = projects.refs(&project.name, patience)?;
                let known = About {
                    refs: &refs,
                    releases: &releases,
                    asides: &asides,
                };
                let after = memory.look(projects, project, &record, known, patience)?;
                seen = after.unwrap_or(seen);
            }
            worktrees.push(seen);
        }
        Ok(())
    }

    fn releases(&mut self, projects: &Projects) -> Result<Known> {
        let names = projects.store().release_refs()?;
        if let Some((before, known)) = &self.releases
            && *before == names
        {
            return Ok(known.clone());
        }
        let known = Known::read(projects)?;
        self.releases = Some((names, known.clone()));
        Ok(known)
    }

    /// Whether it was time to ask.
    fn ask(&mut self, projects: &Projects, project: &Project, patience: Patience<'_>) -> bool {
        let Some(every) = self.pace.fetch else {
            return false;
        };
        let turn = self.remotes.entry(project.name.clone()).or_default();
        if !turn.is_due() {
            return false;
        }
        match projects.fetch(&project.name, patience) {
            Ok(_) => turn.worked(every),
            // Somebody else asks right now.
            Err(e) if e.kind == Kind::Busy => return false,
            Err(e) => turn.failed(every, e.message),
        }
        true
    }
}

/// What was read once for all worktrees of a project.
#[derive(Clone, Copy)]
struct About<'a> {
    refs: &'a Refs,
    releases: &'a Known,
    asides: &'a [Aside],
}

impl TreeMemory {
    /// How it is now, or how it was if somebody is at work in it. None if that isn't known.
    fn look(
        &mut self,
        projects: &Projects,
        project: &Project,
        record: &Record,
        about: About<'_>,
        patience: Patience<'_>,
    ) -> Result<Option<Seen>> {
        let not_sent = self.sending.error.clone().filter(|_| project.auto);
        // While files are being changed as a whole, they would look like somebody's changes.
        let tree = match projects.hold_tree(project, &record.branch, patience) {
            Ok(tree) => tree,
            Err(e) if e.kind == Kind::Busy => {
                let last = self.last.clone();
                return Ok(last.map(|worktree| Seen {
                    worktree,
                    busy: true,
                    not_sent,
                }));
            }
            Err(e) if e.kind == Kind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        // What was read before that can be from before somebody else was done.
        let start = Instant::now();
        let worktree = look(
            projects,
            project,
            &tree.record,
            about.refs,
            about.releases,
            about.asides,
            &mut self.counted,
            patience,
        )?;
        let is_due = self
            .refreshed
            .is_none_or(|at| at.elapsed() > BETWEEN_REFRESHES);
        if start.elapsed() > SLOW && is_due {
            self.refreshed = Some(Instant::now());
            tree.refresh(patience)?;
        }
        let files = worktree.changed.iter().map(|change| {
            let trace = trace(&worktree.dir.join(&change.path));
            (change.path.clone(), change.kind, trace)
        });
        let changes = Some((worktree.commit.clone(), files.collect()));
        if self.changes != changes {
            self.changes = changes;
            self.since = Some(Instant::now());
            // It can be something else now that was in the way.
            self.sending = Turn::default();
        }
        self.last = Some(worktree.clone());
        Ok(Some(Seen {
            worktree,
            busy: false,
            not_sent: self.sending.error.clone().filter(|_| project.auto),
        }))
    }

    fn is_quiet(&self, seen: &Seen, quiet: Duration) -> bool {
        let is_quiet = self.since.is_some_and(|since| since.elapsed() >= quiet);
        !seen.busy
            && seen.worktree.has_unsent()
            && seen.worktree.trouble.is_none()
            && is_quiet
            && self.sending.is_due()
    }

    fn send(
        &mut self,
        projects: &Projects,
        project: &Project,
        branch: &str,
        patience: Patience<'_>,
        quiet: Duration,
    ) {
        match projects.send(&project.name, branch, Sending::default(), patience) {
            Ok(_) => self.sending = Turn::default(),
            Err(e) if e.message == super::busy().message => {}
            Err(e) => self
                .sending
                .failed(quiet.max(Duration::from_secs(30)), e.message),
        }
    }
}
