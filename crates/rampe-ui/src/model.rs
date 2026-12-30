//! What the window shows, as plain data and words. `load` makes it from the store. Nothing in
//! here knows GPUI or reads files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rampe_core::building::BuildingQuestion;
use rampe_core::cleanup::{Decision, Detail, LastCleanup, OverLimit, Policy, Reason, Settings};
use rampe_core::linked::{Linked, Preparation, Preparing};
use rampe_core::model::{Commit, Id, is_deceptive};
use rampe_core::project::{Address, Whereabouts};
use rampe_core::repositories::LinkedRepository;
use rampe_core::run::{MadeHere, Outcome, RunFile};
use rampe_core::store::{ReleaseRef, Store};

use crate::project::{At, Branch, Do, Projects, Stand, Work};
use crate::repository::{Repository, Secret};
use crate::settings::{Changing, PolicyChange, Saving};

/// Something counts as current for this long, in seconds.
const CURRENT: i64 = 14 * 24 * 60 * 60;

/// Everything there is to show at one moment. A part that can't be read says why, and the other
/// parts still work.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub library: Library,
    /// The build servers that this computer trusts, by name.
    pub servers: Vec<Server>,
    /// The repositories on GitHub that it trusts, by name.
    pub repositories: Vec<Repository>,
    /// Everything that releases come from here, by name: the build servers, repositories on
    /// GitHub, and this computer if something was published on it.
    pub sources: Vec<Source>,
    /// Newest first.
    pub runs: Result<Vec<Run>, String>,
    /// This computer first, then every build server.
    pub storage: Vec<Place>,
    /// The log of the run somebody is looking at.
    pub log: Option<(Id, String)>,
    pub projects: Projects,
}

impl Default for Snapshot {
    fn default() -> Self {
        Snapshot {
            library: Library::Opening,
            servers: Vec::new(),
            repositories: Vec::new(),
            sources: Vec::new(),
            runs: Ok(Vec::new()),
            storage: Vec::new(),
            log: None,
            projects: Projects::default(),
        }
    }
}

impl Snapshot {
    pub fn releases(&self) -> &[Release] {
        match &self.library {
            Library::Open(releases) => releases,
            _ => &[],
        }
    }

    pub fn release(&self, id: &ReleaseRef) -> Option<&Release> {
        self.releases().iter().find(|r| r.id == *id)
    }

    pub fn all_runs(&self) -> &[Run] {
        self.runs.as_deref().unwrap_or_default()
    }

    pub fn run(&self, id: &Id) -> Option<&Run> {
        self.all_runs().iter().find(|r| r.id == *id)
    }

    pub fn server(&self, name: &Id) -> Option<&Server> {
        self.servers.iter().find(|s| s.name == *name)
    }

    pub fn repository(&self, name: &Id) -> Option<&Repository> {
        self.repositories.iter().find(|r| r.name == *name)
    }

    /// Whether a build server or a repository is called so.
    pub fn is_taken(&self, name: &Id) -> bool {
        self.server(name).is_some() || self.repository(name).is_some()
    }

    /// Everything that gets something new by itself, by name, with what is prepared of it.
    pub fn followed(&self) -> Vec<(&Id, &Preparing)> {
        let servers = self.servers.iter().map(|s| (&s.name, &s.preparing));
        let repositories = self.repositories.iter().filter(|r| r.counts());
        let repositories =
            repositories.filter_map(|r| Some((&r.name, &r.linked.as_ref()?.preparing)));
        let mut all: Vec<_> = servers.chain(repositories).collect();
        all.sort_by_key(|(name, _)| *name);
        all
    }

    pub fn source(&self, name: &Id) -> Option<&Source> {
        self.sources.iter().find(|s| s.name == *name)
    }

    // Releases that are a branch

    /// The branch that a release opens as, or the one that it would.
    pub fn branch_of(&self, release: &Release) -> Option<&Branch> {
        let at = self.projects.stands.get(&release.id)?.at.as_ref()?;
        self.projects.branch(at)
    }

    /// Whether what is in the folder of its branch belongs on the page of this release: the folder
    /// is at it or at an earlier one, or it was the last one that was opened there.
    pub fn is_about(&self, release: &Release, branch: &Branch) -> bool {
        if branch.opened.as_ref() == Some(&release.id) {
            return true;
        }
        let Some(here) = &branch.here else {
            return false;
        };
        let created = |release: &Release| Some(release.details.as_ref()?.created);
        let at = here.tree.release.as_ref();
        let at = at.and_then(|at| created(self.release(&at.name)?));
        // Without one that is known, the folder is at something older than all of them.
        at.is_none_or(|at| created(release).is_some_and(|created| created >= at))
    }

    /// The branch whose folder is shown on the page of this release.
    pub fn folder_of(&self, release: &Release) -> Option<&Branch> {
        let branch = self.branch_of(release);
        branch.filter(|branch| self.is_about(release, branch))
    }

    /// The release that what goes on in the folder of a branch belongs to: the one that is being
    /// opened, the one that somebody has opened there, or the one that the folder is at.
    pub fn release_for(&self, at: &At) -> Option<&Release> {
        let branch = self.projects.branch(at)?;
        let here = branch.here.as_ref().and_then(|h| h.tree.release.as_ref());
        let known = |id: &ReleaseRef| {
            let release = self.release(id)?;
            let stand = self.projects.stands.get(id)?;
            (stand.at.as_ref() == Some(at)).then_some(release)
        };
        let opening = match &branch.work {
            Some(Work::Opening { release, .. }) => release.as_ref().and_then(known),
            _ => None,
        };
        let opened = || branch.opened.as_ref().and_then(known);
        opening.or_else(opened).or_else(|| known(&here?.name))
    }

    /// Whether what went wrong last with a branch is said on the page of this release.
    pub fn shows_problem(&self, release: &Release, branch: &Branch) -> bool {
        let of = branch.problem_of.as_ref();
        self.is_about(release, branch) && of.is_none_or(|of| *of == release.id)
    }

    /// How a release that names a branch stands here, if it can be opened as that. What goes on in
    /// a folder is said once, on the release that somebody has open there.
    pub fn mark(&self, release: &Release) -> Option<Mark> {
        let stand = self.projects.stands.get(&release.id)?;
        if let Some(branch) = self.branch_of(release) {
            let at = self.release_for(&branch.at).map(|r| r.id == release.id);
            // Something older than all of them.
            let is_at = at.unwrap_or_else(|| self.newer(release).is_none());
            match branch {
                _ if !is_at => {}
                _ if branch.work.is_some() => return Some(Mark::Busy),
                _ if branch.is_running() => return Some(Mark::Open),
                _ if branch.is_unsent() => return Some(Mark::Unsent),
                _ => {}
            }
        }
        match stand.brings {
            Some(0) => Some(Mark::Folder),
            _ => stand.opens().then_some(Mark::Nothing),
        }
    }

    /// The newest release of the same branch, if this one isn't it.
    pub fn newer(&self, release: &Release) -> Option<&Release> {
        let branch = |r: &Release| Some(r.details.as_ref()?.checkout.as_ref()?.branch.clone());
        let created = |r: &Release| r.details.as_ref().map(|d| d.created);
        let name = branch(release)?;
        let same = self.releases().iter().filter(|r| {
            r.id.source == release.id.source
                && r.id.app == release.id.app
                && branch(r).as_ref() == Some(&name)
        });
        let newest = same.max_by_key(|r| created(r))?;
        (created(newest) > created(release)).then_some(newest)
    }

    /// Those that somebody has not opened yet and probably wants to: what came after the last one
    /// of the same branch that they opened, or the newest if they have opened none of it. For a
    /// release without a branch the app counts.
    pub fn unopened(&self, now: Timestamp) -> BTreeSet<ReleaseRef> {
        let started = self.all_runs().iter();
        let started = started.filter(|run| !run.is_build() && run.from.is_none());
        let started: BTreeSet<_> = started.map(|run| &run.release).collect();
        let mut groups: BTreeMap<_, Vec<(&Release, &Details)>> = BTreeMap::new();
        for release in self.releases() {
            if let Some(details) = &release.details {
                let branch = details.checkout.as_ref().map(|c| &c.branch);
                let group = (&release.id.source, &release.id.app, branch);
                groups.entry(group).or_default().push((release, details));
            }
        }
        let mut unopened = BTreeSet::new();
        for releases in groups.values() {
            let is_opened = |release: &Release| {
                let stand = self.projects.stands.get(&release.id);
                release.opened
                    || started.contains(&release.id)
                    || stand.is_some_and(|stand| stand.brings == Some(0))
            };
            let opened = releases.iter().filter(|(release, _)| is_opened(release));
            let opened = opened.map(|(_, details)| details.created).max();
            // The newest is first. Of what nobody has ever looked at, one is enough.
            let most = if opened.is_some() { usize::MAX } else { 1 };
            let new = releases.iter().filter(|(release, details)| {
                opened.is_none_or(|opened| details.created > opened)
                    && now.duration_since(details.created).as_secs() < CURRENT
                    && release.is_of_use()
            });
            unopened.extend(new.take(most).map(|(release, _)| release.id.clone()));
        }
        unopened
    }

    /// How a release that names a branch stands to the projects here. Nothing as long as nobody
    /// has looked.
    pub fn stand(&self, release: &ReleaseRef) -> Option<Stand> {
        let projects = &self.projects;
        let nobody = projects.looked && projects.all.is_empty() && projects.problem.is_none();
        let known = projects.stands.get(release).cloned();
        known.or_else(|| nobody.then(|| Stand::nowhere(Whereabouts::NoProject)))
    }

    /// What a release takes on this computer.
    pub fn bytes_here(&self, id: &ReleaseRef) -> u64 {
        self.bytes_at(&Where::Here, id)
    }

    pub fn bytes_at(&self, place: &Where, id: &ReleaseRef) -> u64 {
        let place = self.storage.iter().find(|p| p.at == *place);
        let kept = place.and_then(|p| p.kept.as_ref()?.as_ref().ok());
        let item = kept.and_then(|k| k.items.iter().find(|i| i.release == *id));
        item.map_or(0, |i| i.bytes)
    }
}

/// A build server.
#[derive(Clone, Debug)]
pub struct Server {
    pub name: Id,
    pub url: String,
    /// The fingerprints of the keys pinned for it.
    pub keys: Vec<String>,
    /// What came of asking it last. `None` until it was asked.
    pub answer: Option<Result<(), String>>,
    /// When it last did, as far as this window has seen it.
    pub answered: Option<Timestamp>,
    /// Whether reports and notes go to it.
    pub reports: bool,
    pub preparing: Preparing,
}

/// Where releases come from, for the one thing that can be decided about each of them: whether
/// they may be built here.
#[derive(Clone, Debug)]
pub struct Source {
    pub name: Id,
    pub kind: SourceKind,
    pub building: bool,
    /// What somebody has to agree to first. Without it nobody can.
    pub question: Option<BuildingQuestion>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// What was published on this computer.
    Here,
    Server,
    /// A repository on GitHub, by its name there.
    Repository(String),
}

impl Source {
    /// Whose releases they are, to follow “releases”.
    pub fn whose(&self) -> String {
        match self.kind {
            SourceKind::Here => "that were published here".into(),
            _ => format!("of {}", self.name),
        }
    }

    /// Whether they may be built here, and what the other choice would mean.
    pub fn about_building(&self) -> String {
        let whose = self.whose();
        match self.building {
            true => format!(
                "Allowed. Releases {whose} can be built here if they have only source for this computer, and Play starts what was built. Nothing is built before you press Build. Off: nothing new is built or started. What was built stays here and can't be started."
            ),
            false => format!(
                "Not allowed. Releases {whose} can't be built or started if they have only source for this computer. Switching it on says first what that means."
            ),
        }
    }
}

/// The paragraphs of a question, in the words of the core. Backticks are for terminals.
pub fn paragraphs(question: &BuildingQuestion) -> Vec<String> {
    question.text().lines().map(quoted).collect()
}

/// The build server or repository that a release is from, if it isn't from this computer.
pub fn server_of(release: &ReleaseRef) -> Option<&Id> {
    Some(&release.source).filter(|name| name.as_str() != Store::LOCAL)
}

/// `wanted`, or that with a number if something else has the name already.
pub fn free_name(wanted: &Id, data: &Snapshot) -> Id {
    let taken = |name: &Id| name.as_str() == Store::LOCAL || data.is_taken(name);
    let numbered = (2..1000).filter_map(|n| format!("{wanted}-{n}").parse().ok());
    std::iter::once(wanted.clone())
        .chain(numbered)
        .find(|name| !taken(name))
        .unwrap_or_else(|| wanted.clone())
}

#[derive(Clone, Debug)]
pub enum Library {
    /// Not read yet.
    Opening,
    /// There is no store at this place.
    Missing(PathBuf),
    /// It is there and can't be read.
    Broken { store: PathBuf, reason: String },
    /// Newest first, also over several apps.
    Open(Vec<Release>),
}

/// How a release that names a branch stands on this computer, for the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Busy,
    /// Its program runs.
    Open,
    /// There are changes in its folder that weren't sent.
    Unsent,
    /// A folder has it.
    Folder,
    /// It can be opened, and nobody has.
    Nothing,
}

impl Mark {
    /// For whoever has the list read aloud.
    pub fn words(self) -> Option<&'static str> {
        match self {
            Mark::Busy | Mark::Nothing => None,
            Mark::Open => Some("open now"),
            Mark::Unsent => Some("changes not sent"),
            Mark::Folder => Some("in its folder"),
        }
    }
}

/// Something in a release that has a name for people.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub id: Id,
    pub label: String,
}

/// A button, and what there is to choose before it is pressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    pub id: Id,
    pub label: String,
    /// Only those that are for it.
    pub variants: Vec<Choice>,
    pub default_variant: Option<Id>,
    pub requires_variant: bool,
}

impl Action {
    /// The variant it starts with after somebody `picked` one, or nobody did.
    pub fn variant<'a>(&'a self, picked: Option<&'a Id>) -> Option<&'a Id> {
        let fits = |id: &&Id| self.variants.iter().any(|v| v.id == **id);
        picked.filter(fits).or(self.default_variant.as_ref())
    }

    pub fn can_start(&self, picked: Option<&Id>) -> bool {
        !self.requires_variant || self.variant(picked).is_some()
    }

    /// Whether it can also start without any variant.
    pub fn is_plain(&self) -> bool {
        self.default_variant.is_none() && !self.requires_variant
    }

    fn chooses_like(&self, other: &Action) -> bool {
        self.variants == other.variants
            && self.default_variant == other.default_variant
            && self.requires_variant == other.requires_variant
    }
}

/// The buttons that share a choice of variants, the main one first. A button without variants
/// needs no choice, so it stays with the main one.
pub fn groups(actions: &[Action]) -> Vec<Vec<&Action>> {
    let mut groups: Vec<Vec<&Action>> = Vec::new();
    for action in actions {
        let place = match action.variants.is_empty() && !groups.is_empty() {
            true => Some(0),
            false => groups.iter().position(|g| g[0].chooses_like(action)),
        };
        match place {
            Some(at) => groups[at].push(action),
            None => groups.push(vec![action]),
        }
    }
    groups
}

#[derive(Clone, Debug)]
pub struct Release {
    pub id: ReleaseRef,
    pub app: String,
    pub title: String,
    pub state: State,
    pub pinned: bool,
    /// Absent for a refused release: nothing it says about itself can be believed.
    pub details: Option<Details>,
    pub activity: Option<Activity>,
    pub ahead: Option<Ahead>,
    /// Why the last start or download from this window didn't work.
    pub problem: Option<Problem>,
    /// Whether somebody has opened it here as the branch that it names.
    pub opened: bool,
    /// Whether it is in the store. A build server can offer a release that is refused, and
    /// nothing of that is kept.
    pub stored: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub heading: &'static str,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct Details {
    pub version: String,
    pub notes: String,
    pub created: Timestamp,
    pub commit: Option<Commit>,
    /// The branch that it was made from, if it can be opened as that.
    pub checkout: Option<Checkout>,
    /// What people call the state of the app, if its publisher said so.
    pub revision: Option<String>,
    /// The fingerprint of the key that signed it.
    pub key: String,
    /// Bytes to download for this computer, or for all others if there is nothing for this one.
    pub size: u64,
    /// The actions for people that run on this computer. The first is the main one.
    pub actions: Vec<Action>,
    /// All of them, for the names in runs.
    pub variants: Vec<Choice>,
    pub targets: Vec<String>,
    /// Bytes of the source, if the release carries it.
    pub source: Option<u64>,
    /// Whether nobody can have that any more. Known only if there is no build for this computer.
    pub source_is_gone: bool,
    /// Where that can be built, if the release says how.
    pub built_on: Option<BuiltOn>,
    /// What building needs, in the words of the publisher.
    pub needs: Option<String>,
    /// How it is built on this computer. Only if it is, so not if there is a build for it.
    pub building: Option<Building>,
}

/// The branch that a release names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkout {
    pub branch: String,
    /// Where the publisher has the repository from. Nothing asks it unless a person adds it.
    pub repository: Option<Address>,
}

/// The commands of the publisher. Each argument is text that can be told from the next one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Building {
    /// Nothing if the source only has to be unpacked.
    pub command: Option<Vec<String>>,
    /// What each of the actions starts, by its label.
    pub starts: Vec<(String, Vec<String>)>,
    /// Whether the source is on this computer already.
    pub source_here: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuiltOn {
    Everything,
    Only(Vec<String>),
}

/// What this computer can do with a release.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Ready,
    /// A build server has the files.
    Available,
    Downloading {
        have: u64,
        size: u64,
        stopping: bool,
    },
    /// There is only source for this platform, and nobody has allowed to build what this source
    /// has. Also if it was built when that was allowed.
    BuildingNotAllowed,
    /// It may be built.
    NeedsBuilding,
    /// It was, so it can start.
    BuiltHere,
    Expired,
    OtherPlatform,
    /// Nothing was built for it. It is there to be opened as a branch.
    OnlyBranch,
    Refused {
        reason: String,
    },
}

impl State {
    pub fn word(&self) -> &'static str {
        match self {
            State::Ready => "Ready",
            State::Available => "Not downloaded",
            State::Downloading { .. } => "Downloading",
            State::BuildingNotAllowed | State::NeedsBuilding => "Needs building",
            State::BuiltHere => "Built here",
            State::Expired => "Expired",
            State::OtherPlatform => "Not for this computer",
            State::OnlyBranch => "A branch",
            State::Refused { .. } => "Refused",
        }
    }
}

/// What came of getting a release before anybody asked for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ahead {
    /// It is being downloaded, and unpacked once all of it is there.
    Now { have: u64, size: u64 },
    /// The size limit of this computer leaves no room for it.
    NoRoom,
    /// The disk of this computer has too little free space.
    DiskFull,
    /// Somebody stopped its download, so it waits until somebody asks for it.
    Stopped,
    /// It is tried again by itself.
    Failed(String),
    /// It is here and unpacked, and nobody has started it since.
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    /// Being checked and unpacked.
    Preparing,
    Running,
    Building {
        step: Step,
        /// Somebody has asked this window to stop it.
        stopping: bool,
    },
}

impl Activity {
    /// Whether it is a build that has no run yet, and so no log. Only this window knows of it.
    pub fn is_before_build(&self) -> bool {
        matches!(self, Activity::Building { step, .. } if *step != Step::Running)
    }
}

/// How far a build is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Getting the source.
    Source { have: u64, size: u64 },
    /// Checking and unpacking it, and asking the login shell for its `PATH`.
    Unpacking,
    /// The command runs, and there is a run with its log.
    Running,
}

impl Release {
    pub fn can_start(&self) -> bool {
        matches!(self.state, State::Ready | State::BuiltHere) && self.activity.is_none()
    }

    /// Whether *Build* does something.
    pub fn can_build(&self) -> bool {
        matches!(self.state, State::NeedsBuilding | State::BuiltHere) && self.activity.is_none()
    }

    /// The state in a sentence.
    pub fn explain(&self) -> String {
        match (&self.state, self.activity) {
            (_, Some(Activity::Preparing)) => "Checking and unpacking the files.".into(),
            (_, Some(Activity::Running)) => "It is running.".into(),
            (_, Some(Activity::Building { stopping: true, .. })) => "Stopping.".into(),
            (_, Some(Activity::Building { step, .. })) => match step {
                Step::Source { have: 0, .. } => {
                    format!("Asking {} for the source.", self.id.source)
                }
                Step::Source { have, size } => {
                    format!("Getting the source, {} of {}", bytes(have), bytes(size))
                }
                Step::Unpacking => "Checking and unpacking the source.".into(),
                Step::Running => "It is being built.".into(),
            },
            (State::Ready, _) => match self.ahead {
                Some(Ahead::Done) => {
                    "Ready. It was prepared in the background, so it starts at once.".into()
                }
                Some(Ahead::Now { .. }) => {
                    "Ready. It is being unpacked in the background, then it starts at once.".into()
                }
                _ => "Ready. Starts in a few seconds.".into(),
            },
            (State::Available, _) => {
                let size = self.details.as_ref().map_or(0, |d| d.size);
                let source = &self.id.source;
                let there = format!(
                    "On {source}, not on this computer yet. The download is {}.",
                    bytes(size)
                );
                match &self.ahead {
                    Some(Ahead::Now { have, size }) => format!(
                        "It is being prepared in the background, {} of {}.",
                        bytes(*have),
                        bytes(*size)
                    ),
                    Some(Ahead::NoRoom) => format!(
                        "{there} It isn't prepared, because the size limit of this computer leaves no room for it."
                    ),
                    Some(Ahead::DiskFull) => format!(
                        "{there} It isn't prepared, because this computer has too little free space. That happens by itself once there is more."
                    ),
                    Some(Ahead::Stopped) => format!(
                        "{there} You stopped its download, so it stays there until you ask for it."
                    ),
                    Some(Ahead::Failed(reason)) => format!(
                        "{there} Preparing it didn't work and is tried again later. {reason}"
                    ),
                    _ => there,
                }
            }
            (State::Downloading { stopping: true, .. }, _) => {
                "Stopping. What is here already stays for the next time.".into()
            }
            (State::Downloading { have, size, .. }, _) => match have {
                0 => format!("Asking {} for the files.", self.id.source),
                _ => format!("{} of {}", bytes(*have), bytes(*size)),
            },
            (State::BuildingNotAllowed, _) => {
                let whose = match self.server() {
                    Some(name) => format!("the releases of {name}"),
                    None => "releases that were published here".to_owned(),
                };
                format!(
                    "There is only source for this computer. It would have to be built here, and that isn't allowed for {whose}. {}",
                    self.how_to_get_source()
                )
            }
            (State::NeedsBuilding, _) => {
                let details = self.details.as_ref();
                let size = bytes(details.and_then(|d| d.source).unwrap_or_default());
                let building = details.and_then(|d| d.building.as_ref());
                let does = match building.is_some_and(|b| b.source_here) {
                    true => format!("It is here, {size}, and Build makes the app from it."),
                    false => format!(
                        "Build gets it from {}, {size}, and makes the app from it here.",
                        self.id.source
                    ),
                };
                format!(
                    "There is only source for this computer. {does} Nothing starts when that has ended."
                )
            }
            (State::BuiltHere, _) => "Ready. Starts in a few seconds.".into(),
            (State::Expired, _) if self.server().is_some() => format!(
                "{} doesn't have its files any more. To get them back, it has to be published again.",
                self.id.source
            ),
            (State::Expired, _) => {
                "Its files were cleaned up. To get them back, publish it again.".into()
            }
            (State::OtherPlatform, _) => {
                let targets = self.details.iter().flat_map(|d| &d.targets);
                let names: Vec<_> = targets.map(|t| platform(t)).collect();
                let made_for = format!("Made for {} only.", names.join(" and "));
                let Some(details) = self.details.as_ref().filter(|d| d.source.is_some()) else {
                    return made_for;
                };
                if details.source_is_gone {
                    return format!("{made_for} It carried its source, and that is gone too.");
                }
                let source = match &details.built_on {
                    Some(BuiltOn::Only(targets)) => {
                        let names: Vec<_> = targets.iter().map(|t| platform(t)).collect();
                        format!(
                            "It carries its source, which can be built only on {}.",
                            names.join(" and ")
                        )
                    }
                    // For everything, so this one has a build here or is in another state.
                    Some(BuiltOn::Everything) => "It carries its source.".to_owned(),
                    None => "It carries its source and doesn't say how to build it.".to_owned(),
                };
                format!("{made_for} {source} {}", self.how_to_get_source())
            }
            (State::OnlyBranch, _) => "It has no build, only its branch.".into(),
            (State::Refused { reason }, _) => sentence(reason),
        }
    }

    /// What building it here needs, in the publisher's words, after a line that says whose they
    /// are. They are never part of a sentence of Rampe's own.
    pub fn needs(&self) -> Option<(String, String)> {
        let details = self.details.as_ref()?;
        let needs = details.needs.as_ref()?;
        let who = self.server().map_or("this computer", Id::as_str);
        let is_shown = matches!(self.state, State::BuildingNotAllowed | State::NeedsBuilding);
        is_shown.then(|| {
            let heading = format!("What building needs, in the words of its publisher on {who}:");
            (heading, format!("“{needs}”"))
        })
    }

    /// The commands that a press on *Build* and one on *Play* after that start, each with what it
    /// is for. They are shown before the first of them runs.
    pub fn commands(&self) -> Vec<(String, Vec<String>)> {
        let details = self.details.as_ref();
        let building = details.and_then(|d| d.building.as_ref());
        let Some(building) = building.filter(|_| self.state == State::NeedsBuilding) else {
            return Vec::new();
        };
        let nothing = || vec!["nothing, the source only has to be unpacked".to_owned()];
        let build = building.command.clone().unwrap_or_else(nothing);
        let starts = building.starts.iter();
        std::iter::once(("Build runs".to_owned(), build))
            .chain(starts.map(|(label, command)| (format!("{label} starts"), command.clone())))
            .collect()
    }

    fn how_to_get_source(&self) -> String {
        let release = &self.id.release;
        format!("“rampe releases show {release}” says how to get the source.")
    }

    /// The state in a few words for the list, if it got here or gets here by itself.
    pub fn quietly(&self) -> Option<String> {
        match &self.ahead {
            Some(Ahead::Now { have, size }) if have >= size => Some("unpacking".into()),
            Some(Ahead::Now { have, size }) => {
                Some(format!("preparing, {}%", 100 * have / (*size).max(1)))
            }
            Some(Ahead::Done) if self.state == State::Ready => Some("prepared".into()),
            _ if self.state == State::BuiltHere => Some("built here".into()),
            _ => None,
        }
    }

    pub fn server(&self) -> Option<&Id> {
        server_of(&self.id)
    }

    /// Whether there is something to remove from this computer. What a build server offers comes
    /// back by itself, so of that only the files can go.
    pub fn removable(&self) -> bool {
        let building = self.details.as_ref().and_then(|d| d.building.as_ref());
        let is_here = matches!(self.state, State::Ready | State::BuiltHere)
            || building.is_some_and(|b| b.source_here);
        self.stored && (self.server().is_none() || is_here)
    }

    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        let checkout = self.details.as_ref().and_then(|d| d.checkout.as_ref());
        self.title.to_lowercase().contains(&query)
            || self.id.release.as_str().contains(&query)
            || checkout.is_some_and(|c| c.branch.to_lowercase().contains(&query))
    }

    /// Whether this computer can do something with it.
    fn is_of_use(&self) -> bool {
        let is_branch = self.details.as_ref().is_some_and(|d| d.checkout.is_some());
        let has_build = !matches!(
            self.state,
            State::Expired | State::OtherPlatform | State::OnlyBranch | State::Refused { .. }
        );
        is_branch || has_build
    }
}

/// What a release was made from: names and ids, each with a word where it needs one. The version
/// and the commit are often the same.
pub fn origin(details: &Details) -> Vec<(Option<&'static str>, String)> {
    let commit = details.commit.as_ref();
    let short = commit.map(|c| c.id[..c.id.len().min(10)].to_owned());
    // Without a version of its own an app is named by its commit, and `+changes` has its own mark.
    let named = details.version.split('+').next().unwrap_or_default();
    let version =
        (!commit.is_some_and(|c| c.id.starts_with(named))).then(|| details.version.clone());
    if let Some(revision) = &details.revision {
        let version = version.map(|version| (Some("version"), version));
        let commit = short.map(|commit| (Some("packaging"), commit));
        let revision = (None, short_revision(revision));
        return [Some(revision), version, commit]
            .into_iter()
            .flatten()
            .collect();
    }
    let text = match (version, short) {
        (Some(version), Some(short)) => format!("{version} ({short})"),
        (Some(text), None) | (None, Some(text)) => text,
        (None, None) => return Vec::new(),
    };
    vec![(None, text)]
}

/// A revision for a line that has other things in it. The whole one is in the details.
pub fn short_revision(revision: &str) -> String {
    const MOST: usize = 32;
    let count = revision.chars().count();
    let is_commit = count >= 40 && revision.chars().all(|c| c.is_ascii_hexdigit());
    match (is_commit, count > MOST) {
        (true, _) => revision[..10].to_owned(),
        (_, true) => revision.chars().take(MOST - 1).chain(['…']).collect(),
        _ => revision.to_owned(),
    }
}

#[derive(Clone, Debug)]
pub struct Run {
    pub id: Id,
    pub release: ReleaseRef,
    pub app: String,
    /// The title of its release, or its id once that was removed.
    pub title: String,
    pub action: String,
    pub variant: Option<String>,
    /// Whether it was a build from source, or a start of what one had made. Neither is what was
    /// published.
    pub made_here: Option<MadeHere>,
    pub note: String,
    pub started: Timestamp,
    pub ended: Option<Timestamp>,
    pub outcome: Outcome,
    pub files: Vec<RunFile>,
    pub files_dropped: usize,
    /// Its folder, with the log and the files.
    pub folder: PathBuf,
    /// This window started it, so it can also stop it.
    pub here: bool,
    pub stopping: bool,
    /// Somebody stopped this build here, however well it ended after that. It has made nothing.
    pub stopped: bool,
    /// Where the report is. `None` if it stays here: its release is from this computer, or
    /// somebody said so.
    pub sending: Option<Sending>,
    /// Where the note is, as it is now. `None` if there never was one or if it stays here.
    pub note_sending: Option<Sending>,
    /// Whether what is new about it goes to its build server by itself.
    pub reports: bool,
    /// On the build server: when the note arrived or last changed.
    pub note_arrived: Option<Timestamp>,
    /// Who sent it, if it happened on another computer and this one is the build server.
    pub from: Option<String>,
}

/// Where the report of a run is, or its note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sending {
    Unsent,
    Now,
    Sent,
    Failed {
        reason: String,
        /// Whether it is tried again by itself.
        again: bool,
    },
    /// Only of a note. It goes when the server is updated.
    ServerTooOld {
        reason: String,
    },
}

/// How something went, for its colour and icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood {
    Busy,
    Good,
    Quiet,
    Bad,
}

impl Run {
    pub fn is_running(&self) -> bool {
        self.outcome == Outcome::Running
    }

    pub fn is_build(&self) -> bool {
        self.made_here == Some(MadeHere::Build)
    }

    /// Whether its log is worth reading beside its release: a build that goes on or has failed.
    pub fn shows_log(&self) -> bool {
        self.is_build() && matches!(self.mood(), Mood::Busy | Mood::Bad)
    }

    pub fn mood(&self) -> Mood {
        match &self.outcome {
            Outcome::Exited { code: 0 } if self.stopped => Mood::Quiet,
            Outcome::Running => Mood::Busy,
            Outcome::Exited { code: 0 } => Mood::Good,
            Outcome::Killed { signal } if stopped(*signal) => Mood::Quiet,
            Outcome::Lost => Mood::Quiet,
            Outcome::Exited { .. } | Outcome::Killed { .. } | Outcome::Failed { .. } => Mood::Bad,
        }
    }

    pub fn outcome(&self) -> String {
        match &self.outcome {
            Outcome::Running if self.stopping => "Stopping".into(),
            Outcome::Running if self.is_build() => "Building".into(),
            Outcome::Running => "Running".into(),
            Outcome::Exited { code: 0 } if self.stopped => "Stopped".into(),
            Outcome::Exited { code: 0 } => "Finished".into(),
            Outcome::Exited { code } => format!("Ended with error {code}"),
            Outcome::Killed { signal } if stopped(*signal) => "Stopped".into(),
            // Illegal instruction, trap, abort, bus error, arithmetic, bad memory access.
            Outcome::Killed {
                signal: signal @ (4..=8 | 10 | 11),
            } => format!("Crashed with signal {signal}"),
            Outcome::Killed { signal } => format!("Ended by signal {signal}"),
            Outcome::Failed { .. } => "Did not start".into(),
            Outcome::Lost => "Ended unseen".into(),
        }
    }

    /// What it was, if it was no run of what was published. For a list.
    pub fn kind(&self) -> Option<&'static str> {
        Some(match (self.made_here?, &self.from) {
            (MadeHere::Build, None) => "Build on this computer",
            (MadeHere::Build, Some(_)) => "Build on another computer",
            (MadeHere::Run, None) => "From a build here",
            (MadeHere::Run, Some(_)) => "From a build there",
        })
    }

    /// The same in a sentence.
    pub fn about(&self) -> Option<&'static str> {
        Some(match (self.made_here?, &self.from) {
            (MadeHere::Build, None) => {
                "This is a build of the release from its source, on this computer. It doesn't start the app."
            }
            (MadeHere::Build, Some(_)) => {
                "This is a build of the release from its source, on the computer that sent it. It doesn't start the app."
            }
            (MadeHere::Run, None) => {
                "This started what was built from the source of the release on this computer, not what was published."
            }
            (MadeHere::Run, Some(_)) => {
                "This started what was built from the source of the release on the computer that sent it, not what was published."
            }
        })
    }

    /// Whether the report or the note still has to get to the build server.
    pub fn is_unsent(&self) -> bool {
        let unsent = |s: &Option<Sending>| {
            matches!(
                s,
                Some(Sending::Unsent | Sending::Failed { .. } | Sending::ServerTooOld { .. })
            )
        };
        !self.is_running()
            && self.reports
            && (unsent(&self.sending)
                || self.sending == Some(Sending::Sent) && unsent(&self.note_sending))
    }

    /// Whether the build server knows what the note says, in a sentence below it.
    pub fn note_state(&self, unsaved: bool) -> String {
        let server = &self.release.source;
        let empty = self.note.is_empty();
        let Some(sending) = &self.sending else {
            return match (unsaved, empty) {
                (true, _) => "Not saved yet.".into(),
                (_, true) => "Kept with the run.".into(),
                _ => "Saved with the run.".into(),
            };
        };
        if !self.reports && *sending != Sending::Now {
            return match (&self.note_sending, sending) {
                _ if unsaved => "Not saved yet.".into(),
                (Some(Sending::Sent), Sending::Sent) if !empty => {
                    format!("{server} has the note.")
                }
                (_, Sending::Sent) if empty => {
                    format!("{server} has the report. A note stays on this computer.")
                }
                (_, _) if empty => "Kept with the run.".into(),
                _ => "Saved with the run. It stays on this computer.".into(),
            };
        }
        if unsaved {
            return format!("Not saved yet. Saving also sends it to {server}.");
        }
        match (sending, &self.note_sending) {
            (Sending::Now, _) => format!("Sending the report to {server}."),
            (Sending::Unsent | Sending::Failed { .. } | Sending::ServerTooOld { .. }, _) => {
                match empty {
                    true => format!("{server} doesn't have the report yet. A note goes with it."),
                    false => format!("Saved. It goes to {server} with the report."),
                }
            }
            (Sending::Sent, Some(Sending::Now)) => format!("Sending the note to {server}."),
            (Sending::Sent, Some(Sending::Sent)) => match empty {
                true => format!("Removed, also on {server}."),
                false => format!("{server} has the note."),
            },
            (Sending::Sent, Some(Sending::Unsent | Sending::Failed { again: true, .. })) => {
                format!("Saved. It goes to {server} as soon as that answers.")
            }
            (Sending::Sent, Some(Sending::ServerTooOld { .. })) => {
                format!("Saved. It goes to {server} when the Rampe there is updated.")
            }
            (Sending::Sent, Some(Sending::Failed { .. })) => {
                format!("Saved here. {server} doesn't have it.")
            }
            (Sending::Sent, None) => match empty {
                true => format!("{server} has the report. A note can follow at any time."),
                false => "Saved with the run. It stays on this computer.".into(),
            },
        }
    }

    /// What there is to add to the outcome.
    pub fn explain(&self) -> Option<String> {
        match &self.outcome {
            Outcome::Failed { error } => Some(sentence(error)),
            Outcome::Lost => Some("Rampe was closed first, so nobody saw how it ended.".to_owned()),
            _ => None,
        }
    }

    pub fn lasted(&self, now: Timestamp) -> Option<String> {
        let end = match self.is_running() {
            true => now,
            false => self.ended?,
        };
        Some(duration(end.duration_since(self.started).as_secs()))
    }
}

/// Interrupt, kill and terminate are how a person or Rampe stops something.
fn stopped(signal: i32) -> bool {
    matches!(signal, 2 | 9 | 15)
}

/// On which computer something is or should be done.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Where {
    Here,
    Server(Id),
}

/// A computer that keeps releases.
#[derive(Clone, Debug)]
pub struct Place {
    pub at: Where,
    pub name: String,
    pub location: String,
    /// `None` until it was measured.
    pub kept: Option<Result<Kept, String>>,
    /// Why `kept` is from some time ago, if it is.
    pub outdated: Option<String>,
    /// What became of the last change of its cleanup policy from this window.
    pub saving: Option<Saving>,
    /// Why cleaning up without being asked didn't work the last time.
    pub problem: Option<String>,
}

/// What a store holds.
#[derive(Clone, Debug)]
pub struct Kept {
    pub total: u64,
    pub parts: Vec<(&'static str, u64)>,
    pub settings: Settings,
    pub changing: Changing,
    pub last_cleanup: Option<LastCleanup>,
    /// Releases that have files, the largest first.
    pub items: Vec<Item>,
    /// Releases that keep only their record.
    pub expired: usize,
    pub cleanup: Cleanup,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub release: ReleaseRef,
    pub app: String,
    pub title: String,
    pub refused: bool,
    pub bytes: u64,
    pub pinned: bool,
    pub in_use: bool,
    /// A server can be asked only about what was published there.
    pub changeable: bool,
    /// Whether the next cleanup leaves its files.
    pub keep: bool,
    pub why: String,
}

/// What cleaning now would do.
#[derive(Clone, Debug, Default)]
pub struct Cleanup {
    pub releases: usize,
    pub frees: u64,
    /// Part of `frees` that belongs to no release.
    pub leftovers: u64,
    /// Whether what stays is more than the policy allows.
    pub over_limit: bool,
    /// By how much, and what keeps it there. Older servers don't say.
    pub over: Option<OverLimit>,
    /// Releases whose record can't be read. They could need any file, so none goes.
    pub blocked_by: Vec<ReleaseRef>,
}

impl Cleanup {
    pub fn is_empty(&self) -> bool {
        self.releases == 0 && self.frees == 0
    }

    pub fn explain(&self) -> String {
        let over = match self.over {
            Some(over) => Some(over.explain()),
            None if self.over_limit => Some("the store is over its limit".to_owned()),
            None => None,
        };
        let and = |start: &str| match &over {
            Some(over) => format!("{start} {over}."),
            None => String::new(),
        };
        if let Some(first) = self.blocked_by.first() {
            let more = match self.blocked_by.len() - 1 {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            return format!(
                "No release can be cleaned up, because the record of {first}{more} can't be read and could need any of the files. If a newer Rampe wrote it, update the Rampe there. Otherwise remove it in Storage.{}",
                and(" At the moment")
            );
        }
        let what = match (self.releases, self.leftovers) {
            _ if self.is_empty() && over.is_some() => {
                return format!("There is nothing to clean up{}", and(", but"));
            }
            _ if self.is_empty() => return "There is nothing to clean up.".into(),
            (0, _) => "leftovers that belong to no release".to_owned(),
            (n, 0) => format!("the files of {}", count(n, "release")),
            (n, _) => format!("the files of {} and some leftovers", count(n, "release")),
        };
        let bytes = bytes(self.frees);
        format!(
            "Cleaning up now removes {what} and frees {bytes}. Notes and runs stay.{}",
            and(" After that")
        )
    }
}

/// Why a release stays or goes.
pub fn why(decision: &Decision, policy: &Policy) -> String {
    match decision.detail {
        Some(Detail::UsedLately) => return "Stays, downloaded or run in the last 24 hours".into(),
        Some(Detail::Shared) => return "Stays, its files belong to one that stays".into(),
        Some(Detail::Blocked) => return "Stays while another record can't be read".into(),
        Some(Detail::Needed) => return "Stays, one that stays takes files from it".into(),
        Some(Detail::Other) => return "Stays".into(),
        None => {}
    }
    match decision.reason {
        Reason::Pinned => "Stays, pinned".into(),
        Reason::InUse => "Stays, in use".into(),
        Reason::Newest if policy.keep_newest == 1 => "Stays, the newest of its app".into(),
        Reason::Newest => format!("Stays, among the newest {}", policy.keep_newest),
        Reason::Recent => {
            let days = count(policy.keep_days as usize, "day");
            format!("Stays, younger than {days}")
        }
        Reason::Unreadable => "Stays until you remove it, its record can't be read".into(),
        Reason::Old => "Goes with the next cleanup, too old".into(),
        Reason::OverSize => "Goes with the next cleanup, too much is kept".into(),
    }
}

/// What a person asked for. The window sends these and shows whatever comes of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    Play {
        release: ReleaseRef,
        action: Id,
        variant: Option<Id>,
    },
    Download(ReleaseRef),
    StopDownload(ReleaseRef),
    /// Build a release from its source here, if that is allowed. `again` starts over if it was
    /// built already. Starts nothing after that.
    Build {
        release: ReleaseRef,
        again: bool,
    },
    /// Give up a build that has no run yet.
    StopBuild(ReleaseRef),
    Stop(Id),
    Pin(Where, ReleaseRef, bool),
    Remove(Where, ReleaseRef),
    Clean(Where),
    /// Also sends it, if the report went to a build server or still has to.
    SaveNote(Id, String),
    /// Send a run's report and note, for the first time or again.
    Send(Id),
    /// Look what the build servers keep.
    Measure,
    /// Trust a build server from now on. Only after a person agreed.
    AddServer(Box<Linked>),
    ForgetServer(Id),
    /// Give a build server another name on this computer.
    RenameServer(Id, Id),
    /// Trust the releases in a repository on GitHub. Only after a person agreed.
    AddRepository(Box<LinkedRepository>),
    ForgetRepository(Id),
    RenameRepository(Id, Id),
    /// Give a token to a repository, in place of the one that it has.
    SetToken(Box<LinkedRepository>, Secret),
    RemoveToken(Id),
    /// Ask a repository now, and not when it is its turn.
    LookNow(Id),
    /// Whether reports and notes go to a build server.
    SetReports(Id, bool),
    /// What to download of an app of one source before somebody asks for it.
    Prepare(Id, Id, Preparation),
    /// The same for apps that appear there from now on.
    PrepareNewApps(Id, Preparation),
    /// Building on this computer. Only after a person agreed to what the question says.
    AllowBuilding(Box<BuildingQuestion>),
    ForbidBuilding(Id),
    ChangePolicy(Where, PolicyChange),
    /// Which run's log to keep reading.
    ShowLog(Option<Id>),
    Project(Do),
}

/// Something that was done or didn't work, to be told once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub bad: bool,
}

pub fn bytes(bytes: u64) -> String {
    match bytes {
        0 => "nothing".into(),
        1..1000 => format!("{bytes} B"),
        1000..1_000_000 => format!("{:.0} kB", bytes as f64 / 1e3),
        1_000_000..10_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        10_000_000..1_000_000_000 => format!("{:.0} MB", bytes as f64 / 1e6),
        1_000_000_000..10_000_000_000 => format!("{:.1} GB", bytes as f64 / 1e9),
        _ => format!("{:.0} GB", bytes as f64 / 1e9),
    }
}

pub fn count(number: usize, what: &str) -> String {
    match number {
        1 => format!("1 {what}"),
        _ => format!("{number} {what}s"),
    }
}

pub fn duration(seconds: i64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match (hours, minutes) {
        (0, 0) => format!("{} s", seconds.max(0)),
        (0, _) => format!("{minutes} min {seconds} s"),
        _ => format!("{hours} h {minutes} min"),
    }
}

/// How long ago, as people say it.
pub fn ago(then: Timestamp, now: Timestamp) -> String {
    let minutes = now.duration_since(then).as_secs() / 60;
    let (hours, days) = (minutes / 60, minutes / 60 / 24);
    match (days, hours, minutes) {
        // A clock that is behind the one that published.
        (_, _, ..1) => "just now".into(),
        (0, 0, _) => format!("{minutes} min ago"),
        (0, _, _) => format!("{hours} h ago"),
        (1, _, _) => "yesterday".into(),
        (2..30, _, _) => format!("{days} days ago"),
        _ => then.strftime("%-d %b %Y").to_string(),
    }
}

/// The time on the clock of this computer.
pub fn date(at: Timestamp) -> String {
    let local = at.to_zoned_datetime(TimeZone::system());
    local.strftime("%-d %b %Y, %H:%M").to_string()
}

/// `macos-arm64` in words.
pub fn platform(target: &str) -> &str {
    match target {
        "macos-arm64" => "Macs with Apple silicon",
        "macos-x86_64" => "Macs with Intel",
        "linux-arm64" => "Linux on ARM",
        "linux-x86_64" => "Linux on x86",
        other => other,
    }
}

/// Messages from core start small and have no full stop, because they follow an `error:`.
pub fn sentence(text: &str) -> String {
    let quoted = quoted(text.trim());
    let mut chars = quoted.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    let text = first.unwrap_or_default() + chars.as_str();
    match text.ends_with(['.', '!', '?']) || text.is_empty() {
        true => text,
        false => text + ".",
    }
}

/// Backticks are for terminals.
pub(crate) fn quoted(text: &str) -> String {
    let mut open = false;
    let quoted = text.chars().map(|c| match c {
        '`' => {
            open = !open;
            if open { '“' } else { '”' }
        }
        c => c,
    });
    quoted.collect()
}

/// Output without the escape codes that colour it in a terminal, and without what would turn the
/// direction of reading.
pub fn plain(log: &str) -> String {
    let mut text = String::with_capacity(log.len());
    let mut chars = log.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' if chars.next_if_eq(&'[').is_some() => {
                while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
            }
            '\n' | '\t' => text.push(c),
            c if c.is_control() => {}
            c if is_deceptive(c) => text.push(char::REPLACEMENT_CHARACTER),
            c => text.push(c),
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::Standing;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn times_read_well() {
        let now = at("2026-12-22T12:00:00Z");
        for (then, expected) in [
            ("2026-12-22T12:05:00Z", "just now"),
            ("2026-12-22T11:59:30Z", "just now"),
            ("2026-12-22T11:48:00Z", "12 min ago"),
            ("2026-12-22T09:59:00Z", "2 h ago"),
            ("2026-12-21T11:00:00Z", "yesterday"),
            ("2026-12-17T11:00:00Z", "5 days ago"),
            ("2026-10-01T11:00:00Z", "1 Oct 2026"),
        ] {
            assert_eq!(ago(at(then), now), expected);
        }
        assert_eq!(duration(-3), "0 s");
        assert_eq!(duration(124), "2 min 4 s");
        assert_eq!(duration(3900), "1 h 5 min");
    }

    #[test]
    fn sizes_read_well() {
        for (size, expected) in [
            (0, "nothing"),
            (12, "12 B"),
            (4_200, "4 kB"),
            (4_200_000, "4.2 MB"),
            (375_400_000, "375 MB"),
            (1_840_000_000, "1.8 GB"),
            (20_000_000_000, "20 GB"),
        ] {
            assert_eq!(bytes(size), expected);
        }
    }

    #[test]
    fn messages_become_sentences() {
        assert_eq!(sentence("it is pinned"), "It is pinned.");
        assert_eq!(sentence("Already fine."), "Already fine.");
        assert_eq!(sentence("no `play` in `x`"), "No “play” in “x”.");
        assert_eq!(sentence("`play` isn't `x`"), "“play” isn't “x”.");
        assert_eq!(sentence(""), "");
    }

    #[test]
    fn logs_lose_their_colours() {
        assert_eq!(plain("\u{1b}[1;31mred\u{1b}[0m\r\n\tok\u{7}"), "red\n\tok");
        assert_eq!(plain("cut \u{1b}[3"), "cut ");
    }

    fn action(id: &str, variants: &[&str], default: Option<&str>, required: bool) -> Action {
        let choice = |id: &&str| Choice {
            id: id.parse().unwrap(),
            label: id.to_string(),
        };
        Action {
            id: id.parse().unwrap(),
            label: id.to_owned(),
            variants: variants.iter().map(choice).collect(),
            default_variant: default.map(|id| id.parse().unwrap()),
            requires_variant: required,
        }
    }

    #[test]
    fn a_pick_counts_only_where_it_applies() {
        let (split, other): (Id, Id) = ("split".parse().unwrap(), "other".parse().unwrap());
        let plain = action("play", &["split"], None, false);
        assert!(plain.can_start(None) && plain.is_plain());
        assert_eq!(plain.variant(Some(&split)), Some(&split));
        assert_eq!(plain.variant(Some(&other)), None);

        let required = action("play", &["split"], None, true);
        assert!(!required.can_start(None) && !required.can_start(Some(&other)));
        assert!(required.can_start(Some(&split)) && !required.is_plain());

        let default = action("play", &["shelf", "split"], Some("split"), true);
        assert!(default.can_start(None));
        assert_eq!(default.variant(None), Some(&split));
        assert_eq!(default.variant(Some(&other)), Some(&split));
    }

    #[test]
    fn buttons_share_a_choice_only_if_it_is_the_same() {
        let actions = [
            action("play", &["split", "shelf"], Some("split"), false),
            action("tour", &["split", "shelf"], Some("split"), false),
            action("fly", &["slow"], None, true),
            action("credits", &[], None, false),
            action("other", &["split", "shelf"], None, false),
        ];
        let ids: Vec<Vec<_>> = groups(&actions)
            .iter()
            .map(|g| g.iter().map(|a| a.id.as_str()).collect())
            .collect();
        let expected = [&["play", "tour", "credits"][..], &["fly"], &["other"]];
        assert_eq!(ids, expected);
        assert!(groups(&[]).is_empty());
    }

    #[test]
    fn the_origin_says_what_each_part_is() {
        let origin = |version: &str, revision: Option<&str>, commit: bool| {
            let details = Details {
                version: version.to_owned(),
                notes: String::new(),
                created: at("2026-12-22T12:00:00Z"),
                commit: commit.then(|| Commit {
                    id: "3e4942a6061c58eae7bf0fa2ccf1eddc70cb0897".into(),
                    dirty: true,
                }),
                checkout: None,
                revision: revision.map(str::to_owned),
                key: String::new(),
                size: 0,
                actions: Vec::new(),
                variants: Vec::new(),
                targets: Vec::new(),
                source: None,
                source_is_gone: false,
                built_on: None,
                needs: None,
                building: None,
            };
            let parts = super::origin(&details).into_iter();
            let parts = parts.map(|(word, text)| match word {
                Some(word) => format!("{word} {text}"),
                None => text,
            });
            parts.collect::<Vec<_>>().join(" · ")
        };
        let (own, short) = ("3e4942a606+changes", "3e4942a606");
        assert_eq!(origin(own, None, true), short);
        assert_eq!(origin("0.4", None, true), "0.4 (3e4942a606)");
        assert_eq!(origin("0.4", None, false), "0.4");
        assert_eq!(
            origin(own, Some("dusk"), true),
            "dusk · packaging 3e4942a606"
        );
        assert_eq!(
            origin("0.4", Some("dusk"), true),
            "dusk · version 0.4 · packaging 3e4942a606"
        );
        assert_eq!(origin("0.4", Some("dusk"), false), "dusk · version 0.4");
    }

    #[test]
    fn long_revisions_are_cut() {
        assert_eq!(short_revision("dusk-study 4f2a1c9"), "dusk-study 4f2a1c9");
        assert_eq!(short_revision(&"4f2a1c9b".repeat(5)), "4f2a1c9b4f");
        let long = short_revision(&"ä".repeat(100));
        assert_eq!((long.chars().count(), long.ends_with('…')), (32, true));
    }

    #[test]
    fn the_note_says_where_it_is() {
        let failed = |again| {
            let reason = "it is off".into();
            Some(Sending::Failed { reason, again })
        };
        let mut run = Run {
            id: "r1".parse().unwrap(),
            release: ReleaseRef {
                source: "lab".parse().unwrap(),
                app: "court".parse().unwrap(),
                release: "one".parse().unwrap(),
            },
            app: String::new(),
            title: String::new(),
            action: String::new(),
            variant: None,
            made_here: None,
            note: "Too dark.".into(),
            started: at("2026-12-22T12:00:00Z"),
            ended: None,
            outcome: Outcome::Lost,
            files: Vec::new(),
            files_dropped: 0,
            folder: PathBuf::new(),
            here: false,
            stopping: false,
            stopped: false,
            sending: None,
            note_sending: None,
            reports: true,
            note_arrived: None,
            from: None,
        };
        assert_eq!(run.note_state(false), "Saved with the run.");
        let sent = Some(Sending::Sent);
        for (report, note, unsent, text) in [
            (
                failed(true),
                Some(Sending::Unsent),
                true,
                "to lab with the report",
            ),
            (
                sent.clone(),
                Some(Sending::Unsent),
                true,
                "as soon as that answers",
            ),
            (sent.clone(), failed(true), true, "as soon as that answers"),
            (sent.clone(), failed(false), true, "lab doesn't have it"),
            (
                sent.clone(),
                Some(Sending::ServerTooOld {
                    reason: "the Rampe there is older".into(),
                }),
                true,
                "when the Rampe there is updated",
            ),
            (sent.clone(), sent.clone(), false, "lab has the note"),
            (sent.clone(), None, false, "stays on this computer"),
        ] {
            (run.sending, run.note_sending) = (report, note);
            let state = run.note_state(false);
            assert!(state.contains(text), "{state}");
            assert_eq!(run.is_unsent(), unsent, "{state}");
            assert!(run.note_state(true).contains("Saving also sends it to lab"));
        }
        // Nothing goes there any more, so nothing says so.
        run.reports = false;
        for (report, note, text) in [
            (sent.clone(), None, "It stays on this computer."),
            (failed(false), None, "It stays on this computer."),
            (sent.clone(), sent.clone(), "lab has the note."),
        ] {
            (run.sending, run.note_sending) = (report, note);
            assert!(run.note_state(false).ends_with(text));
            assert_eq!(run.note_state(true), "Not saved yet.");
            assert!(!run.is_unsent());
        }
        run.note.clear();
        (run.sending, run.note_sending) = (sent, None);
        assert!(run.note_state(false).contains("A note stays on this"));
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let id = |text: &str| -> Id { text.parse().unwrap() };
        let server = |name: &str| Server {
            name: id(name),
            url: String::new(),
            keys: Vec::new(),
            answer: None,
            answered: None,
            reports: true,
            preparing: Preparing::default(),
        };
        let data = Snapshot {
            servers: vec![server("lab"), server("lab-2")],
            repositories: vec![Repository {
                name: id("lab-3"),
                linked: None,
                standing: Standing::Unreadable("It says nothing.".into()),
                looking: false,
                answered: None,
                token: None,
                advice: None,
            }],
            ..Snapshot::default()
        };
        assert_eq!(free_name(&id("attic"), &data), id("attic"));
        // Also if that is a repository that counts for nothing.
        assert_eq!(free_name(&id("lab"), &data), id("lab-4"));
        // That is what was published here.
        assert_eq!(free_name(&id("local"), &data), id("local-2"));
    }

    #[test]
    fn cleaning_is_explained() {
        let mut cleanup = Cleanup::default();
        assert_eq!(cleanup.explain(), "There is nothing to clean up.");
        cleanup.leftovers = 5_000_000;
        cleanup.frees = 5_000_000;
        assert!(cleanup.explain().contains("removes leftovers"));
        cleanup.releases = 1;
        cleanup.over_limit = true;
        let text = cleanup.explain();
        assert!(text.contains("the files of 1 release and some leftovers and frees 5.0 MB"));
        assert!(text.ends_with(" After that the store is over its limit."));
        cleanup.over = Some(OverLimit {
            limit: 30_000_000,
            by: 10_000_000,
            used_lately: 24_000_000,
            ..OverLimit::default()
        });
        let why = "the store is 10.0 MB over its limit of 30.0 MB. Nothing more goes: 24.0 MB were fetched or run in the last 24 hours.";
        assert!(cleanup.explain().ends_with(&format!(" After that {why}")));
        let nothing = Cleanup {
            over: cleanup.over,
            ..Cleanup::default()
        };
        assert_eq!(
            nothing.explain(),
            format!("There is nothing to clean up, but {why}")
        );
        cleanup.blocked_by.push(ReleaseRef {
            source: "lab".parse().unwrap(),
            app: "court".parse().unwrap(),
            release: "r1".parse().unwrap(),
        });
        let text = cleanup.explain();
        assert!(text.contains("the record of lab/court/r1 can't be read"));
        assert!(text.contains("remove it in Storage. At the moment the store is 10.0 MB over"));
        assert!(!text.contains("nothing to clean up"));
    }
}
