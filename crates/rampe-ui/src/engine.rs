//! Does what the window asks for, on threads of its own, and tells it what the store, the build
//! servers and the repositories on GitHub look like now. The window never waits for any of it.

mod projects;

pub use projects::Pace as ProjectsPace;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use async_channel::Receiver;
use jiff::Timestamp;
use rampe_core::ahead::{Care, Space};
use rampe_core::changes::Changes;
use rampe_core::cleanup::{Cleaned, Usage};
use rampe_core::github;
use rampe_core::linked::{Linked, Preparation, SourceChange};
use rampe_core::login::{self, SearchPath};
use rampe_core::model::{Id, Target};
use rampe_core::release::Release;
use rampe_core::report::Effort;
use rampe_core::repositories::{Added, LinkedRepository};
use rampe_core::run::Running;
use rampe_core::server::PolicyRequest;
use rampe_core::source::Refused;
use rampe_core::store::{self, ReleaseRef, Store};
use rampe_core::sync::{self, Follow, Handle, Synced};
use rampe_core::{Error, Kind, Result, run};

use crate::load;
use crate::model::{
    self, Activity, Intent, Library, Notice, Place, Problem, Sending, Server, Snapshot, State,
    Step, Where,
};
use crate::project::{At, Do, Leaving};
use crate::repository::{self, Standing};
use crate::settings::{PolicyChange, Saving};

/// How often to look for changes that another process made.
const LOOK: Duration = Duration::from_secs(1);

/// How often to show how far a download is.
const PROGRESS: Duration = Duration::from_millis(100);

/// Lines of a log in the window.
const LOG_LINES: usize = 200;

/// How long the last reports and notes may take when the window closes. What isn't sent by then
/// goes the next time.
const LAST_REPORTS: Duration = Duration::from_secs(10);

/// How long everything may take to end when the window closes. An app or a build gets some seconds
/// before it is killed. What a build made has to go too, and that can be a lot.
const LAST_RUNS: Duration = Duration::from_secs(8);
const LAST_BUILDS: Duration = Duration::from_secs(25);

/// How often to show how far a preparation is. Nobody waits for one.
const QUIET_PROGRESS: Duration = Duration::from_millis(500);

/// How long a preparation may take to let go of its release. If its server is silent just then,
/// the store says that the release is in use.
const LET_GO: Duration = Duration::from_secs(5);

/// When to look again whether there is room.
const NO_ROOM: Duration = Duration::from_secs(10 * 60);

/// How often to try again to send something while the server answers.
const AGAIN: Duration = Duration::from_secs(60);

/// When the window does something by itself.
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    /// Between something new, or something that somebody did, and preparing a release.
    pub calm: Duration,
    /// After a preparation that failed. Doubles with each one in a row.
    pub rest: Duration,
    pub longest_rest: Duration,
    /// How often to see whether a cleanup is due.
    pub look: Duration,
    pub care: Care,
    /// How often a repository is asked. A build server says by itself when something is new.
    pub github: github::Pace,
    pub projects: projects::Pace,
}

impl Default for Pace {
    fn default() -> Self {
        Pace {
            calm: Duration::from_secs(4),
            rest: Duration::from_secs(60),
            longest_rest: Duration::from_secs(60 * 60),
            look: Duration::from_secs(5),
            care: Care::default(),
            github: github::Pace::default(),
            projects: projects::Pace::default(),
        }
    }
}

pub enum Event {
    Changed(Box<Snapshot>),
    Notice(Notice),
    /// Somebody wants to remove this, and can decide about it now.
    Leaving(Leaving),
}

/// What the window holds. Watching and following end with the last one.
#[derive(Clone)]
pub struct Engine {
    work: Work,
    _alive: Arc<()>,
}

impl std::ops::Deref for Engine {
    type Target = Work;
    fn deref(&self) -> &Work {
        &self.work
    }
}

/// What every thread needs.
#[derive(Clone)]
pub struct Work {
    root: PathBuf,
    live: Arc<Mutex<Live>>,
    wake: mpsc::Sender<Wake>,
    events: async_channel::Sender<Event>,
    pace: Pace,
    /// Whom to ask for the `PATH` of this person before something is built or started from that.
    shell: PathBuf,
    projects: projects::Threads,
}

type Flag = Arc<AtomicBool>;

/// What is going on in this process and isn't in the store.
#[derive(Default)]
struct Live {
    /// Releases that are about to start or to be built.
    preparing: BTreeMap<ReleaseRef, Beginning>,
    downloads: BTreeMap<ReleaseRef, Download>,
    /// Apps and builds this window started.
    running: BTreeMap<Id, Begun>,
    /// All runs this window started, also those that have ended.
    started: BTreeSet<Id>,
    /// Builds that somebody stopped here and that made nothing, however well they ended.
    stopped: BTreeSet<Id>,
    problems: BTreeMap<ReleaseRef, Problem>,
    /// What goes to each build server. Gone when there is nothing left.
    outboxes: BTreeMap<Id, Outbox>,
    servers: BTreeMap<Id, Followed>,
    repositories: BTreeMap<Id, FollowedRepository>,
    /// Changes of cleanup policies from this window.
    policies: BTreeMap<Where, Changing>,
    /// Changes of sources and of how they are used, one after the other in the order that somebody
    /// asked for them. `None` while nobody works on them.
    changes: Option<VecDeque<Intent>>,
    /// Somebody wants to know what every build server keeps, also one that is added later.
    measuring: bool,
    log: Option<Id>,
    ahead: Ahead,
    cleanup: ByItself,
    projects: projects::Live,
}

/// Something that somebody asked for and that has no run yet.
struct Beginning {
    /// Setting it gives up.
    stop: Flag,
    /// How far a build is. `None` if an app is going to start.
    build: Option<Step>,
}

/// A run of this window.
struct Begun {
    release: ReleaseRef,
    /// Setting it stops the run.
    stop: Flag,
    is_build: bool,
}

/// Downloading releases before anybody asks for them. One at a time, and only while nobody plays
/// or waits for a download.
#[derive(Default)]
struct Ahead {
    /// A thread looks for something to prepare, or prepares it.
    busy: bool,
    now: Option<(ReleaseRef, Download)>,
    /// When to look for something. `None` until something changes.
    due: Option<Instant>,
    /// What to leave alone for a while after it failed: one release, or all of a source that
    /// can't be reached.
    rests: BTreeMap<(Id, Option<ReleaseRef>), Rest>,
    /// Why the last attempt for a release failed.
    failed: BTreeMap<ReleaseRef, String>,
    no_room: BTreeSet<ReleaseRef>,
    disk_full: BTreeSet<ReleaseRef>,
    /// Downloads that somebody stopped. They aren't started again until somebody asks for them, or
    /// opens the window again.
    stopped: BTreeSet<ReleaseRef>,
    /// Nothing starts while there is one.
    holds: usize,
}

struct Rest {
    until: Instant,
    length: Duration,
}

/// Cleaning up without being asked.
#[derive(Default)]
struct ByItself {
    busy: bool,
    due: Option<Instant>,
    /// Why it didn't work the last time.
    problem: Option<String>,
}

impl Ahead {
    /// Stops what is on its way. It goes on from there another time.
    fn give_way(&self) {
        if let Some((_, download)) = &self.now {
            download.stop.store(true, Ordering::Relaxed);
        }
    }

    fn rests(&self, release: &ReleaseRef) -> bool {
        let source = release.source.clone();
        let [all, one] = [None, Some(release.clone())].map(|which| (source.clone(), which));
        let now = Instant::now();
        [all, one]
            .iter()
            .any(|key| self.rests.get(key).is_some_and(|rest| rest.until > now))
    }

    fn succeeded(&mut self, release: &ReleaseRef) {
        self.failed.remove(release);
        self.rests.retain(|(source, which), _| {
            *source != release.source || which.as_ref().is_some_and(|r| r != release)
        });
    }

    fn didnt_work(&mut self, release: ReleaseRef, e: &Error, pace: &Pace) {
        // A full disk, or a server that can't be reached, is no better for the next release.
        let all = matches!(e.kind, Kind::Unreachable | Kind::Io);
        let key = (release.source.clone(), (!all).then(|| release.clone()));
        let length = match self.rests.get(&key) {
            Some(rest) => (rest.length * 2).min(pace.longest_rest),
            None => pace.rest,
        };
        let until = Instant::now() + length;
        self.rests.insert(key, Rest { until, length });
        // Busy is no failure: something else has it, or the clock looks wrong.
        if e.kind != Kind::Busy {
            self.failed.insert(release, words(e));
        }
    }
}

/// While it exists, nothing is prepared. For what needs a source or a release for itself.
struct Hold<'a>(&'a Work);

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        locked(&self.0.live).ahead.holds -= 1;
    }
}

/// Changes of the cleanup policy of one place. They are made one after the other, because each
/// starts from what the one before left.
#[derive(Default)]
struct Changing {
    queue: VecDeque<PolicyChange>,
    busy: bool,
    /// The build server that they are for, unless it is this computer. Another one can get its
    /// name, and has nothing to do with them.
    server: Option<Linked>,
    /// What came of the ones since somebody last saw all of them end.
    result: Option<std::result::Result<(), String>>,
}

impl Changing {
    fn state(&self) -> Option<Saving> {
        match (&self.result, self.busy) {
            (_, true) => Some(Saving::Now),
            (None, _) => None,
            (Some(Ok(())), _) => Some(Saving::Saved),
            (Some(Err(reason)), _) => Some(Saving::Failed(reason.clone())),
        }
    }
}

/// Reports and notes for one build server. They go one after the other, because several large ones
/// at once only take each other's time.
#[derive(Default)]
struct Outbox {
    queue: VecDeque<(Id, Effort)>,
    /// The run that something is being sent of.
    now: Option<Id>,
}

struct Download {
    have: u64,
    size: u64,
    stop: Flag,
}

/// A build server while this window follows it.
struct Followed {
    linked: Linked,
    gone: Flag,
    answer: Option<std::result::Result<(), String>>,
    answered: Option<Timestamp>,
    /// What it offers and what isn't accepted.
    refused: Vec<Refused>,
    /// What it kept when it last said so. `None` until somebody wanted to know.
    measured: Option<(Usage, Cleaned)>,
    /// Why it didn't say so the last time.
    unmeasured: Option<String>,
}

impl Followed {
    fn is_measured(&self) -> bool {
        self.measured.is_some() || self.unmeasured.is_some()
    }

    /// What was known stays when the server can't be reached: somebody may be reading it, or
    /// typing next to it.
    fn measure(&mut self, measured: std::result::Result<(Usage, Cleaned), String>) {
        match measured {
            Ok(measured) => (self.measured, self.unmeasured) = (Some(measured), None),
            Err(reason) => self.unmeasured = Some(reason),
        }
    }
}

/// A repository while this window follows it.
struct FollowedRepository {
    linked: LinkedRepository,
    gone: Flag,
    /// Reaches the thread that waits for the time of the next question.
    handle: Handle,
    standing: Standing,
    /// Somebody wants to know now.
    looking: bool,
    /// What it offers and what isn't accepted.
    refused: Vec<Refused>,
}

impl FollowedRepository {
    /// Asks at once and doesn't wait for its turn. Before the time that GitHub named nobody can
    /// have that, so nothing pretends to look.
    fn look_now(&mut self) {
        if !matches!(self.standing, Standing::Rests(_)) {
            self.looking = true;
            self.handle.look_now();
        }
    }

    fn end(&self) {
        self.gone.store(true, Ordering::Relaxed);
        self.handle.stop();
    }

    /// What came of a look.
    fn learn(&mut self, result: std::result::Result<&Synced, &Error>) {
        self.looking = false;
        self.standing = match result {
            Ok(synced) => Standing::after(synced.unfinished),
            Err(e) => Standing::failed(e, words(e)),
        };
        let Ok(synced) = result else { return };
        // A look that GitHub broke off says nothing about the ones that it didn't get to.
        if !matches!(self.standing, Standing::Rests(_)) {
            self.refused.clear();
        }
        let new = |refused: &Refused| {
            let mut known = self.refused.iter();
            !known.any(|old| (&old.app, &old.release) == (&refused.app, &refused.release))
        };
        let new: Vec<_> = synced.refused.iter().filter(|r| new(r)).cloned().collect();
        self.refused.extend(new);
    }
}

impl Live {
    /// The same as [`followed`](Live::followed) for a repository.
    fn followed_repository(&mut self, name: &Id, gone: &Flag) -> Option<&mut FollowedRepository> {
        let repository = self.repositories.get_mut(name)?;
        Arc::ptr_eq(&repository.gone, gone).then_some(repository)
    }

    /// Whether a source that isn't this computer would give its files now.
    fn answers(&self, source: &Id) -> bool {
        match (self.servers.get(source), self.repositories.get(source)) {
            (Some(server), _) => server.answer == Some(Ok(())),
            (None, Some(repository)) => matches!(repository.standing, Standing::Answered(_)),
            (None, None) => false,
        }
    }

    /// What is prepared of this app, if anybody follows its source.
    fn preparing_of(&self, release: &ReleaseRef) -> Option<Preparation> {
        let server = self.servers.get(&release.source);
        let server = server.map(|server| &server.linked.preparing);
        let repository = self.repositories.get(&release.source);
        let repository = repository.map(|repository| &repository.linked.preparing);
        Some(server.or(repository)?.of(&release.app))
    }

    /// The server that the thread with this flag follows. Another one may have its name by now.
    fn followed(&mut self, name: &Id, gone: &Flag) -> Option<&mut Followed> {
        let server = self.servers.get_mut(name)?;
        Arc::ptr_eq(&server.gone, gone).then_some(server)
    }

    fn same_server(&mut self, linked: &Linked) -> Option<&mut Followed> {
        let server = self.servers.get_mut(&linked.name)?;
        server.linked.is_same_server(linked).then_some(server)
    }
}

enum Wake {
    /// The store changed, or a server answered.
    Read,
    /// Only something in `Live` changed that is added when it is shown.
    Show,
}

impl Live {
    /// Whether this window is starting, running or building it already.
    fn is_busy(&self, release: &ReleaseRef) -> bool {
        self.preparing.contains_key(release)
            || self.running.values().any(|begun| begun.release == *release)
    }

    /// Whether somebody is playing or waiting for something. A download takes disk, processor and
    /// network from a game, and each of them can make it stutter.
    fn is_wanted(&self) -> bool {
        self.ahead.holds > 0
            || !(self.downloads.is_empty() && self.preparing.is_empty() && self.running.is_empty())
    }
}

fn locked(live: &Mutex<Live>) -> MutexGuard<'_, Live> {
    live.lock().unwrap_or_else(PoisonError::into_inner)
}

fn words(e: &Error) -> String {
    // The error's own say what to type into a terminal.
    if let Some(trouble) = e.token_trouble() {
        return repository::trouble(trouble).into();
    }
    model::plain(&model::sentence(&e.message))
}

impl Engine {
    /// Starts watching the store in `root`, which doesn't have to exist.
    pub fn start(root: PathBuf) -> (Self, Receiver<Event>) {
        Self::start_with(root, Pace::default(), login::shell())
    }

    /// `shell` is asked for its `PATH`, as a login shell.
    pub fn start_with(root: PathBuf, pace: Pace, shell: PathBuf) -> (Self, Receiver<Event>) {
        let (events, incoming) = async_channel::unbounded();
        let (wake, woken) = mpsc::channel();
        let (projects, nudged) = projects::Threads::new();
        let work = Work {
            root,
            live: Arc::default(),
            wake,
            events,
            pace,
            shell,
            projects,
        };
        let alive = Arc::new(());
        work.follow_projects(nudged, &Arc::downgrade(&alive));
        let watch = Watch {
            work: work.clone(),
            alive: Arc::downgrade(&alive),
            store: None,
            seen: Changes::default(),
            shown: Snapshot::default(),
            program_log: None,
        };
        thread::spawn(move || watch.run(&woken));
        let engine = Engine {
            work,
            _alive: alive,
        };
        (engine, incoming)
    }
}

impl Work {
    fn wake(&self, wake: Wake) {
        let _ = self.wake.send(wake);
    }

    fn tell(&self, text: String, bad: bool) {
        let _ = self.events.try_send(Event::Notice(Notice { text, bad }));
    }

    /// Runs `what` on a thread of its own.
    fn aside<T>(&self, what: impl FnOnce(&Self) -> T + Send + 'static) {
        let work = self.clone();
        thread::spawn(move || {
            what(&work);
        });
    }

    pub fn send(&self, intent: Intent) {
        match intent {
            Intent::ShowLog(run) => {
                locked(&self.live).log = run;
                self.wake(Wake::Show);
            }
            Intent::Stop(run) => {
                if let Some(begun) = locked(&self.live).running.get(&run) {
                    begun.stop.store(true, Ordering::Relaxed);
                }
                self.wake(Wake::Show);
            }
            Intent::StopBuild(release) => {
                let live = locked(&self.live);
                // It may have begun to run since, and the same press means that.
                let beginning = live.preparing.get(&release).filter(|b| b.build.is_some());
                let mut running = live.running.values();
                let running = running.find(|b| b.is_build && b.release == release);
                if let Some(stop) = beginning.map(|b| &b.stop).or(running.map(|b| &b.stop)) {
                    stop.store(true, Ordering::Relaxed);
                }
                drop(live);
                self.wake(Wake::Show);
            }
            Intent::StopDownload(release) => {
                let mut live = locked(&self.live);
                if let Some(download) = live.downloads.get(&release) {
                    download.stop.store(true, Ordering::Relaxed);
                    live.ahead.stopped.insert(release);
                }
                drop(live);
                self.wake(Wake::Show);
            }
            Intent::Measure => {
                let names: Vec<_> = {
                    let mut live = locked(&self.live);
                    live.measuring = true;
                    live.servers.keys().cloned().collect()
                };
                for name in names {
                    self.aside(move |work| work.measure(&name));
                }
            }
            Intent::Play {
                release,
                action,
                variant,
            } => self.play(release, action, variant),
            Intent::Download(release) => self.download(release),
            Intent::Build { release, again } => self.build(release, again),
            Intent::ChangePolicy(at, change) => self.change_policy(at, change),
            Intent::LookNow(name) => self.look_now(&name),
            Intent::Project(what) => self.project(what),
            Intent::AddServer(_)
            | Intent::ForgetServer(_)
            | Intent::RenameServer(..)
            | Intent::AddRepository(_)
            | Intent::ForgetRepository(_)
            | Intent::RenameRepository(..)
            | Intent::SetToken(..)
            | Intent::RemoveToken(_)
            | Intent::SetReports(..)
            | Intent::Prepare(..)
            | Intent::PrepareNewApps(..)
            | Intent::AllowBuilding(_)
            | Intent::ForbidBuilding(_) => self.change_sources(intent),
            other => self.aside(move |work| work.perform(other)),
        }
    }

    /// Whoever clicks quickly gets what they clicked last, so these go one after the other.
    fn change_sources(&self, intent: Intent) {
        {
            let mut live = locked(&self.live);
            if let Some(queue) = &mut live.changes {
                queue.push_back(intent);
                return;
            }
            live.changes = Some(VecDeque::from([intent]));
        }
        self.aside(|work| {
            loop {
                let next = {
                    let mut live = locked(&work.live);
                    let next = live.changes.as_mut().and_then(VecDeque::pop_front);
                    if next.is_none() {
                        live.changes = None;
                    }
                    next
                };
                let Some(intent) = next else { break };
                work.perform(intent);
            }
        });
    }

    /// Does one of the shorter things and waits for it.
    pub fn perform(&self, intent: Intent) {
        // Nothing else says that these didn't work: the switch just goes back.
        let is_setting = matches!(
            intent,
            Intent::SetReports(..)
                | Intent::SetToken(..)
                | Intent::RemoveToken(_)
                | Intent::Prepare(..)
                | Intent::PrepareNewApps(..)
                | Intent::AllowBuilding(_)
                | Intent::ForbidBuilding(_)
        );
        match self.try_perform(intent) {
            Ok(None) => {}
            Ok(Some(text)) => self.tell(text, false),
            Err(e) if is_setting => self.tell(format!("That wasn't saved. {}", words(&e)), true),
            Err(e) => self.tell(words(&e), true),
        }
        self.wake(Wake::Read);
    }

    fn try_perform(&self, intent: Intent) -> Result<Option<String>> {
        let store = Store::open(&self.root)?;
        match intent {
            Intent::Pin(Where::Here, release, pinned) => store.set_pinned(&release, pinned)?,
            Intent::Pin(Where::Server(name), release, pinned) => {
                let server = store.source(&name)?.server();
                server.set_pinned(&release.app, &release.release, pinned)?;
                self.measure(&name);
            }
            Intent::Remove(Where::Here, release) => {
                let _hold = self.hold();
                match model::server_of(&release).map(|name| store.added(name)) {
                    // What it offers is known, and each question counts for the hour.
                    Some(Ok(Added::GitHub(_))) => store.remove_files(&release)?,
                    source => {
                        store.remove(&release)?;
                        // It still offers it, or has removed it too. Offline it comes back with
                        // the next answer.
                        if let Some(source) = source {
                            let _ = sync::sync(&store, &source?);
                        }
                    }
                }
                return Ok(Some("Removed from this computer.".into()));
            }
            Intent::Remove(Where::Server(name), release) => {
                let server = store.source(&name)?.server();
                server.remove(&release.app, &release.release)?;
                self.measure(&name);
                return Ok(Some(format!("Removed from {name}.")));
            }
            Intent::Clean(at) => {
                let cleaned = match &at {
                    Where::Here => store.clean_by_policy(Timestamp::now(), false)?,
                    Where::Server(name) => {
                        let cleaned = store.source(name)?.server().clean(false)?;
                        self.measure(name);
                        cleaned
                    }
                };
                let freed = cleaned.total_before.saturating_sub(cleaned.total_after);
                let bytes = model::bytes(freed);
                return Ok(Some(match at {
                    Where::Here => format!("Freed {bytes}."),
                    Where::Server(name) => format!("Freed {bytes} on {name}."),
                }));
            }
            Intent::SaveNote(run, note) => {
                let record = store.set_note(&run, &note)?;
                if record.is_waiting() {
                    self.send_soon(&record.release.source, run, Effort::Waiting);
                }
            }
            Intent::Send(run) => {
                let record = store.run(run.as_str())?;
                self.send_soon(&record.release.source, run, Effort::Asked);
            }
            Intent::AddServer(linked) => {
                store.add_source(&linked)?;
                return Ok(Some(format!("Added {}.", linked.name)));
            }
            Intent::ForgetServer(name) => {
                let _hold = self.hold();
                store.remove_source(&name)?;
                return Ok(Some(format!("{name} is not trusted any more.")));
            }
            Intent::RenameServer(name, new) => {
                let _hold = self.hold();
                store.rename_source(&name, &new)?;
                return Ok(Some(self.renamed(&name, &new)));
            }
            Intent::AddRepository(linked) => {
                store.add_repository(&linked)?;
                return Ok(Some(format!("Added {}.", linked.name)));
            }
            Intent::ForgetRepository(name) => {
                let _hold = self.hold();
                store.remove_repository(&name)?;
                return Ok(Some(format!("{name} is not trusted any more.")));
            }
            Intent::RenameRepository(name, new) => {
                let _hold = self.hold();
                store.rename_repository(&name, &new)?;
                return Ok(Some(self.renamed(&name, &new)));
            }
            Intent::SetToken(linked, secret) => {
                store.set_token(&linked, secret.token())?;
                self.look_now(&linked.name);
            }
            Intent::RemoveToken(name) => {
                store.remove_token(&name)?;
                self.look_now(&name);
            }
            Intent::SetReports(name, reports) => {
                let change = SourceChange {
                    reports: Some(reports),
                    ..SourceChange::default()
                };
                store.change_source(&name, &change)?;
                self.send_waiting(&name, Effort::Waiting);
            }
            Intent::Prepare(name, app, what) => {
                let change = SourceChange {
                    apps: BTreeMap::from([(app, what)]),
                    ..SourceChange::default()
                };
                store.change_source(&name, &change)?;
            }
            Intent::PrepareNewApps(name, what) => {
                let change = SourceChange {
                    new_apps: Some(what),
                    ..SourceChange::default()
                };
                store.change_source(&name, &change)?;
            }
            Intent::AllowBuilding(question) => {
                store.allow_building(&question)?;
            }
            Intent::ForbidBuilding(name) => {
                store.forbid_building(&name)?;
            }
            Intent::ChangePolicy(Where::Here, change) => {
                self.save_policy(None, change)?;
            }
            Intent::ChangePolicy(Where::Server(name), change) => {
                let linked = store.source(&name)?;
                self.save_policy(Some(&linked), change)?;
            }
            Intent::Project(Do::KeepWords(at, words)) => self.keep_words(at, words),
            // `send` has done these.
            Intent::Play { .. }
            | Intent::Download(_)
            | Intent::StopDownload(_)
            | Intent::Build { .. }
            | Intent::StopBuild(_)
            | Intent::Stop(_)
            | Intent::Measure
            | Intent::LookNow(_)
            | Intent::Project(_)
            | Intent::ShowLog(_) => {}
        }
        Ok(None)
    }

    /// What this window knows of a source goes on under its new name.
    fn renamed(&self, name: &Id, new: &Id) -> String {
        let stopped = &mut locked(&self.live).ahead.stopped;
        let renamed = std::mem::take(stopped).into_iter().map(|mut release| {
            if release.source == *name {
                release.source = new.clone();
            }
            release
        });
        *stopped = renamed.collect();
        format!("{name} is called {new} now.")
    }

    // Apps

    fn play(&self, release: ReleaseRef, action: Id, variant: Option<Id>) {
        let stop = Flag::default();
        {
            let mut live = locked(&self.live);
            // A double click is one start.
            if live.is_busy(&release) {
                return;
            }
            live.problems.remove(&release);
            live.ahead.stopped.remove(&release);
            live.ahead.give_way();
            let beginning = Beginning {
                stop: stop.clone(),
                build: None,
            };
            live.preparing.insert(release.clone(), beginning);
        }
        self.wake(Wake::Show);
        self.aside(move |work| {
            let result = work.run_app(&release, action, variant, &stop);
            {
                let mut live = locked(&work.live);
                live.preparing.remove(&release);
                live.running.retain(|_, begun| begun.release != release);
                if let Err(e) = result {
                    let heading = "It didn't start";
                    let text = words(&e);
                    live.problems.insert(release, Problem { heading, text });
                }
            }
            work.wake(Wake::Read);
        });
    }

    fn run_app(&self, id: &ReleaseRef, action: Id, variant: Option<Id>, stop: &Flag) -> Result<()> {
        let store = Store::open(&self.root)?;
        let source = store.trusted(&id.source)?;
        // What the window showed may be old, so everything is checked again.
        let release = source.release(&id.app, &id.release)?;
        let target = Target::current();
        let request = run::Request {
            action: Some(action),
            variant,
            ..run::Request::default()
        };
        // Without a build for this platform it is what was built here, or nothing. It is never
        // built because somebody wants to start it.
        let running = match release.record().buildable(&target) {
            None => {
                let build = store.prepare(&source, &release, &target)?;
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                run::start(&store, build, request, None)
            }
            Some(_) => {
                let build = store.local_build(&source, &release, &target)?;
                let build = build.looking_in(self.search_path(stop));
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                run::start_local(&store, build, request, None)
            }
        };
        let running = match running {
            Ok(running) => running,
            Err(e) => {
                // That it couldn't be started is what its author needs to hear.
                self.send_waiting(&id.source, Effort::Waiting);
                return Err(e);
            }
        };
        self.watch_run(id, running, false, stop)?;
        Ok(())
    }

    /// Waits for a run to end. `is_build` if it doesn't start the app.
    fn watch_run(
        &self,
        id: &ReleaseRef,
        running: Running,
        is_build: bool,
        stop: &Flag,
    ) -> Result<Id> {
        let run = running.record().run.clone();
        {
            let mut live = locked(&self.live);
            live.preparing.remove(id);
            live.started.insert(run.clone());
            let begun = Begun {
                release: id.clone(),
                stop: stop.clone(),
                is_build,
            };
            live.running.insert(run.clone(), begun);
        }
        self.wake(Wake::Read);
        let ended = running.wait(stop)?;
        if ended.is_waiting() {
            // Before this counts as over, so that a window that closes waits for it.
            self.send_soon(&id.source, ended.run, Effort::Waiting);
        }
        Ok(run)
    }

    /// The `PATH` that this person has in a terminal. Takes five seconds at most.
    fn search_path(&self, stop: &Flag) -> SearchPath {
        SearchPath::from_shell(&self.shell, &|| !stop.load(Ordering::Relaxed))
    }

    // Building

    fn build(&self, release: ReleaseRef, again: bool) {
        let stop = Flag::default();
        {
            let mut live = locked(&self.live);
            if live.is_busy(&release) {
                return;
            }
            live.problems.remove(&release);
            live.ahead.give_way();
            let beginning = Beginning {
                stop: stop.clone(),
                build: Some(Step::Unpacking),
            };
            live.preparing.insert(release.clone(), beginning);
        }
        self.wake(Wake::Show);
        self.aside(move |work| {
            let result = work.make(&release, again, &stop);
            work.look_after(&release, &result);
            {
                let mut live = locked(&work.live);
                live.preparing.remove(&release);
                live.running.retain(|_, begun| begun.release != release);
                // Who stopped it needn't hear that it stopped.
                if let Err(e) = result
                    && !stop.load(Ordering::Relaxed)
                {
                    let heading = "It wasn't built";
                    let text = words(&e);
                    live.problems.insert(release, Problem { heading, text });
                }
            }
            work.wake(Wake::Read);
        });
    }

    /// The same steps as `rampe build`, with the permission asked for before anything is
    /// downloaded.
    fn make(&self, id: &ReleaseRef, again: bool, stop: &Flag) -> Result<()> {
        let store = Store::open(&self.root)?;
        let source = store.trusted(&id.source)?;
        let release = source.release(&id.app, &id.release)?;
        let target = Target::current();
        let go_on = || !stop.load(Ordering::Relaxed);
        if store.check_making(&source, &release, &target)? && !again {
            return Ok(());
        }
        self.fetch_source(&store, id, &release, stop)?;
        let says = release.record().buildable(&target);
        let path = says.and_then(|says| says.build.as_ref());
        let path = path.map(|_| self.search_path(stop));
        if !go_on() {
            return Ok(());
        }
        let making = store.start_making(&source, &release, &target, again, &go_on)?;
        // Another one has built it since.
        let Some(making) = making else {
            return Ok(());
        };
        if !go_on() {
            return making.discard(&store);
        }
        let making = match path {
            Some(path) => making.looking_in(path),
            None => making,
        };
        let running = match run::build(&store, making, false, run::Limits::default(), None) {
            Ok(running) => running,
            Err(e) => {
                // Whoever published it needs to hear that.
                self.send_waiting(&id.source, Effort::Waiting);
                return Err(e);
            }
        };
        // Nothing had to run.
        let Some(running) = running else {
            return Ok(());
        };
        let run = self.watch_run(id, running, true, stop)?;
        // Whether that made something isn't in how it ended. It can have been over already.
        if !go_on() && store.state(&release, &target) != store::State::BuiltHere {
            locked(&self.live).stopped.insert(run);
        }
        Ok(())
    }

    fn fetch_source(
        &self,
        store: &Store,
        id: &ReleaseRef,
        release: &Release,
        stop: &Flag,
    ) -> Result<()> {
        let payload = release.record().source();
        let Some(payload) = payload.filter(|p| !store.has_file(&p.sha256)) else {
            return Ok(());
        };
        let size = payload.size;
        let step = |step: Step| {
            if let Some(beginning) = locked(&self.live).preparing.get_mut(id) {
                beginning.build = Some(step);
            }
            self.wake(Wake::Show);
        };
        step(Step::Source { have: 0, size });
        self.warn_of_full_disk(
            store.space_for_bytes(size, &self.pace.care.margin)?,
            release,
        );
        let mut told: Option<Instant> = None;
        store.download_source(&store.online(&id.source)?, release, &mut |have| {
            if told.is_none_or(|at| at.elapsed() >= PROGRESS) {
                told = Some(Instant::now());
                step(Step::Source { have, size });
            }
            match stop.load(Ordering::Relaxed) {
                true => ControlFlow::Break(()),
                false => ControlFlow::Continue(()),
            }
        })?;
        step(Step::Unpacking);
        Ok(())
    }

    fn warn_of_full_disk(&self, space: Space, release: &Release) {
        if !space.is_enough() {
            let free = model::bytes(space.free);
            let title = &release.record().title;
            self.tell(
                format!("Only {free} are free on this computer. With “{title}” its disk gets full, or nearly."),
                true,
            );
        }
    }

    /// Stops everything this window started and waits until that is recorded.
    pub fn stop_all(&self) {
        let begin = Instant::now();
        {
            let ahead = &mut locked(&self.live).ahead;
            ahead.holds += 1;
            ahead.give_way();
        }
        for download in locked(&self.live).downloads.values() {
            download.stop.store(true, Ordering::Relaxed);
        }
        self.stop_projects();
        loop {
            {
                let live = locked(&self.live);
                let running = live
                    .running
                    .values()
                    .map(|begun| (&begun.stop, begun.is_build));
                let preparing = live.preparing.values();
                let preparing = preparing.map(|b| (&b.stop, b.build.is_some()));
                let all: Vec<_> = preparing.chain(running).collect();
                let longest = match all.iter().any(|(_, is_build)| *is_build) {
                    true => LAST_BUILDS,
                    false => LAST_RUNS,
                };
                if all.is_empty() || begin.elapsed() >= longest {
                    return;
                }
                all.iter()
                    .for_each(|(stop, _)| stop.store(true, Ordering::Relaxed));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    // Files

    fn download(&self, release: ReleaseRef) {
        let stop = Flag::default();
        {
            let mut live = locked(&self.live);
            if live.downloads.contains_key(&release) {
                return;
            }
            live.problems.remove(&release);
            live.ahead.stopped.remove(&release);
            // Also if it is the same one. This download takes over what is there.
            live.ahead.give_way();
            let download = Download {
                have: 0,
                size: 0,
                stop: stop.clone(),
            };
            live.downloads.insert(release.clone(), download);
        }
        self.wake(Wake::Show);
        self.aside(move |work| {
            let result = work.fetch(&release, &stop);
            work.look_after(&release, &result);
            {
                let mut live = locked(&work.live);
                live.downloads.remove(&release);
                // Who stopped it needn't hear that it stopped.
                if let Err(e) = result
                    && !stop.load(Ordering::Relaxed)
                {
                    let heading = "The download didn't finish";
                    let text = words(&e);
                    live.problems.insert(release, Problem { heading, text });
                }
            }
            work.wake(Wake::Read);
        });
    }

    fn fetch(&self, id: &ReleaseRef, stop: &Flag) -> Result<()> {
        let store = Store::open(&self.root)?;
        let release: Release = store.trusted(&id.source)?.release(&id.app, &id.release)?;
        let target = Target::current();
        let size = release.record().build(&target).map_or(0, |p| p.size);
        let space = store.space_for(&release, &target, &self.pace.care.margin)?;
        self.warn_of_full_disk(space, &release);
        let source = store.added(&id.source)?.online(&store);
        let mut told: Option<Instant> = None;
        store.download(&source, &release, &target, &mut |have| {
            if told.is_none_or(|at| at.elapsed() >= PROGRESS) {
                told = Some(Instant::now());
                if let Some(download) = locked(&self.live).downloads.get_mut(id) {
                    (download.have, download.size) = (have, size);
                }
                self.wake(Wake::Show);
            }
            match stop.load(Ordering::Relaxed) {
                true => ControlFlow::Break(()),
                false => ControlFlow::Continue(()),
            }
        })
    }

    // What nobody asks for

    /// Stops a preparation, waits until it has let go of its release, and keeps the next one from
    /// starting.
    fn hold(&self) -> Hold<'_> {
        {
            let mut live = locked(&self.live);
            live.ahead.holds += 1;
            live.ahead.give_way();
        }
        let hold = Hold(self);
        let deadline = Instant::now() + LET_GO;
        while locked(&self.live).ahead.busy && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        hold
    }

    /// Finds one release to prepare, downloads and unpacks it. Starts nothing.
    fn look_ahead(&self) {
        let found = Store::open(&self.root).and_then(|store| {
            let target = Target::current();
            let now = Timestamp::now();
            let ahead = store.look_ahead(&target, &self.pace.care, now, &|release| {
                let live = locked(&self.live);
                if live.ahead.stopped.contains(release) {
                    return true;
                }
                // Without its source it can only fail.
                !live.answers(&release.source) || live.ahead.rests(release)
            })?;
            Ok((store, target, now, ahead))
        });
        let (store, target, now, ahead) = match found {
            Ok(found) => found,
            // The list says what is wrong with the store.
            Err(_) => return self.looked_ahead(|_| {}),
        };
        let [no_room, disk_full] = [&ahead.no_room, &ahead.disk_full]
            .map(|releases| releases.iter().map(ReleaseRef::from).collect());
        let Some(release) = ahead.next else {
            return self.looked_ahead(|ahead| {
                let is_full = no_room != BTreeSet::new() || disk_full != BTreeSet::new();
                (ahead.no_room, ahead.disk_full) = (no_room, disk_full);
                // There may be room again without anything having changed here.
                let later = is_full.then_some(Instant::now() + NO_ROOM);
                let now = Instant::now();
                let rests = ahead.rests.values().map(|rest| rest.until);
                let next = rests.filter(|until| *until > now).chain(later).min();
                ahead.due = ahead.due.into_iter().chain(next).min();
            });
        };
        let id = ReleaseRef::from(&release);
        let size = release.record().build(&target).map_or(0, |p| p.size);
        let stop = Flag::default();
        {
            let mut live = locked(&self.live);
            (live.ahead.no_room, live.ahead.disk_full) = (no_room, disk_full);
            // Somebody may have wanted something while this looked.
            if live.is_wanted() {
                drop(live);
                return self.looked_ahead(|ahead| ahead.due = Some(Instant::now()));
            }
            let download = Download {
                have: 0,
                size,
                stop: stop.clone(),
            };
            live.ahead.now = Some((id.clone(), download));
        }
        self.wake(Wake::Show);
        let mut told = Instant::now();
        let result = store.prepare_ahead(&release, &target, &self.pace.care, now, &mut |have| {
            if told.elapsed() >= QUIET_PROGRESS {
                told = Instant::now();
                if let Some((_, download)) = &mut locked(&self.live).ahead.now {
                    download.have = have;
                }
                self.wake(Wake::Show);
            }
            match stop.load(Ordering::Relaxed) {
                true => ControlFlow::Break(()),
                false => ControlFlow::Continue(()),
            }
        });
        self.look_after(&id, &result);
        let pace = self.pace;
        self.looked_ahead(|ahead| {
            match &result {
                Ok(()) => ahead.succeeded(&id),
                Err(_) if stop.load(Ordering::Relaxed) => {}
                Err(e) => ahead.didnt_work(id, e, &pace),
            }
            ahead.due = Some(Instant::now() + pace.calm);
        });
    }

    fn looked_ahead(&self, end: impl FnOnce(&mut Ahead)) {
        {
            let ahead = &mut locked(&self.live).ahead;
            ahead.busy = false;
            ahead.now = None;
            end(ahead);
        }
        self.wake(Wake::Show);
    }

    /// `store` has to be the same each time: it knows how long to wait after an error.
    fn clean_if_due(&self, store: &Store) {
        let cleaned =
            store.clean_if_due(&self.pace.care.cleanup, Timestamp::now(), &mut |_| Ok(()));
        {
            let by_itself = &mut locked(&self.live).cleanup;
            by_itself.busy = false;
            by_itself.due = Some(Instant::now() + self.pace.look);
            match &cleaned {
                // Not its time, or it waits after an error.
                Ok(None) => return,
                Ok(Some(_)) => by_itself.problem = None,
                // The clock looks wrong. It is looked at again, and nothing is broken.
                Err(e) if e.kind == Kind::Busy => return,
                Err(e) => by_itself.problem = Some(words(e)),
            }
        }
        self.wake(Wake::Read);
    }

    // Cleanup policies

    fn change_policy(&self, at: Where, change: PolicyChange) {
        {
            let mut live = locked(&self.live);
            let server = match &at {
                Where::Here => None,
                Where::Server(name) => match live.servers.get(name) {
                    Some(server) => Some(server.linked.clone()),
                    None => {
                        let text = format!("That wasn't saved. {name} isn't here any more.");
                        return self.tell(text, true);
                    }
                },
            };
            let changing = live.policies.entry(at.clone()).or_default();
            if let (Some(old), Some(new)) = (&changing.server, &server)
                && !old.is_same_server(new)
            {
                changing.queue.clear();
            }
            changing.server = server;
            changing.queue.push_back(change);
            if std::mem::replace(&mut changing.busy, true) {
                return;
            }
            changing.result = None;
        }
        self.wake(Wake::Show);
        self.aside(move |work| {
            loop {
                let next = {
                    let mut live = locked(&work.live);
                    let changing = live.policies.entry(at.clone()).or_default();
                    let next = changing.queue.pop_front();
                    changing.busy = next.is_some();
                    next.map(|next| (changing.server.clone(), next))
                };
                let Some((server, change)) = next else { break };
                let result = work.save_policy(server.as_ref(), change);
                let result = result.map_err(|e| words(&e));
                let mut live = locked(&work.live);
                let changing = live.policies.entry(at.clone()).or_default();
                // One that worked doesn't hide that another one didn't.
                if !matches!(changing.result, Some(Err(_))) {
                    changing.result = Some(result);
                }
            }
            work.wake(Wake::Read);
        });
    }

    /// On this computer, or on a build server.
    fn save_policy(&self, linked: Option<&Linked>, change: PolicyChange) -> Result<()> {
        let store = Store::open(&self.root)?;
        let Some(linked) = linked else {
            store.change_settings(|old| Ok(change.applied_to(old)))?;
            return Ok(());
        };
        if !store.still_has(linked) {
            return Err(Error::not_found(format!(
                "{} was removed, or has another name now",
                linked.name
            )));
        }
        let server = linked.server();
        let result = server.usage().and_then(|mut usage| {
            // What is there now, not what this window saw some time ago.
            let wanted = change.applied_to(&usage.settings());
            let answer = server.set_policy(&PolicyRequest::from(&wanted))?;
            usage.policy = answer.settings.policy;
            usage.automatic = answer.settings.automatic;
            if let Some(server) = locked(&self.live).same_server(linked) {
                server.measure(Ok((usage, answer.planned)));
            }
            Ok(())
        });
        if result.is_err() {
            // It may not allow this any more.
            self.measure(&linked.name);
        }
        result
    }

    // Build servers

    /// Learns what a build server has, and survives every interruption. Ends when the server is
    /// `gone` from the store or has another name there, or the window from the screen.
    fn follow(&self, linked: Linked, gone: &Flag, alive: &Weak<()>) {
        let name = linked.name.clone();
        let mut follow = Follow::new(linked.clone());
        // When it is there again it may be a newer one that knows more.
        let mut away = true;
        loop {
            let store = Store::open(&self.root);
            let result = match &store {
                Ok(store) => follow.next(store),
                Err(e) => Err(e.clone()),
            };
            if gone.load(Ordering::Relaxed) || alive.strong_count() == 0 {
                return;
            }
            if store.is_ok_and(|store| !store.still_has(&linked)) {
                let mut live = locked(&self.live);
                // Whoever finds it in the store again starts to follow it again.
                if live.followed(&name, gone).is_some() {
                    live.servers.remove(&name);
                }
                drop(live);
                self.wake(Wake::Read);
                return;
            }
            let changed = {
                let mut live = locked(&self.live);
                let measuring = live.measuring;
                let Some(server) = live.followed(&name, gone) else {
                    return;
                };
                let answer = result.as_ref().map(|_| ()).map_err(words);
                let changed = server.answer.as_ref() != Some(&answer);
                if let Err(reason) = &answer
                    && (measuring || server.is_measured())
                {
                    server.measure(Err(reason.clone()));
                }
                server.answer = Some(answer);
                server.answered = follow.answered();
                changed
            };
            match result {
                Ok(synced) => {
                    let effort = match std::mem::take(&mut away) {
                        true => Effort::TooOldToo,
                        false => Effort::Waiting,
                    };
                    self.learned(&name, gone, synced, effort);
                }
                Err(_) => {
                    away = true;
                    if changed {
                        self.wake(Wake::Read);
                    }
                }
            }
        }
    }

    fn learned(&self, name: &Id, gone: &Flag, mut synced: Synced, effort: Effort) {
        let measured = {
            let mut live = locked(&self.live);
            let measuring = live.measuring;
            let Some(server) = live.followed(name, gone) else {
                return;
            };
            server.refused = std::mem::take(&mut synced.refused);
            measuring || server.is_measured()
        };
        self.wake(Wake::Read);
        self.tell_new(name, &synced);
        let name = name.clone();
        self.aside(move |work| {
            work.send_waiting(&name, effort);
            if measured {
                work.measure(&name);
            }
        });
    }

    fn tell_new(&self, name: &Id, synced: &Synced) {
        match &synced.new[..] {
            [] => {}
            [one] => self.tell(format!("New from {name}: “{}”", one.record().title), false),
            many => self.tell(format!("{} new releases from {name}", many.len()), false),
        }
    }

    // Repositories on GitHub

    /// The same as [`follow`](Work::follow) for a repository. It takes no reports and says nothing
    /// about what it keeps, so there is less to do.
    fn follow_repository(
        &self,
        linked: LinkedRepository,
        mut follow: Follow,
        gone: &Flag,
        alive: &Weak<()>,
    ) {
        let name = linked.name.clone();
        let is_over = || gone.load(Ordering::Relaxed) || alive.strong_count() == 0;
        while !is_over() {
            let Ok(store) = Store::open(&self.root) else {
                // The list says what is wrong with it.
                thread::sleep(LOOK);
                continue;
            };
            let result = follow.next(&store);
            if is_over() {
                return;
            }
            let is_here = store.still_has_added(&linked.clone().into());
            let changed = {
                let mut live = locked(&self.live);
                let Some(repository) = live.followed_repository(&name, gone) else {
                    return;
                };
                if !is_here {
                    // Whoever finds it in the store again starts to follow it again.
                    live.repositories.remove(&name);
                    drop(live);
                    return self.wake(Wake::Read);
                }
                let before = repository.standing.clone();
                repository.learn(result.as_ref());
                before != repository.standing
            };
            match result {
                Ok(synced) => {
                    self.wake(Wake::Read);
                    self.tell_new(&name, &synced);
                }
                Err(_) if changed => self.wake(Wake::Read),
                Err(_) => self.wake(Wake::Show),
            }
        }
    }

    fn look_now(&self, name: &Id) {
        if let Some(repository) = locked(&self.live).repositories.get_mut(name) {
            repository.look_now();
        }
        self.wake(Wake::Show);
    }

    /// If its files don't come because of the token, the source says so too, and not only an hour
    /// later.
    fn look_after<T>(&self, release: &ReleaseRef, result: &Result<T>) {
        if result.as_ref().is_err_and(|e| e.token_trouble().is_some()) {
            self.look_now(&release.source);
        }
    }

    // What build servers keep and get

    /// Asks a build server what it keeps.
    fn measure(&self, name: &Id) {
        let linked = match locked(&self.live).servers.get(name) {
            Some(server) => server.linked.clone(),
            None => return,
        };
        let measured = load::measure_server(&linked).map_err(|e| words(&e));
        if let Some(server) = locked(&self.live).same_server(&linked) {
            server.measure(measured);
        }
        self.wake(Wake::Show);
    }

    /// Sends something of a run without waiting for that, before anything else that waits.
    fn send_soon(&self, server: &Id, run: Id, effort: Effort) {
        self.put_into_outbox(server, |outbox| {
            // It may be on its way right now, and have changed since. Then it goes once more, and
            // that finds out whether there is something left to send.
            let known = outbox.queue.iter().position(|(queued, _)| *queued == run);
            let known = known.and_then(|at| outbox.queue.remove(at));
            let effort = known.map_or(effort, |(_, known)| known.max(effort));
            outbox.queue.push_front((run, effort));
        });
    }

    /// Sends what an earlier attempt or an earlier window left.
    fn send_waiting(&self, server: &Id, effort: Effort) {
        let runs = Store::open(&self.root).and_then(|store| store.runs_to_send(server, effort));
        let runs = runs.unwrap_or_default();
        if runs.is_empty() {
            return;
        }
        self.put_into_outbox(server, |outbox| {
            for run in runs {
                let known = outbox
                    .queue
                    .iter_mut()
                    .find(|(queued, _)| *queued == run.run);
                match known {
                    Some((_, known)) => *known = effort.max(*known),
                    None if outbox.now.as_ref() == Some(&run.run) => {}
                    None => outbox.queue.push_back((run.run, effort)),
                }
            }
        });
    }

    fn put_into_outbox(&self, server: &Id, put: impl FnOnce(&mut Outbox)) {
        let mut live = locked(&self.live);
        let idle = !live.outboxes.contains_key(server);
        put(live.outboxes.entry(server.clone()).or_default());
        drop(live);
        if idle {
            let server = server.clone();
            self.aside(move |work| work.empty_outbox(&server));
        }
    }

    /// Sends one after the other until nothing is left. There is one thread for each outbox.
    fn empty_outbox(&self, server: &Id) {
        loop {
            let (run, effort) = {
                let mut live = locked(&self.live);
                let next = live.outboxes.get_mut(server).and_then(|outbox| {
                    let next = outbox.queue.pop_front();
                    outbox.now = next.as_ref().map(|(run, _)| run.clone());
                    next
                });
                let Some(next) = next else {
                    live.outboxes.remove(server);
                    break;
                };
                next
            };
            self.wake(Wake::Show);
            let sent = Store::open(&self.root).and_then(|store| store.send_run(&run, effort));
            let reached = match sent {
                Ok(attempt) => attempt.reached,
                Err(e) => {
                    self.tell(words(&e), true);
                    e.kind != Kind::Unreachable
                }
            };
            if !reached && let Some(outbox) = locked(&self.live).outboxes.get_mut(server) {
                // The others would find nobody there either. They stay unsent, and go when the
                // server is back. Who asked for one wants to see what comes of it.
                outbox.queue.retain(|(_, effort)| *effort == Effort::Asked);
            }
            self.wake(Wake::Read);
        }
        self.wake(Wake::Read);
    }

    /// Whether [`finish`](Work::finish) has to wait for something that is being sent.
    pub fn is_sending(&self) -> bool {
        let live = locked(&self.live);
        !live.outboxes.is_empty()
            || live.changes.is_some()
            || live.policies.values().any(|changing| changing.busy)
            || live.projects.is_changing()
    }

    /// Before the window closes, after [`stop_all`](Work::stop_all): gives the last reports and
    /// notes some time to go.
    pub fn finish(&self) {
        let deadline = Instant::now() + LAST_REPORTS;
        while self.is_sending() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
    }
}

struct Watch {
    work: Work,
    alive: Weak<()>,
    store: Option<Store>,
    seen: Changes,
    /// As read from the store, without what `Live` adds.
    shown: Snapshot,
    /// What the program of a branch has printed, if somebody is looking at that.
    program_log: Option<(At, String)>,
}

impl Watch {
    fn run(mut self, woken: &mpsc::Receiver<Wake>) {
        let mut read = true;
        let mut sent = Instant::now();
        while self.alive.strong_count() > 0 {
            self.look(read);
            if sent.elapsed() >= AGAIN {
                sent = Instant::now();
                self.send_again();
            }
            self.by_itself();
            read = false;
            let mut next = woken.recv_timeout(LOOK).ok();
            let mut show = false;
            while let Some(wake) = next {
                match wake {
                    Wake::Read => read = true,
                    Wake::Show => show = true,
                }
                next = woken.try_recv().ok();
            }
            if show && !read {
                self.show();
            }
        }
        let live = locked(&self.work.live);
        for server in live.servers.values() {
            server.gone.store(true, Ordering::Relaxed);
        }
        for repository in live.repositories.values() {
            repository.end();
        }
    }

    fn look(&mut self, read: bool) {
        if self.program_log != self.work.program_log() {
            self.show();
        }
        let root = &self.work.root;
        if !Store::exists(root) {
            self.store = None;
            // Creating one is up to whoever puts something into it.
            if !is_empty(root) {
                let reason = "It is not empty and not a Rampe store.".to_owned();
                return self.closed(Err(reason));
            }
            return self.closed(Ok(()));
        }
        if self.store.is_none() {
            match Store::open(root) {
                Ok(store) => self.store = Some(store),
                Err(e) => return self.closed(Err(words(&e))),
            }
            self.seen = Changes::default();
        }
        let Some(store) = &self.store else { return };
        // Taken before reading, so a change in the meantime is noticed the next time.
        let changes = match store.changes() {
            Ok(changes) => changes,
            Err(e) => return self.closed(Err(words(&e))),
        };
        if read || changes != self.seen || self.lost_a_run(store) {
            self.seen = changes;
            self.read();
        } else if self
            .log()
            .is_some_and(|log| Some(&log) != self.shown.log.as_ref())
            || self.has_heard()
        {
            self.show();
        }
    }

    /// Whether a repository has answered since the window heard of it. Most answers say that
    /// nothing is new, and nobody else tells of those.
    fn has_heard(&self) -> bool {
        let live = locked(&self.work.live);
        let mut repositories = live.repositories.iter();
        repositories.any(|(name, followed)| {
            let shown = self.shown.repository(name);
            shown.is_some_and(|shown| shown.answered != followed.handle.answered())
        })
    }

    /// Starts what is due without anybody asking. Quietly: neither says anything.
    fn by_itself(&self) {
        let Some(store) = &self.store else { return };
        let is_due = |due: Option<Instant>| due.is_none_or(|due| due <= Instant::now());
        let playing = self.shown.all_runs().iter().any(|run| run.is_running());
        let mut live = locked(&self.work.live);
        if !live.cleanup.busy && is_due(live.cleanup.due) {
            live.cleanup.busy = true;
            let store = store.clone();
            self.work.aside(move |work| work.clean_if_due(&store));
        }
        if playing || live.is_wanted() {
            // Also for something that another program started.
            live.ahead.give_way();
        } else if !live.ahead.busy && live.ahead.due.is_some() && is_due(live.ahead.due) {
            live.ahead.busy = true;
            live.ahead.due = None;
            self.work.aside(|work| work.look_ahead());
        }
        // Somebody may have changed their mind.
        if let Some((release, _)) = &live.ahead.now
            && live.preparing_of(release) == Some(Preparation::Nothing)
        {
            live.ahead.give_way();
        }
    }

    /// Something can fail to go although its server answers, for example because that was busy.
    fn send_again(&self) {
        let runs = self.shown.all_runs().iter().filter(|r| r.is_unsent());
        let unsent: BTreeSet<&Id> = runs.map(|r| &r.release.source).collect();
        let live = locked(&self.work.live);
        for (name, server) in &live.servers {
            if server.answer == Some(Ok(())) && unsent.contains(name) {
                let name = name.clone();
                self.work
                    .aside(move |work| work.send_waiting(&name, Effort::Waiting));
            }
        }
    }

    /// Says once that there is no usable store.
    fn closed(&mut self, reason: std::result::Result<(), String>) {
        let root = self.work.root.clone();
        let library = match reason {
            Ok(()) => Library::Missing(root),
            Err(reason) => Library::Broken {
                store: root,
                reason,
            },
        };
        let same = match (&library, &self.shown.library) {
            (Library::Missing(_), Library::Missing(_)) => true,
            (Library::Broken { reason: a, .. }, Library::Broken { reason: b, .. }) => a == b,
            _ => false,
        };
        self.seen = Changes::default();
        if !same {
            self.follow(Vec::new());
            self.follow_repositories(Vec::new());
            self.shown = Snapshot {
                library,
                ..Snapshot::default()
            };
            self.show();
        }
    }

    /// Whether a run is over without anything being written, because its launcher is gone.
    fn lost_a_run(&self, store: &Store) -> bool {
        let running = self.shown.all_runs().iter().filter(|r| r.is_running());
        running
            .filter_map(|r| store.run(r.id.as_str()).ok())
            .any(|r| r.outcome != run::Outcome::Running)
    }

    /// Follows exactly these build servers from now on.
    fn follow(&self, linked: Vec<Linked>) {
        let mut live = locked(&self.work.live);
        live.servers.retain(|_, server| {
            let same = linked.iter().find(|new| new.is_same_server(&server.linked));
            server.gone.store(same.is_none(), Ordering::Relaxed);
            // How it is used can change without asking it everything again.
            same.map(|new| server.linked = new.clone()).is_some()
        });
        live.policies.retain(|_, changing| {
            let server = changing.server.as_ref();
            let is_known = |old: &Linked| linked.iter().any(|new| new.is_same_server(old));
            changing.busy || server.is_none_or(is_known)
        });
        for linked in linked {
            if live.servers.contains_key(&linked.name) {
                continue;
            }
            let gone = Flag::default();
            let server = Followed {
                linked: linked.clone(),
                gone: gone.clone(),
                answer: None,
                answered: None,
                refused: Vec::new(),
                measured: None,
                unmeasured: None,
            };
            live.servers.insert(linked.name.clone(), server);
            let alive = self.alive.clone();
            self.work
                .aside(move |work| work.follow(linked, &gone, &alive));
        }
    }

    /// The same for repositories.
    fn follow_repositories(&self, linked: Vec<LinkedRepository>) {
        let mut live = locked(&self.work.live);
        live.repositories.retain(|_, followed| {
            let mut all = linked.iter();
            let same = all.find(|new| new.is_same_repository(&followed.linked));
            match same {
                // How it is used can change without asking it again.
                Some(new) => followed.linked = new.clone(),
                None => followed.end(),
            }
            same.is_some()
        });
        for linked in linked {
            if live.repositories.contains_key(&linked.name) {
                continue;
            }
            let follow = Follow::at_pace(linked.clone(), self.work.pace.github);
            let gone = Flag::default();
            let followed = FollowedRepository {
                linked: linked.clone(),
                gone: gone.clone(),
                handle: follow.handle().unwrap_or_default(),
                standing: Standing::Asking,
                looking: false,
                refused: Vec::new(),
            };
            live.repositories.insert(linked.name.clone(), followed);
            let alive = self.alive.clone();
            self.work
                .aside(move |work| work.follow_repository(linked, follow, &gone, &alive));
        }
    }

    fn read(&mut self) {
        let Some(store) = &self.store else { return };
        let sources = store.sources().and_then(|s| Ok((s, store.repositories()?)));
        let (linked, known) = match sources {
            Ok(sources) => sources,
            Err(e) => return self.closed(Err(words(&e))),
        };
        let counting = known.iter().filter(|known| known.problem.is_none());
        self.follow_repositories(counting.filter_map(|known| known.linked.clone()).collect());
        self.follow(linked);
        // Whatever changed, there may be something to prepare now. Not at once: more may come, and
        // whoever just ended a game or a download may want something else.
        locked(&self.work.live).ahead.due = Some(Instant::now() + self.work.pace.calm);
        // Before the releases: when a source is said to have answered, what it has is there too.
        let (servers, standings, refused) = {
            let live = locked(&self.work.live);
            let servers = live.servers.values().map(|server| Server {
                name: server.linked.name.clone(),
                url: server.linked.url.to_string(),
                keys: server.linked.keys.iter().map(|key| key.id()).collect(),
                answer: server.answer.clone(),
                answered: server.answered,
                reports: server.linked.reports,
                preparing: server.linked.preparing.clone(),
            });
            let servers: Vec<_> = servers.collect();
            let repositories = live.repositories.iter();
            let standings = repositories.map(|(name, r)| (name.clone(), r.standing.clone()));
            let refused = live.servers.values().map(|s| &s.refused);
            let refused = refused.chain(live.repositories.values().map(|r| &r.refused));
            let standings: BTreeMap<_, _> = standings.collect();
            (servers, standings, refused.flatten().cloned().collect())
        };
        let repositories = known.into_iter().map(|known| {
            let taken = servers.iter().any(|server| server.name == known.name);
            let standing = standings.get(&known.name).cloned();
            load::repository(store, known, standing, taken)
        });
        let repositories = repositories.collect();
        let releases = match load::releases(store, refused) {
            Ok(releases) => releases,
            Err(e) => return self.closed(Err(words(&e))),
        };
        let sources = match load::sources(store, &releases) {
            Ok(sources) => sources,
            Err(e) => return self.closed(Err(words(&e))),
        };
        // Somebody has allowed it, here or with the command. What was refused before that has
        // nothing to do with now.
        let was = |name: &Id| self.shown.source(name).is_some_and(|s| s.building);
        let new = sources.iter().filter(|s| s.building && !was(&s.name));
        let new: BTreeSet<_> = new.map(|s| &s.name).collect();
        if !new.is_empty() {
            let mut live = locked(&self.work.live);
            live.problems
                .retain(|release, _| !new.contains(&release.source));
        }
        self.shown.servers = servers;
        self.shown.repositories = repositories;
        self.shown.sources = sources;
        self.shown.runs = load::runs(store, &releases).map_err(|e| words(&e));
        self.shown.library = Library::Open(releases);
        // One that names a branch can be new, and its page waits for what the projects know of it.
        self.work.look_again();
        if self.shown.storage.is_empty() {
            self.shown.storage.push(Place {
                at: Where::Here,
                name: "This computer".into(),
                location: store.root().display().to_string(),
                kept: None,
                outdated: None,
                saving: None,
                problem: None,
            });
        }
        // Measuring a large store takes a while, so the rest is shown first.
        self.show();
        let Some(store) = &self.store else { return };
        let kept = load::measure(store, Timestamp::now()).map(|(usage, cleaned)| {
            load::kept(&Where::Here, &usage, &cleaned, self.shown.releases())
        });
        self.shown.storage[0].kept = Some(kept.map_err(|e| words(&e)));
        self.show();
    }

    fn log(&self) -> Option<(Id, String)> {
        let run = locked(&self.work.live).log.clone()?;
        let log = self.store.as_ref()?.log_end(&run, LOG_LINES).ok()?;
        Some((run, model::plain(&log)))
    }

    fn show(&mut self) {
        self.shown.log = self.log();
        self.program_log = self.work.program_log();
        let live = locked(&self.work.live);
        for shown in &mut self.shown.repositories {
            let followed = live.repositories.get(&shown.name);
            shown.answered = followed.and_then(|followed| followed.handle.answered());
            shown.looking = followed.is_some_and(|followed| followed.looking);
        }
        let mut snapshot = self.shown.clone();
        add_live(&mut snapshot, &live);
        snapshot.projects = live.projects.shown();
        snapshot.projects.name_branches(self.shown.releases());
        snapshot.projects.log = self.program_log.clone();
        drop(live);
        let event = Event::Changed(Box::new(snapshot));
        let _ = self.work.events.try_send(event);
    }
}

/// Whether there is nothing at `path`, or an empty directory.
fn is_empty(path: &Path) -> bool {
    match path.read_dir() {
        Ok(mut entries) => entries.next().is_none(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

fn add_live(snapshot: &mut Snapshot, live: &Live) {
    // Whether it is a build, and whether that is asked to stop.
    let mut running: BTreeMap<ReleaseRef, (bool, bool)> = BTreeMap::new();
    for begun in live.running.values() {
        // Its run may not have been read yet.
        let stopping = begun.stop.load(Ordering::Relaxed);
        running.insert(begun.release.clone(), (begun.is_build, stopping));
    }
    if let Ok(runs) = &mut snapshot.runs {
        for run in runs {
            run.here = live.started.contains(&run.id);
            let stop = live.running.get(&run.id);
            run.stopping = stop.is_some_and(|begun| begun.stop.load(Ordering::Relaxed));
            run.stopped = live.stopped.contains(&run.id);
            let outbox = live.outboxes.get(&run.release.source);
            if outbox.is_some_and(|outbox| outbox.now.as_ref() == Some(&run.id)) {
                match run.sending {
                    // Once the report is there, only the note can be on its way. Without one, the
                    // outbox just hasn't noticed yet that nothing is left.
                    Some(Sending::Sent) => {
                        run.note_sending = run.note_sending.take().map(|_| Sending::Now);
                    }
                    _ => run.sending = Some(Sending::Now),
                }
            }
            if run.is_running() {
                running
                    .entry(run.release.clone())
                    .or_insert((run.is_build(), run.stopping));
            }
        }
    }
    let saving = |at: &Where| live.policies.get(at).and_then(Changing::state);
    if let Some(here) = snapshot.storage.first_mut() {
        here.saving = saving(&here.at);
        here.problem = live.cleanup.problem.clone();
    }
    let releases = match &snapshot.library {
        Library::Open(releases) => &releases[..],
        _ => &[],
    };
    for server in &mut snapshot.servers {
        let Some(followed) = live.servers.get(&server.name) else {
            continue;
        };
        server.answered = followed.answered;
        let at = Where::Server(server.name.clone());
        let (kept, outdated) = match (&followed.measured, &followed.unmeasured) {
            (Some((usage, cleaned)), outdated) => {
                let kept = load::kept(&at, usage, cleaned, releases);
                (Some(Ok(kept)), outdated.clone())
            }
            (None, reason) => (reason.clone().map(Err), None),
        };
        snapshot.storage.push(Place {
            saving: saving(&at),
            at,
            name: server.name.to_string(),
            location: server.url.clone(),
            kept,
            outdated,
            problem: None,
        });
    }
    if let Library::Open(releases) = &mut snapshot.library {
        for release in releases {
            let beginning = live.preparing.get(&release.id);
            release.activity = match (beginning, running.get(&release.id)) {
                (Some(Beginning { stop, build }), _) => Some(match build {
                    Some(step) => Activity::Building {
                        step: *step,
                        stopping: stop.load(Ordering::Relaxed),
                    },
                    None => Activity::Preparing,
                }),
                (None, Some((true, stopping))) => Some(Activity::Building {
                    step: Step::Running,
                    stopping: *stopping,
                }),
                (None, Some((false, _))) => Some(Activity::Running),
                (None, None) => None,
            };
            release.problem = live.problems.get(&release.id).cloned();
            add_ahead(release, live);
            if let Some(download) = live.downloads.get(&release.id) {
                release.state = State::Downloading {
                    have: download.have,
                    size: download.size,
                    stopping: download.stop.load(Ordering::Relaxed),
                };
            }
        }
    }
}

fn add_ahead(release: &mut model::Release, live: &Live) {
    if matches!(
        live.preparing_of(&release.id),
        None | Some(Preparation::Nothing)
    ) {
        return;
    }
    let ahead = &live.ahead;
    release.ahead = match &ahead.now {
        // Also while it is unpacked. Then it could be started already.
        Some((id, download)) if *id == release.id => Some(model::Ahead::Now {
            have: download.have,
            size: download.size,
        }),
        _ if release.state != State::Available => return,
        _ if ahead.stopped.contains(&release.id) => Some(model::Ahead::Stopped),
        _ if ahead.no_room.contains(&release.id) => Some(model::Ahead::NoRoom),
        _ if ahead.disk_full.contains(&release.id) => Some(model::Ahead::DiskFull),
        _ => {
            let failed = ahead.failed.get(&release.id).cloned();
            failed.map(model::Ahead::Failed)
        }
    };
}

#[cfg(test)]
mod tests {
    use rampe_core::run::Outcome;

    use super::*;

    /// The report has arrived, and the outbox is about to find out that this was all.
    #[test]
    fn nobody_hears_of_a_note_that_doesnt_exist() {
        let id = |text: &str| text.parse::<Id>().unwrap();
        let shown = |sending, note_sending| {
            let run = model::Run {
                id: id("run"),
                release: ReleaseRef {
                    source: id("lab"),
                    app: id("court"),
                    release: id("r1"),
                },
                app: String::new(),
                title: String::new(),
                action: String::new(),
                variant: None,
                made_here: None,
                note: String::new(),
                started: Timestamp::now(),
                ended: None,
                outcome: Outcome::Exited { code: 0 },
                files: Vec::new(),
                files_dropped: 0,
                folder: PathBuf::new(),
                here: true,
                stopping: false,
                stopped: false,
                sending,
                note_sending,
                reports: true,
                note_arrived: None,
                from: None,
            };
            let mut snapshot = Snapshot {
                runs: Ok(vec![run]),
                ..Snapshot::default()
            };
            let mut live = Live::default();
            live.outboxes.entry(id("lab")).or_default().now = Some(id("run"));
            add_live(&mut snapshot, &live);
            let run = snapshot.all_runs()[0].clone();
            (run.sending, run.note_sending)
        };
        let (unsent, sent, now) = (Sending::Unsent, Sending::Sent, Sending::Now);
        assert_eq!(shown(Some(sent.clone()), None), (Some(sent.clone()), None));
        assert_eq!(
            shown(Some(sent.clone()), Some(unsent.clone())),
            (Some(sent), Some(now.clone()))
        );
        assert_eq!(shown(Some(unsent), None), (Some(now), None));
    }
}
