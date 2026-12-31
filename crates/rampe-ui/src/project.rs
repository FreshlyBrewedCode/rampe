//! What the window shows of projects and their branches, as plain data and words.

use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::Timestamp;
use rampe_core::model::Id;
use rampe_core::project::{
    Address, Aside, BranchRelease, Change, ChangeKind, Closed, HowToOpen, LARGE, NewCommit,
    OnlyHere, Sent, Standing, Whereabouts, Worktree, kept_text,
};
use rampe_core::store::ReleaseRef;
use rampe_core::{Misfit, NoFit};

use crate::model::{self, Release, count, sentence};

/// A branch of a project.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct At {
    pub project: Id,
    pub branch: String,
}

impl At {
    pub fn new(project: &Id, branch: &str) -> Self {
        At {
            project: project.clone(),
            branch: branch.to_owned(),
        }
    }
}

/// All projects, by name, and what goes on with them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Projects {
    pub all: Vec<Project>,
    /// How the releases that name a branch stand to them.
    pub stands: BTreeMap<ReleaseRef, Stand>,
    /// Whether anybody has looked. Before that nobody knows that there are none.
    pub looked: bool,
    pub adding: Option<Adding>,
    /// Why the last address was not added.
    pub not_added: Option<NotAdded>,
    /// Why there are none to show, or not all.
    pub problem: Option<String>,
    /// What the program of a branch prints, if somebody is looking at that.
    pub log: Option<(At, String)>,
}

/// How a release that names a branch stands to the projects here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stand {
    /// The branch that it opens as, or would.
    pub at: Option<At>,
    pub commit: Whereabouts,
    /// The app's words for opening it, or why that can't be done. None while nobody knows.
    pub how: Option<HowToOpen>,
    /// So many commits come into the folder with it. None without a folder.
    pub brings: Option<usize>,
}

impl Stand {
    pub fn nowhere(commit: Whereabouts) -> Self {
        Stand {
            at: None,
            commit,
            how: None,
            brings: None,
        }
    }

    pub fn of(standing: Standing) -> (ReleaseRef, Self) {
        let project = standing.project.as_ref();
        let stand = Stand {
            at: project.map(|project| At::new(project, &standing.branch)),
            commit: standing.commit,
            how: standing.how,
            brings: standing.brings,
        };
        (standing.release, stand)
    }

    /// Whether its page has a button that opens it. Otherwise the page says why not.
    pub fn opens(&self) -> bool {
        match self.commit {
            Whereabouts::OnBranch => !matches!(self.how, Some(Err(_))),
            Whereabouts::NotHere => true,
            Whereabouts::NotOnBranch | Whereabouts::OnNoBranch => self.is_in_folder(),
            Whereabouts::NoProject => false,
        }
    }

    /// Whether the folder has the commit. Then nobody needs the repository to open it, and it
    /// doesn't matter if the branch was removed or rewritten since.
    pub fn is_in_folder(&self) -> bool {
        self.brings == Some(0)
    }

    /// Whether the branch in the repository still goes over this release, as far as is known.
    fn is_on_branch(&self) -> bool {
        matches!(self.commit, Whereabouts::OnBranch | Whereabouts::NotHere)
    }
}

/// What a press on the button of a release does, and whether it can be pressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Press {
    pub text: String,
    pub ready: bool,
}

/// What a press opens and brings along, before somebody presses. `branch` is the one of the
/// release, as far as anything is known of it.
pub fn press(stand: &Stand, branch: Option<&Branch>) -> Press {
    let say = |text: &str, ready| Press {
        text: text.to_owned(),
        ready,
    };
    let ready = |text: &str| say(text, true);
    let not = |text: &str| say(text, false);
    let here = branch.and_then(|branch| branch.here.as_ref());
    let (Some(branch), Some(here)) = (branch, here) else {
        return ready(match stand.commit {
            Whereabouts::NotHere => {
                "Comes from the repository into a folder of its own. The first time takes longer."
            }
            _ => "Gets a folder of its own. The first time takes longer.",
        });
    };
    let new = match stand.brings {
        Some(n) => count(n, "new commit"),
        None => "the new commits".into(),
    };
    if here.tree.trouble.is_some() {
        return not("");
    }
    match (branch.is_running(), stand.is_in_folder()) {
        (true, true) => return not("It is open. What you save there shows up here."),
        (true, false) => {
            return not(&format!(
                "An earlier state of it is open. Close the editor first, then this brings in {new}."
            ));
        }
        (false, true) => return ready("Already in its folder."),
        (false, false) => {}
    }
    if branch.is_apart() {
        return not("It can't come in like this. What you can do about it is below.");
    }
    // What is in the folder keeps nothing out, and nobody may be surprised by where it went.
    match here.set_aside_first(branch.is_stuck()) {
        Some(aside) => ready(&aside),
        None if branch.is_stuck() => ready(&format!(
            "This branch was rewritten. What you have sent stays on {}, and this opens without it.",
            here.side()
        )),
        None if stand.commit == Whereabouts::NotHere => {
            ready("Brings in the new commits from the repository first.")
        }
        None => ready(&format!("Brings in {new} first.")),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adding {
    pub name: Id,
    pub url: String,
    /// How far it is, once that can be said.
    pub how_far: Option<String>,
    pub stopping: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotAdded {
    pub url: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub name: Id,
    pub url: String,
    /// Where the folders of its branches are.
    pub dir: PathBuf,
    /// Whether changes go out without a press.
    pub auto: bool,
    /// Something is being done with the project as a whole.
    pub busy: bool,
    /// Why the repository could not be asked the last time.
    pub unasked: Option<String>,
    /// When it answered last.
    pub asked: Option<Timestamp>,
    /// Why what is here can't be read.
    pub problem: Option<String>,
    /// Those that are open here first, and then the newest.
    pub branches: Vec<Branch>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
    pub at: At,
    /// Its last commit in the repository. None if the repository doesn't have it any more.
    pub tip: Option<Tip>,
    /// The app's words for opening it, or why that can't be done. None while nobody knows.
    pub how: Option<HowToOpen>,
    /// Its folder on this computer.
    pub here: Option<Here>,
    pub work: Option<Work>,
    /// How far that is over the network.
    pub how_far: Option<String>,
    /// Why the last thing that somebody asked for didn't work.
    pub problem: Option<Problem>,
    /// The release that this was about, if it was opened as one.
    pub problem_of: Option<ReleaseRef>,
    /// Changes were set aside for what didn't work then, and still are.
    pub aside_all_the_same: bool,
    /// The release that was opened last in this window, if that was the last thing opened here.
    pub opened: Option<ReleaseRef>,
    /// The newest release of it.
    pub release: Option<BranchRelease>,
    /// What to know about how it was opened.
    pub remarks: Vec<String>,
    /// What was discarded last in this window, as long as that can be undone with a press.
    pub undo: Option<Undo>,
    /// What became of the person's work when the folder started again without it.
    pub left: Option<Left>,
    /// The side branches that something set aside went to, in this window.
    pub sent_as_it_was: Vec<String>,
    /// How often this window has seen its program end.
    pub ended: u64,
    /// How often words from this window have gone into a commit.
    pub said: u64,
}

/// Something that was discarded with the last press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Undo {
    pub id: Id,
    /// It was in the folder until then. Otherwise it was set aside before that.
    pub from_folder: bool,
}

/// The person's commits didn't go together with the new ones, and the folder has only those.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    /// The side branch that has what was sent, if anything was.
    pub side: Option<String>,
    /// Something wasn't sent, and is set aside.
    pub aside: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tip {
    pub commit: String,
    pub subject: String,
    pub author: String,
    pub committed: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Here {
    pub tree: Worktree,
    /// Some of the commits that aren't in it, the newest first.
    pub new: Vec<NewCommit>,
    /// When something last went to the side branch that it is on, if git still knows.
    pub sent: Option<Timestamp>,
    /// What was typed about the changes before this window was open, or in it.
    pub draft: Option<String>,
    /// Why its changes didn't go by themselves, although they should, and what can be decided.
    pub not_sent: Option<(String, Option<Decision>)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Work {
    Opening {
        /// If it is opened for one of its releases.
        release: Option<ReleaseRef>,
        step: String,
        stopping: bool,
    },
    Sending,
    Getting,
    StartingAgain,
    SettingAside,
    Discarding,
    BringingBack,
    /// Something that was set aside, as it is.
    SendingAside(Id),
    /// Looking what would go with the folder, for the question about that.
    Looking,
    Removing,
}

impl Work {
    /// What it is, in a sentence.
    pub fn explain(&self) -> String {
        match self {
            Work::Opening { stopping: true, .. } => "Stopping.".into(),
            Work::Opening { step, .. } if step.is_empty() => "Opening.".into(),
            Work::Opening { step, .. } => sentence(step),
            Work::Sending | Work::SendingAside(_) => "Sending.".into(),
            Work::Getting => "Getting the new commits.".into(),
            Work::StartingAgain => "Starting again.".into(),
            Work::SettingAside => "Setting your changes aside.".into(),
            Work::Discarding => "Discarding.".into(),
            Work::BringingBack => "Bringing your changes back.".into(),
            Work::Looking => "Looking at what is in the folder.".into(),
            Work::Removing => "Removing the folder.".into(),
        }
    }

    /// Whether the folder is another one after it, so that what was said about the last thing that
    /// somebody did there is old.
    pub fn moves_on(&self) -> bool {
        use Work::*;
        matches!(
            self,
            Opening { .. } | Sending | Getting | StartingAgain | Removing
        )
    }

    pub fn failed(&self) -> &'static str {
        match self {
            Work::Opening { .. } => "It didn't open",
            Work::Sending | Work::SendingAside(_) => "It wasn't sent",
            Work::Getting => "The new commits didn't come in",
            Work::StartingAgain => "It didn't start again",
            Work::SettingAside => "Nothing was set aside",
            Work::Discarding => "Nothing was discarded",
            Work::BringingBack => "It wasn't brought back",
            Work::Looking | Work::Removing => "The folder is still there",
        }
    }
}

/// What a person can say after a refusal, so that the same works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Open a branch although no release has a file that fits to it.
    OpenAnyway(Misfit),
    /// Send also these files that are over the limit, each with its size.
    SendLarge(Vec<(String, u64)>),
    /// The same for something that was set aside.
    SendAside(Id),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Failed {
        heading: &'static str,
        text: String,
        decision: Option<Decision>,
    },
    /// The same places were changed on both sides. Nothing was touched.
    Conflict { files: Vec<String> },
    /// The own commits go on from what the branch was before, and nobody can say which of them were
    /// sent, or the repository doesn't have the branch either. Nothing was touched.
    Rewritten,
    /// What was set aside doesn't fit to these files as they are now. Nothing was touched, and it
    /// is still set aside.
    Unfit { aside: Id, files: Vec<String> },
    /// The program that it was opened with ended with an error.
    Ended { heading: String },
}

impl Branch {
    /// One that nobody here knows anything about.
    pub fn unseen(at: At) -> Self {
        Branch {
            at,
            tip: None,
            how: None,
            here: None,
            work: None,
            how_far: None,
            problem: None,
            problem_of: None,
            aside_all_the_same: false,
            opened: None,
            release: None,
            remarks: Vec::new(),
            undo: None,
            left: None,
            sent_as_it_was: Vec::new(),
            ended: 0,
            said: 0,
        }
    }

    /// Whether there is something here that nobody else has. A merge that only Rampe has made
    /// isn't, and nobody would know what it is that they should send.
    pub fn is_unsent(&self) -> bool {
        self.here.as_ref().is_some_and(Here::is_unsent)
    }

    pub fn is_running(&self) -> bool {
        self.here.as_ref().is_some_and(|h| h.tree.running)
    }

    /// Whether the branch has something that isn't here.
    pub fn has_new(&self) -> bool {
        let here = self.here.as_ref();
        here.is_some_and(|h| !h.tree.gone && (h.tree.new > 0 || h.tree.rewritten))
    }

    /// Whether its last commits were replaced while there are own ones here. Then there is nothing
    /// to join them with.
    pub fn is_stuck(&self) -> bool {
        let here = self.here.as_ref();
        here.is_some_and(|h| h.tree.rewritten && h.tree.own > 0 && !h.tree.gone)
    }

    /// Whether somebody has tried to bring the new commits in, and nothing was touched.
    pub fn is_apart(&self) -> bool {
        matches!(
            self.problem,
            Some(Problem::Conflict { .. } | Problem::Rewritten)
        )
    }

    /// Why nobody can change the files of its folder just now.
    pub fn why_not_change(&self) -> Option<&'static str> {
        let trouble = self.here.as_ref().is_some_and(|h| h.tree.trouble.is_some());
        match self.is_running() {
            true => Some("Close the editor first."),
            false if self.work.is_some() => Some(""),
            false if trouble => Some("The folder isn't as Rampe left it."),
            false => None,
        }
    }

    /// What was discarded with the last press, if it can still be brought back.
    pub fn undoable(&self) -> Option<(&Aside, bool)> {
        let undo = self.undo.as_ref()?;
        let here = self.here.as_ref()?;
        let aside = here.discarded().find(|aside| aside.id == undo.id)?;
        Some((aside, undo.from_folder))
    }

    /// What a person knows it by.
    pub fn title(&self) -> &str {
        let release = self.release.as_ref();
        release.map_or(&self.at.branch, |release| &release.title)
    }

    /// The text on the main button.
    pub fn label(&self) -> String {
        match &self.how {
            Some(Ok(label)) => label.clone(),
            _ => "Open".into(),
        }
    }

    /// What is being done with it, in a sentence.
    pub fn doing(&self) -> Option<String> {
        let doing = self.work.as_ref()?.explain();
        Some(match &self.how_far {
            Some(how_far) => format!("{} · {how_far}", doing.trim_end_matches('.')),
            None => doing,
        })
    }

    /// Why it can't be opened, whatever somebody does here.
    pub fn cannot_open(&self) -> Option<String> {
        match &self.how {
            Some(Err(why)) => Some(sentence(&format!("this branch {why}"))),
            _ => None,
        }
    }

    pub fn age(&self) -> Option<Timestamp> {
        self.tip.as_ref().map(|tip| tip.committed)
    }

    /// Below its name in the list.
    pub fn second(&self, now: Timestamp) -> String {
        match (&self.work, &self.tip) {
            (Some(_), _) => {
                let doing = self.doing().unwrap_or_default();
                doing.trim_end_matches('.').to_owned()
            }
            (None, Some(tip)) => {
                // Its title says what it is about, and is called by the name otherwise.
                let about = match self.release {
                    Some(_) => &self.at.branch,
                    None => &tip.subject,
                };
                format!("{} · {about}", model::ago(tip.committed, now))
            }
            (None, None) if self.here.is_none() => "not looked for yet".into(),
            (None, None) => "not in the repository any more".into(),
        }
    }

    /// The marks in the list, for whoever has it read aloud.
    pub fn marks(&self) -> Vec<&'static str> {
        [
            (self.is_running(), "open now"),
            (self.is_unsent(), "changes not sent"),
            (self.has_new(), "new commits"),
        ]
        .into_iter()
        .filter_map(|(is, word)| is.then_some(word))
        .collect()
    }

    fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        let subject = self.tip.as_ref().map(|tip| tip.subject.to_lowercase());
        self.at.branch.to_lowercase().contains(&query)
            || self.title().to_lowercase().contains(&query)
            || subject.is_some_and(|subject| subject.contains(&query))
    }
}

impl Here {
    /// What a person has out of the way and wants to keep, the newest first.
    pub fn kept_aside(&self) -> impl Iterator<Item = &Aside> {
        let aside = self.tree.aside.iter();
        aside.filter(|aside| aside.discarded.is_none())
    }

    /// What nobody needs any more, as long as Rampe has it.
    pub fn discarded(&self) -> impl Iterator<Item = &Aside> {
        let aside = self.tree.aside.iter();
        aside.filter(|aside| aside.discarded.is_some())
    }

    /// The branch in the repository that has what was changed here.
    pub fn side(&self) -> &str {
        self.tree.side.as_deref().unwrap_or("a branch of its own")
    }

    /// What a press says beforehand that sets something aside. `commits` if commits go too that
    /// were never sent, because they can't be joined with what is new.
    pub fn set_aside_first(&self, commits: bool) -> Option<String> {
        let files = self.tree.changed.len();
        let commits = commits && self.tree.unsent_work > 0;
        Some(match (files, commits) {
            (0, false) => return None,
            (_, true) => "What you haven't sent is set aside first. You can bring it back.".into(),
            (1, _) => "1 changed file is set aside first. You can bring it back.".into(),
            (n, _) => format!("{n} changed files are set aside first. You can bring them back."),
        })
    }

    /// What the question before that says, and whether something is set aside for it. Where the
    /// branch was rewritten, bringing in what is new is the same, and does that.
    pub fn starting_again(&self) -> (String, bool) {
        let first = self.set_aside_first(true).filter(|_| self.tree.rewritten);
        let files = match &first {
            Some(first) => format!("The folder gets the files of the newest commit. {first}"),
            None => {
                "The folder gets the files of the newest commit, without your changes.".to_owned()
            }
        };
        let stays = match &self.tree.side {
            Some(side) if self.tree.own > 0 => {
                format!(" What you have sent stays on {side}, for whoever takes it over.")
            }
            _ => String::new(),
        };
        (format!("{files}{stays}"), first.is_some())
    }

    fn is_unsent(&self) -> bool {
        !self.tree.changed.is_empty() || self.tree.unsent_work > 0
    }

    /// The side branch that has the changes here, if all of them went out and nobody has taken
    /// them over yet.
    pub fn sent_to(&self) -> Option<&str> {
        let tree = &self.tree;
        let is_there = tree.own > 0 && !self.is_unsent();
        tree.side.as_deref().filter(|_| is_there)
    }

    /// What waits to go, in a few words.
    pub fn waiting(&self) -> Option<String> {
        let files = self.tree.changed.len();
        match (files, self.tree.unsent_work) {
            (0, 0) => None,
            (0, commits) => Some(format!(
                "{} not sent yet.",
                match commits {
                    1 => "1 commit is".to_owned(),
                    n => format!("{n} commits are"),
                }
            )),
            (files, _) => Some(count(files, "changed file")),
        }
    }
}

/// Changed files that are only sent if somebody says so, each with its size.
pub fn large(tree: &Worktree) -> Vec<(String, u64)> {
    let size = |path: &str| std::fs::symlink_metadata(tree.dir.join(path)).ok();
    let changed = tree.changed.iter();
    let sizes = changed.filter_map(|c| Some((c.path.clone(), size(&c.path)?.len())));
    sizes.filter(|(_, size)| *size > LARGE).collect()
}

pub fn kind(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "added",
        ChangeKind::Changed => "changed",
        ChangeKind::Removed => "removed",
    }
}

impl Projects {
    pub fn project(&self, name: &Id) -> Option<&Project> {
        self.all.iter().find(|project| project.name == *name)
    }

    pub fn branch(&self, at: &At) -> Option<&Branch> {
        let project = self.project(&at.project)?;
        project.branches.iter().find(|branch| branch.at == *at)
    }

    pub fn branches(&self) -> impl Iterator<Item = &Branch> {
        self.all.iter().flat_map(|project| &project.branches)
    }

    /// Finds the newest release of each branch: one that names it, or one that was made from its
    /// last commit. `releases` are all that there are, the newest first.
    pub fn name_branches(&mut self, releases: &[Release]) {
        let mut named: BTreeMap<&At, &Release> = BTreeMap::new();
        for release in releases {
            let stand = self.stands.get(&release.id);
            if let Some(at) = stand
                .filter(|s| s.is_on_branch())
                .and_then(|s| s.at.as_ref())
            {
                named.entry(at).or_insert(release);
            }
        }
        let from = |tip: &Tip| {
            releases.iter().find(|release| {
                let commit = release.details.as_ref().and_then(|d| d.commit.as_ref());
                commit.is_some_and(|c| !c.dirty && c.id == tip.commit)
            })
        };
        for branch in self.all.iter_mut().flat_map(|p| &mut p.branches) {
            let release = named.get(&branch.at).copied();
            let release = release.or_else(|| from(branch.tip.as_ref()?));
            branch.release = release.map(|release| BranchRelease {
                name: release.id.clone(),
                title: release.title.clone(),
            });
        }
    }

    /// The app's words for opening a release, or those for another branch of its project while
    /// nobody has seen this one.
    pub fn label(&self, stand: &Stand) -> String {
        let label = |how: &Option<HowToOpen>| how.as_ref()?.as_ref().ok().cloned();
        let branch = stand.at.as_ref().and_then(|at| self.branch(at));
        let project = stand.at.as_ref().and_then(|at| self.project(&at.project));
        label(&stand.how)
            .or_else(|| label(&branch?.how))
            .or_else(|| project?.branches.iter().find_map(|b| label(&b.how)))
            .unwrap_or_else(|| "Open".into())
    }

    /// The usual name for a project from there, or that with a number if it is taken.
    pub fn free_name(&self, url: &Address) -> Id {
        let usual = || "project".parse().ok();
        let wanted: Id = match url.name().ok().or_else(usual) {
            Some(wanted) => wanted,
            None => unreachable!("`project` is a name"),
        };
        let numbered = (2..1000).filter_map(|n| format!("{wanted}-{n}").parse().ok());
        std::iter::once(wanted.clone())
            .chain(numbered)
            .find(|name| self.project(name).is_none())
            .unwrap_or(wanted)
    }
}

impl Project {
    /// Which branches to list, and how many others there are: those with a folder here, and the one
    /// that is `picked`. What somebody searches for can be anywhere.
    pub fn listed(
        &self,
        query: &str,
        with_others: bool,
        picked: Option<&str>,
    ) -> (Vec<&Branch>, usize) {
        let searching = !query.trim().is_empty();
        let matching = self.branches.iter().filter(|b| b.matches(query));
        let (shown, others): (Vec<_>, Vec<_>) = matching.partition(|b| {
            searching || with_others || b.here.is_some() || picked == Some(&*b.at.branch)
        });
        (shown, others.len())
    }
}

/// The branches of a project in the order of the list.
pub fn arrange(
    tips: impl IntoIterator<Item = (String, Tip)>,
    mut here: BTreeMap<String, Here>,
    project: &Id,
) -> Vec<Branch> {
    let branch = |name: &str, tip, here| Branch {
        tip,
        here,
        ..Branch::unseen(At::new(project, name))
    };
    let mut branches: Vec<_> = tips
        .into_iter()
        .map(|(name, tip)| branch(&name, Some(tip), here.remove(&name)))
        .collect();
    branches.extend(
        here.into_iter()
            .map(|(name, here)| branch(&name, None, Some(here))),
    );
    branches.sort_by_key(|b| (b.here.is_none(), std::cmp::Reverse(b.age())));
    branches
}

/// What a person asked for on this page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Do {
    /// Clone a repository. Only after a person agreed to what the question says.
    Add {
        name: Id,
        url: Address,
        /// Where the folders of its branches go, if not to the usual place.
        dir: Option<PathBuf>,
    },
    StopAdding,
    /// Look what would go with a project, and ask about that.
    AskToRemove(Id),
    /// With these files, which the question has shown.
    Remove(Id, Vec<OnlyHere>),
    /// Whether changes go without a press.
    SetAuto(Id, bool),
    /// Ask the repository now what is new.
    Ask(Id),
    /// `anyway` also if no release has the files that fit.
    Open {
        at: At,
        anyway: bool,
    },
    /// Open a release as the branch that it names. `at` is where it is likely to be. Changes that
    /// are in its way are set aside, with `words`, which is what was typed about them.
    OpenRelease {
        release: ReleaseRef,
        at: At,
        anyway: bool,
        words: String,
    },
    StopOpening(At),
    /// What was typed about the changes and isn't sent. Empty to forget what was there.
    KeepWords(At, String),
    Send {
        at: At,
        words: String,
        /// Also files that git keeps for ever and that are large.
        large: bool,
    },
    /// Bring in the new commits. Changes are set aside for that, with what was typed about them.
    Get {
        at: At,
        words: String,
    },
    Again(At),
    /// Take the changes out of the folder and keep them.
    SetAside {
        at: At,
        words: String,
    },
    /// The same for what nobody needs: these files, or all.
    Discard {
        at: At,
        files: Option<Vec<String>>,
        words: String,
    },
    /// Put something into the folder again that was set aside or discarded.
    BringBack(At, Id),
    /// Something that is set aside isn't needed any more.
    DiscardAside(At, Id),
    /// Send something that is set aside to a branch of its own, without the folder.
    SendAside {
        at: At,
        id: Id,
        large: bool,
    },
    /// Look what would go with the folder, and ask about that.
    AskToClose(At),
    /// With these files and changes, which the question has shown.
    Close(At, Vec<OnlyHere>, Vec<String>),
    /// Which program's output to keep reading.
    ShowLog(Option<At>),
}

/// What somebody wants to have removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Removable {
    Folder(At),
    Project(Id),
}

/// Something that can be removed, as far as anybody can see before that.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leaving {
    pub target: Removable,
    /// What goes with it and wasn't sent.
    pub files: Vec<OnlyHere>,
    /// What is changed in the folder and wasn't sent, each with its size. It is discarded.
    pub changes: Vec<(Change, u64)>,
}

/// A file and its size. Without one it was removed already.
pub type Going = (String, Option<u64>);

/// The question before something is removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    pub heading: String,
    pub text: String,
    /// What goes with it and wasn't sent, the largest first, below why that is.
    pub lists: Vec<(String, Vec<Going>)>,
    pub button: &'static str,
}

/// `folders` is how many branches of the project are open here.
pub fn removal(leaving: &Leaving, folders: usize) -> Removal {
    let (heading, text, button) = match &leaving.target {
        Removable::Folder(at) => (
            format!("Remove the folder of “{}”?", at.branch),
            match leaving.changes.is_empty() && leaving.files.iter().all(|f| f.aside.is_none()) {
                true => "Everything you changed was sent, so that stays in the repository. The branch can be opened again.".to_owned(),
                false => "What you have sent stays in the repository. The branch can be opened again.".to_owned(),
            },
            "Remove folder",
        ),
        Removable::Project(name) => {
            let folders = match folders {
                0 => String::new(),
                1 => " and the folder of its branch".into(),
                n => format!(" and the folders of its {n} branches"),
            };
            let text = format!(
                "This removes the copy of the repository{folders}. The repository itself stays as it is, with everything you have sent."
            );
            let heading = format!("Remove {name} from this computer?");
            (heading, text, "Remove")
        }
    };
    let name = |file: &OnlyHere| match &leaving.target {
        Removable::Folder(_) => file.path.clone(),
        Removable::Project(_) => format!("{}: {}", file.branch, file.path),
    };
    let aside = {
        let files = leaving.files.iter().filter(|file| file.aside.is_some());
        let files: Vec<_> = files.map(|file| (name(file), Some(file.size))).collect();
        let why = match leaving.target {
            Removable::Folder(_) => {
                "This was set aside and never sent. It goes too, and is nowhere else."
            }
            Removable::Project(_) => {
                "This was set aside or discarded and never sent. It goes too, and is nowhere else."
            }
        };
        (!files.is_empty()).then(|| (why.to_owned(), files))
    };
    let list = |repository: bool| {
        let files = leaving.files.iter().filter(|file| file.aside.is_none());
        let files = files.filter(|file| file.repository == repository);
        let mut files: Vec<_> = files.map(|file| (name(file), Some(file.size))).collect();
        files.sort_by_key(|(_, size)| std::cmp::Reverse(*size));
        let size = model::bytes(files.iter().filter_map(|(_, size)| *size).sum());
        let why = match (files.len(), repository) {
            (0, _) => return None,
            (1, false) => "This was never sent, because the repository leaves it out, and it goes too. Is there something in it that you still need?".to_owned(),
            (_, false) => format!("These were never sent, because the repository leaves them out, and they go too, {size} in all. Is there something in them that you still need?"),
            (1, true) => "This is a repository of its own. All its commits are where it came from, and the copy here goes too.".to_owned(),
            (_, true) => format!("These are repositories of their own. All their commits are where they came from, and the copies here go too, {size} in all."),
        };
        Some((why, files))
    };
    let changes = {
        let files = leaving.changes.iter();
        let files = files.map(|(change, size)| {
            let is_there = change.kind != ChangeKind::Removed;
            (change.path.clone(), is_there.then_some(*size))
        });
        let files: Vec<_> = files.collect();
        let why = match files.len() {
            1 => {
                "This change wasn't sent, and is discarded. If you open the branch again within 14 days, you can bring it back from its menu."
            }
            _ => {
                "These changes weren't sent, and are discarded. If you open the branch again within 14 days, you can bring them back from its menu."
            }
        };
        (!files.is_empty()).then(|| (why.to_owned(), files))
    };
    Removal {
        heading,
        text,
        lists: [changes, aside, list(false), list(true)]
            .into_iter()
            .flatten()
            .collect(),
        button,
    }
}

/// What to say about something that was sent, if the page doesn't show it.
pub fn sent_text(sent: &Sent) -> Option<String> {
    let text = match (sent.pushed, sent.message_unused) {
        (true, false) if sent.remarks.is_empty() => return None,
        (true, false) => "It is sent.",
        (true, true) => {
            "It is sent. What you wrote didn't go with it, because everything had its words already."
        }
        (false, _) => "There was nothing new to send.",
    };
    let remarks = sent.remarks.iter();
    let remarks = remarks.map(|remark| model::plain(&sentence(remark)));
    let all: Vec<_> = std::iter::once(text.to_owned()).chain(remarks).collect();
    Some(all.join(" "))
}

/// What is still there after a folder was removed. Nobody else says it once the folder is gone.
pub fn left_behind(closed: &[Closed]) -> Option<String> {
    let since = closed
        .iter()
        .filter(|closed| !closed.saved_since.is_empty());
    let since = since.map(|closed| {
        format!(
            "Something was saved in {} meanwhile, and that is still there: {}.",
            closed.dir.display(),
            closed.saved_since.join(", ")
        )
    });
    let kept: Vec<_> = closed.iter().flat_map(|closed| &closed.kept).collect();
    let kept = (!kept.is_empty()).then(|| {
        let kept = kept.iter().map(|path| path.display().to_string());
        let kept: Vec<_> = kept.collect();
        format!(
            "Files of yours from before are still there: {}.",
            kept.join(", ")
        )
    });
    let all: Vec<_> = since.chain(kept).collect();
    (!all.is_empty()).then(|| all.join(" "))
}

/// Without core's words about the files that it has kept next to a folder. The page shows those as
/// long as they are there.
pub fn without_kept(text: &str) -> String {
    let about = kept_text(&[]);
    let about = about.split_once(": ").map_or(&*about, |(about, _)| about);
    let lines = text.lines().filter(|line| !line.starts_with(about));
    lines.collect::<Vec<_>>().join("\n")
}

/// A problem in the window's own words where core's would send somebody to a terminal.
pub fn explain(text: &str, decision: Option<&Decision>) -> String {
    match decision {
        Some(Decision::OpenAnyway(Misfit { file, why, .. })) => match why {
            NoFit::Other => format!(
                "This branch needs its own {file}, and no release has it yet. Ask whoever works on it to publish one."
            ),
            NoFit::Changed => format!(
                "What {file} is made from has changed here, so no release can have the one that fits. Send your changes, and ask whoever works on this branch to publish one with them."
            ),
            NoFit::Unknown => format!(
                "This branch needs {file} from a release, and this computer knows none that has it. Ask whoever works on it to publish one, or where its releases are."
            ),
            NoFit::Expired => format!(
                "This branch needs {file} from a release, and the files of those that had it were cleaned up here. Ask whoever works on it to publish a new one."
            ),
        },
        Some(Decision::SendLarge(files)) => {
            let named = files
                .iter()
                .map(|(path, size)| format!("{path} ({})", model::bytes(*size)));
            format!(
                "Nothing was sent, because of large files: {}. Everybody who gets this repository gets them, for ever. If they don't belong there, take them out of the folder or name them in “.gitignore”.",
                named.collect::<Vec<_>>().join(", ")
            )
        }
        // Core names the files, and then its option for a terminal.
        Some(Decision::SendAside(_)) => {
            let named = text.split(" Git keeps them").next().unwrap_or(text);
            format!("{named} Everybody who gets this repository gets them, for ever.")
        }
        None => text.to_owned(),
    }
}

/// `lantern.tscn`, or how many there are.
pub fn files_text(files: &[Change]) -> String {
    match files {
        [one] => one.path.clone(),
        files => count(files.len(), "file"),
    }
}

/// What became of the person's work, where the folder started again without it.
pub fn left_text(left: &Left) -> String {
    let lost = match (&left.side, left.aside) {
        (Some(side), true) => {
            format!("what you have sent is on {side}, and what you hadn't sent is set aside below.")
        }
        (Some(side), false) => format!("what you have sent is on {side}."),
        (None, _) => "all of it is set aside below.".into(),
    };
    format!(
        "What you changed and what is new don't go together, so the folder has only what is new. Nothing is lost: {lost}"
    )
}

/// What core says, with the lines apart that it wants in a terminal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Advice {
    pub words: String,
    pub commands: Vec<String>,
    /// What comes after them, such as git's own words.
    pub more: String,
}

pub fn advice(text: &str) -> Advice {
    let mut advice = Advice::default();
    for line in text.lines() {
        let words = match (line.strip_prefix("  "), advice.commands.is_empty()) {
            (Some(line), _) => {
                // The end of a sentence that isn't one.
                let line = line.trim();
                let line = line.strip_suffix('.').unwrap_or(line);
                advice.commands.push(line.to_owned());
                continue;
            }
            (None, true) => &mut advice.words,
            (None, false) => &mut advice.more,
        };
        if !words.is_empty() {
            words.push('\n');
        }
        words.push_str(line);
    }
    advice.more = match advice.more.is_empty() {
        true => String::new(),
        false => sentence(&advice.more),
    };
    advice
}

/// How far git is with the remote, without its words for what it does. Nothing about steps that
/// come before anything moves.
pub fn how_far(line: &str) -> Option<String> {
    let (what, rest) = line.split_once(": ")?;
    let (percent, rest) = rest.trim_start().split_once('%')?;
    percent.parse::<u8>().ok()?;
    match what {
        "Receiving objects"
        | "Writing objects"
        | "Downloading LFS objects"
        | "Uploading LFS objects" => {
            let size = rest.split_once("), ").map(|(_, size)| size);
            let size = size.and_then(|size| size.split([',', '|']).next());
            let size = size
                .map(str::trim)
                .filter(|size| size.starts_with(|c: char| c.is_ascii_digit()));
            Some(match size {
                Some(size) => format!("{percent}%, {size}"),
                None => format!("{percent}%"),
            })
        }
        "Resolving deltas" => Some(format!("unpacking, {percent}%")),
        _ => None,
    }
}

/// The paragraphs of the question what adding a project means, in the words of core. The address
/// is one of its own, and is said if it is the one.
pub fn question(url: &Address) -> Vec<(String, bool)> {
    let text = rampe_core::project::Projects::question(url);
    let paragraphs = text.split("\n\n").map(str::trim);
    paragraphs
        .map(|text| match text == url.as_str() {
            true => (text.to_owned(), true),
            false => (model::quoted(text), false),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use jiff::SignedDuration;

    use super::*;

    fn now() -> Timestamp {
        "2026-12-27T12:00:00Z".parse().unwrap()
    }

    /// With one branch for each of these ages in days.
    fn project(name: &str, days: impl IntoIterator<Item = i64>) -> Project {
        let name: Id = name.parse().unwrap();
        let tip = |days: i64| Tip {
            commit: "0".repeat(40),
            subject: format!("Study of day {days}"),
            author: "Agent".into(),
            committed: now() - SignedDuration::from_hours(24 * days),
        };
        let days = days.into_iter();
        let tips = days.enumerate().map(|(n, d)| (format!("b{n}"), tip(d)));
        Project {
            branches: arrange(tips, BTreeMap::new(), &name),
            name,
            url: String::new(),
            dir: PathBuf::new(),
            auto: false,
            busy: false,
            unasked: None,
            asked: None,
            problem: None,
        }
    }

    #[test]
    fn only_folders_are_listed_until_somebody_asks_for_more() {
        let mut project = project("game", 1..40);
        let names = |(shown, others): (Vec<&Branch>, usize)| {
            let names = shown.iter().map(|b| b.at.branch.clone());
            (names.collect::<Vec<_>>(), others)
        };
        assert_eq!(names(project.listed("", false, None)), (vec![], 39));
        // The one on the page doesn't go from under it.
        let picked = names(project.listed("", false, Some("b7")));
        assert_eq!(picked, (vec!["b7".into()], 38));
        assert_eq!(project.listed("", true, None).0.len(), 39);

        // A search goes through names, subjects and titles of all.
        project.branches[4].release = Some(BranchRelease {
            name: release("one"),
            title: "Warmer light".into(),
        });
        let found = |query| {
            let (shown, others) = project.listed(query, false, None);
            assert!(shown.len() + others == 39 || others == 0);
            shown.len()
        };
        assert_eq!(found("DAY 39"), 1);
        assert_eq!(found(" b38 "), 1);
        assert_eq!(found("warmer"), 1);
        assert_eq!(found("nothing"), 0);
    }

    fn release(id: &str) -> ReleaseRef {
        ReleaseRef {
            source: "local".parse().unwrap(),
            app: "game".parse().unwrap(),
            release: id.parse().unwrap(),
        }
    }

    #[test]
    fn a_line_says_beforehand_what_a_press_does() {
        let name: Id = "game".parse().unwrap();
        let tree = Worktree {
            project: name.clone(),
            branch: "look".into(),
            dir: "/work/look".into(),
            side: None,
            commit: Some("0".repeat(40)),
            changed: Vec::new(),
            unsent: 0,
            unsent_work: 0,
            own: 0,
            new: 0,
            rewritten: false,
            gone: false,
            running: false,
            log: None,
            files: BTreeMap::new(),
            kept: Vec::new(),
            aside: Vec::new(),
            trouble: None,
            release: None,
        };
        let here = Here {
            tree,
            new: Vec::new(),
            sent: None,
            draft: None,
            not_sent: None,
        };
        let mut branch = arrange([], BTreeMap::from([("look".into(), here)]), &name).remove(0);
        let stand = |commit, brings| Stand {
            at: Some(At::new(&name, "look")),
            brings,
            ..Stand::nowhere(commit)
        };
        let has = stand(Whereabouts::OnBranch, Some(0));
        let new = stand(Whereabouts::OnBranch, Some(3));
        let unknown = stand(Whereabouts::NotHere, None);
        let says = |stand: &Stand, branch: Option<&Branch>, ready: bool, words: &str| {
            let press = press(stand, branch);
            assert_eq!(press.ready, ready, "{press:?}");
            assert!(press.text.contains(words), "{press:?}");
        };
        let first = stand(Whereabouts::OnBranch, None);
        says(&first, None, true, "Gets a folder of its own");
        says(&unknown, None, true, "Comes from the repository into");
        says(&has, Some(&branch), true, "Already in its folder");
        says(&new, Some(&branch), true, "Brings in 3 new commits first");
        says(&unknown, Some(&branch), true, "from the repository first");

        // What isn't sent keeps nothing out, and is said only if something new comes in.
        let change = |branch: &mut Branch, what: &dyn Fn(&mut Worktree)| {
            what(&mut branch.here.as_mut().unwrap().tree);
        };
        change(&mut branch, &|tree| {
            tree.changed = vec![rampe_core::project::Change {
                path: "a.txt".into(),
                kind: ChangeKind::Changed,
            }];
        });
        says(&has, Some(&branch), true, "Already in its folder");
        let one = "1 changed file is set aside first. You can bring it back.";
        says(&new, Some(&branch), true, one);
        says(&unknown, Some(&branch), true, one);
        change(&mut branch, &|tree| {
            let mut other = tree.changed[0].clone();
            other.path = "b.txt".into();
            tree.changed.push(other);
        });
        let both = "2 changed files are set aside first. You can bring them back.";
        says(&new, Some(&branch), true, both);
        // A commit that wasn't sent comes along if it can, and nobody knows that before.
        change(&mut branch, &|tree| tree.unsent_work = 1);
        says(&new, Some(&branch), true, both);
        change(&mut branch, &|tree| tree.running = true);
        says(&has, Some(&branch), false, "It is open.");
        says(&new, Some(&branch), false, "Close the editor first");

        change(&mut branch, &|tree| {
            (tree.running, tree.rewritten, tree.own) = (false, true, 1);
            (tree.side, tree.unsent_work) = (Some("rampe/look/1".into()), 0);
            tree.changed.clear();
        });
        // The folder starts again with it, and what was sent stays where it is.
        says(&new, Some(&branch), true, "stays on rampe/look/1");
        says(&has, Some(&branch), true, "Already in its folder");
        change(&mut branch, &|tree| tree.unsent_work = 1);
        let unsent = "What you haven't sent is set aside first. You can bring it back.";
        says(&new, Some(&branch), true, unsent);
        let again = |branch: &Branch| branch.here.as_ref().unwrap().starting_again();
        let (text, sets_aside) = again(&branch);
        assert!(sets_aside && text.contains(unsent), "{text}");
        assert!(text.contains("stays on rampe/look/1"), "{text}");
        change(&mut branch, &|tree| tree.unsent_work = 0);
        assert!(!again(&branch).1);
        change(&mut branch, &|tree| tree.rewritten = false);
        for problem in [Problem::Conflict { files: Vec::new() }, Problem::Rewritten] {
            branch.problem = Some(problem);
            says(&new, Some(&branch), false, "below");
        }
    }

    #[test]
    fn what_a_folder_has_opens_also_if_the_branch_has_left_it_behind() {
        use Whereabouts::*;
        for commit in [NoProject, NotHere, OnBranch, NotOnBranch, OnNoBranch] {
            let opens = |brings| {
                let stand = Stand {
                    brings,
                    ..Stand::nowhere(commit)
                };
                stand.opens()
            };
            let is_there = matches!(commit, OnBranch | NotHere);
            assert_eq!((opens(None), opens(Some(2))), (is_there, is_there));
            assert_eq!(opens(Some(0)), commit != NoProject, "{commit:?}");
        }
    }

    #[test]
    fn a_second_project_of_the_same_name_gets_a_number() {
        let url: Address = "https://example.com/somebody/game.git".parse().unwrap();
        let mut projects = Projects::default();
        assert_eq!(projects.free_name(&url).as_str(), "game");
        projects.all = vec![project("game", []), project("game-2", [])];
        assert_eq!(projects.free_name(&url).as_str(), "game-3");
    }

    #[test]
    fn a_question_names_what_goes_the_largest_first() {
        let name: Id = "game".parse().unwrap();
        let one = |path: &str, size| OnlyHere {
            branch: "look".into(),
            path: path.into(),
            size,
            repository: false,
            aside: None,
        };
        let ask = |target: &Removable, files: &[OnlyHere]| {
            let leaving = Leaving {
                target: target.clone(),
                files: files.to_vec(),
                changes: Vec::new(),
            };
            removal(&leaving, 2)
        };
        let folder = Removable::Folder(At::new(&name, "look"));
        let found = ask(&folder, &[]);
        assert_eq!(found.lists, []);
        let files = [one("a.txt", 0), one("out/", 1_500_000_000)];
        let found = ask(&folder, &files);
        let wanted = [
            ("out/".to_owned(), Some(1_500_000_000)),
            ("a.txt".into(), Some(0)),
        ];
        assert_eq!(found.lists.len(), 1);
        assert_eq!(found.lists[0].1, wanted);
        assert!(found.lists[0].0.contains("1.5 GB in all"));
        // Nobody may think that one of these is left out by the repository.
        let addon = OnlyHere {
            repository: true,
            ..one("addon/", 7)
        };
        let found = ask(&folder, &[addon, files[0].clone()]);
        let names: Vec<_> = found.lists.iter().map(|(_, files)| &*files[0].0).collect();
        assert_eq!(names, ["a.txt", "addon/"]);
        assert!(found.lists[0].0.starts_with("This was never sent"));
        assert!(
            found.lists[1]
                .0
                .starts_with("This is a repository of its own")
        );
        let aside = OnlyHere {
            aside: Some("20261231-120000-abcdef".parse().unwrap()),
            ..one("look.txt", 7)
        };
        let found = ask(&folder, &[aside, files[0].clone()]);
        assert_eq!(found.lists.len(), 2);
        // What the person made comes before what a program has left there.
        assert!(found.lists[0].0.starts_with("This was set aside and"));
        assert_eq!(found.lists[0].1, [("look.txt".to_owned(), Some(7))]);
        assert!(!found.text.contains("Everything you changed was sent"));
        let change = Change {
            path: "b.txt".into(),
            kind: ChangeKind::Added,
        };
        let gone = Change {
            path: "c.txt".into(),
            kind: ChangeKind::Removed,
        };
        let leaving = Leaving {
            target: folder.clone(),
            files: files.to_vec(),
            changes: vec![(change, 5), (gone, 0)],
        };
        let found = removal(&leaving, 1);
        assert_eq!(found.lists.len(), 2);
        assert_eq!(
            found.lists[0].1,
            [("b.txt".to_owned(), Some(5)), ("c.txt".to_owned(), None)]
        );
        assert!(found.lists[0].0.contains("within 14 days"));
        assert!(!found.text.contains("Everything you changed was sent"));
        let project = Removable::Project(name);
        let found = ask(&project, &files);
        assert!(found.text.contains("the folders of its 2 branches"));
        assert_eq!(found.lists[0].1[1].0, "look: a.txt");
    }

    #[test]
    fn what_became_of_work_that_didnt_fit_is_said_with_where_it_is() {
        let left = |side: Option<&str>, aside| {
            let side = side.map(str::to_owned);
            left_text(&Left { side, aside })
        };
        let sent = left(Some("rampe/look/1"), false);
        assert!(sent.contains("is on rampe/look/1") && !sent.contains("set aside"));
        let both = left(Some("rampe/look/1"), true);
        assert!(both.contains("is on rampe/look/1") && both.contains("set aside below"));
        let nothing = left(None, true);
        assert!(!nothing.contains("have sent") && nothing.contains("all of it is set aside"));
    }

    #[test]
    fn something_is_said_about_what_was_sent_only_if_there_is_more_to_know() {
        let sent = |pushed, message_unused, remarks: &[&str]| {
            sent_text(&Sent {
                project: "game".parse().unwrap(),
                branch: "look".into(),
                side: "rampe/look/1".into(),
                commit: "0".repeat(40),
                files: 1,
                pushed,
                message_unused,
                remarks: remarks.iter().map(|r| (*r).to_owned()).collect(),
                kept: Vec::new(),
            })
        };
        assert_eq!(sent(true, false, &[]), None);
        assert_eq!(
            sent(true, false, &["2 files have come"]).unwrap(),
            "It is sent. 2 files have come."
        );
        assert_eq!(
            sent(false, true, &[]).unwrap(),
            "There was nothing new to send."
        );
        let both = sent(true, true, &["one came"]).unwrap();
        assert!(both.contains("What you wrote didn't go"), "{both}");
        assert!(both.ends_with(" One came."), "{both}");
    }

    #[test]
    fn what_is_left_after_a_folder_is_named() {
        let closed = Closed {
            branch: "look".into(),
            dir: "/work/look".into(),
            was_there: true,
            ignored: vec!["out/".into()],
            saved_since: Vec::new(),
            kept: Vec::new(),
            aside: Vec::new(),
        };
        assert_eq!(left_behind(std::slice::from_ref(&closed)), None);
        let left = Closed {
            saved_since: vec!["late.txt".into()],
            kept: vec!["/work/look (kept)/a.txt".into()],
            ..closed.clone()
        };
        assert_eq!(
            left_behind(&[closed, left]).unwrap(),
            "Something was saved in /work/look meanwhile, and that is still there: late.txt. Files of yours from before are still there: /work/look (kept)/a.txt."
        );
    }

    #[test]
    fn what_the_page_shows_itself_is_said_once() {
        let kept = kept_text(&["/work/look (kept)/a.txt".into()]);
        assert_eq!(without_kept(&kept), "");
        let all = format!("nobody is there\n{kept}");
        assert_eq!(without_kept(&all), "nobody is there");
        assert_eq!(without_kept("one\n  two"), "one\n  two");
    }

    #[test]
    fn what_belongs_into_a_terminal_is_told_from_the_words() {
        let found = advice(
            "Git has no login. Run this once:\n  git ls-remote https://example.com/game.git\ngit could not get it: No.\nNever.",
        );
        assert_eq!(found.words, "Git has no login. Run this once:");
        assert_eq!(
            found.commands,
            ["git ls-remote https://example.com/game.git"]
        );
        assert_eq!(found.more, "Git could not get it: No.\nNever.");
        let end = advice("Tell it once:\n  git config --global user.name \"Your Name\".");
        assert_eq!(
            end.commands,
            ["git config --global user.name \"Your Name\""]
        );
        assert_eq!(end.more, "");
        let plain = advice("Nobody is there.\nTry later.");
        assert_eq!(plain.words, "Nobody is there.\nTry later.");
        assert_eq!((plain.commands.len(), &*plain.more), (0, ""));
    }

    #[test]
    fn how_far_it_is_has_no_words_of_git() {
        for (line, wanted) in [
            (
                "Receiving objects:  45% (450/1000), 12.00 MiB | 3.00 MiB/s",
                Some("45%, 12.00 MiB"),
            ),
            ("Receiving objects:   1% (1/100)", Some("1%")),
            (
                "Writing objects: 100% (3/3), 280 bytes | 280.00 KiB/s, done.",
                Some("100%, 280 bytes"),
            ),
            ("Writing objects: 100% (3/3), done.", Some("100%")),
            (
                "Uploading LFS objects:  50% (1/2), 12 MB | 3 MB/s",
                Some("50%, 12 MB"),
            ),
            ("Resolving deltas:  30% (3/10)", Some("unpacking, 30%")),
            ("remote: Compressing objects:  45% (9/20)", None),
            ("Enumerating objects: 7, done.", None),
            ("Receiving objects: many% (1/2)", None),
            ("", None),
        ] {
            assert_eq!(how_far(line).as_deref(), wanted, "{line}");
        }
    }
}
