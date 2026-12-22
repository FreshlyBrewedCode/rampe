//! Does what the window asks for, on threads of its own, and tells it what the store looks like
//! now. The window never waits for any of it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use async_channel::Receiver;
use jiff::Timestamp;
use rampe_core::changes::Changes;
use rampe_core::cleanup::Policy;
use rampe_core::model::{Id, Target};
use rampe_core::store::{ReleaseRef, Store};
use rampe_core::{Error, Result, run};

use crate::load;
use crate::model::{self, Activity, Intent, Library, Notice, Snapshot};

/// How often to look for changes that another process made.
const LOOK: Duration = Duration::from_secs(1);

/// Lines of a log in the window.
const LOG_LINES: usize = 200;

pub enum Event {
    Changed(Box<Snapshot>),
    Notice(Notice),
}

#[derive(Clone)]
pub struct Engine {
    root: PathBuf,
    live: Arc<Mutex<Live>>,
    wake: mpsc::Sender<Wake>,
    events: async_channel::Sender<Event>,
}

/// What is going on in this process and isn't in the store.
#[derive(Default)]
struct Live {
    /// Releases that are being started. Setting the flag gives up.
    preparing: BTreeMap<ReleaseRef, Arc<AtomicBool>>,
    /// Apps this window started. Setting the flag stops them.
    running: BTreeMap<Id, (ReleaseRef, Arc<AtomicBool>)>,
    /// All runs this window started, also those that have ended.
    started: BTreeSet<Id>,
    problems: BTreeMap<ReleaseRef, String>,
    log: Option<Id>,
}

enum Wake {
    /// The store changed.
    Read,
    /// Only `Live` changed.
    Show,
}

fn locked(live: &Mutex<Live>) -> MutexGuard<'_, Live> {
    live.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Engine {
    /// Starts watching the store in `root`, which doesn't have to exist.
    pub fn start(root: PathBuf) -> (Self, Receiver<Event>) {
        let (events, incoming) = async_channel::unbounded();
        let (wake, woken) = mpsc::channel();
        let live = Arc::<Mutex<Live>>::default();
        let watch = Watch {
            root: root.clone(),
            live: live.clone(),
            events: events.clone(),
            store: None,
            seen: Changes::default(),
            shown: Snapshot::default(),
        };
        // Ends with the last engine, which holds the other end of the channel.
        thread::spawn(move || watch.run(&woken));
        let engine = Engine {
            root,
            live,
            wake,
            events,
        };
        (engine, incoming)
    }

    pub fn send(&self, intent: Intent) {
        match intent {
            Intent::ShowLog(run) => {
                locked(&self.live).log = run;
                self.wake(Wake::Show);
            }
            Intent::Stop(run) => {
                if let Some((_, stop)) = locked(&self.live).running.get(&run) {
                    stop.store(true, Ordering::Relaxed);
                }
                self.wake(Wake::Show);
            }
            Intent::Play {
                release,
                action,
                variant,
            } => self.play(release, action, variant),
            other => {
                let engine = self.clone();
                thread::spawn(move || engine.perform(other));
            }
        }
    }

    /// Does one of the shorter things and waits for it.
    pub fn perform(&self, intent: Intent) {
        let notice = match self.try_perform(intent) {
            Ok(None) => None,
            Ok(Some(text)) => Some(Notice { text, bad: false }),
            Err(e) => Some(Notice {
                text: model::sentence(&e.message),
                bad: true,
            }),
        };
        if let Some(notice) = notice {
            let _ = self.events.try_send(Event::Notice(notice));
        }
        self.wake(Wake::Read);
    }

    fn try_perform(&self, intent: Intent) -> Result<Option<String>> {
        let store = Store::open(&self.root)?;
        match intent {
            Intent::Pin(release, pinned) => store.set_pinned(&release, pinned)?,
            Intent::Remove(release) => {
                store.remove(&release)?;
                return Ok(Some("Removed from this computer.".into()));
            }
            Intent::Clean => {
                let policy = Policy::read(&store)?;
                let cleaned = store.clean(&policy, Timestamp::now(), false)?;
                let freed = cleaned.total_before - cleaned.total_after;
                return Ok(Some(format!("Freed {}.", model::bytes(freed))));
            }
            Intent::SaveNote(run, note) => drop(store.set_note(&run, &note)?),
            Intent::Download(_) | Intent::Send(_) => {
                return Err(Error::unavailable(
                    "this version of Rampe can't talk to a build server yet",
                ));
            }
            Intent::Play { .. } | Intent::Stop(_) | Intent::ShowLog(_) => {}
        }
        Ok(None)
    }

    fn play(&self, release: ReleaseRef, action: Id, variant: Option<Id>) {
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut live = locked(&self.live);
            let busy = live.preparing.contains_key(&release)
                || live.running.values().any(|(r, _)| *r == release);
            // A double click is one start.
            if busy {
                return;
            }
            live.problems.remove(&release);
            live.preparing.insert(release.clone(), stop.clone());
        }
        self.wake(Wake::Show);
        let engine = self.clone();
        thread::spawn(move || {
            let result = engine.run_app(&release, action, variant, &stop);
            {
                let mut live = locked(&engine.live);
                live.preparing.remove(&release);
                live.running.retain(|_, (r, _)| *r != release);
                if let Err(e) = result {
                    live.problems.insert(release, model::sentence(&e.message));
                }
            }
            engine.wake(Wake::Read);
        });
    }

    fn run_app(
        &self,
        id: &ReleaseRef,
        action: Id,
        variant: Option<Id>,
        stop: &Arc<AtomicBool>,
    ) -> Result<()> {
        let store = Store::open(&self.root)?;
        let source = load::source(&store, &id.source)?;
        // What the window showed may be old, so everything is checked again.
        let release = source.release(&id.app, &id.release)?;
        let build = store.prepare(&source, &release, &Target::current())?;
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let request = run::Request {
            action: Some(action),
            variant,
            ..run::Request::default()
        };
        let running = run::start(&store, build, request, None)?;
        let run = running.record().run.clone();
        {
            let mut live = locked(&self.live);
            live.preparing.remove(id);
            live.started.insert(run.clone());
            live.running.insert(run, (id.clone(), stop.clone()));
        }
        self.wake(Wake::Read);
        running.wait(stop)?;
        Ok(())
    }

    /// Stops everything this window started and waits until that is recorded.
    pub fn stop_all(&self) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            {
                let live = locked(&self.live);
                let running = live.running.values().map(|(_, stop)| stop);
                let flags: Vec<_> = live.preparing.values().chain(running).collect();
                if flags.is_empty() {
                    return;
                }
                flags.iter().for_each(|f| f.store(true, Ordering::Relaxed));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn wake(&self, wake: Wake) {
        let _ = self.wake.send(wake);
    }
}

struct Watch {
    root: PathBuf,
    live: Arc<Mutex<Live>>,
    events: async_channel::Sender<Event>,
    store: Option<Store>,
    seen: Changes,
    /// As read from the store, without what `Live` adds.
    shown: Snapshot,
}

impl Watch {
    fn run(mut self, woken: &mpsc::Receiver<Wake>) {
        let mut read = true;
        loop {
            self.look(read);
            read = false;
            let mut next = woken.recv_timeout(LOOK);
            loop {
                match next {
                    Ok(Wake::Read) => read = true,
                    Ok(Wake::Show) => self.show(),
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
                next = woken.try_recv().map_err(|e| match e {
                    mpsc::TryRecvError::Empty => mpsc::RecvTimeoutError::Timeout,
                    mpsc::TryRecvError::Disconnected => mpsc::RecvTimeoutError::Disconnected,
                });
            }
        }
    }

    fn look(&mut self, read: bool) {
        if !Store::exists(&self.root) {
            self.store = None;
            // Creating one is up to whoever puts something into it.
            if !is_empty(&self.root) {
                let reason = "It is not empty and not a Rampe store.".to_owned();
                return self.closed(Err(reason));
            }
            return self.closed(Ok(()));
        }
        if self.store.is_none() {
            match Store::open(&self.root) {
                Ok(store) => self.store = Some(store),
                Err(e) => return self.closed(Err(model::sentence(&e.message))),
            }
            self.seen = Changes::default();
        }
        let Some(store) = &self.store else { return };
        // Taken before reading, so a change in the meantime is noticed the next time.
        let changes = match store.changes() {
            Ok(changes) => changes,
            Err(e) => return self.closed(Err(model::sentence(&e.message))),
        };
        if read || changes != self.seen || self.lost_a_run(store) {
            self.seen = changes;
            self.read();
        } else if self
            .log()
            .is_some_and(|log| Some(&log) != self.shown.log.as_ref())
        {
            self.show();
        }
    }

    /// Says once that there is no usable store.
    fn closed(&mut self, reason: std::result::Result<(), String>) {
        let library = match reason {
            Ok(()) => Library::Missing(self.root.clone()),
            Err(reason) => Library::Broken {
                store: self.root.clone(),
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

    fn read(&mut self) {
        let Some(store) = &self.store else { return };
        let words = |e: Error| model::sentence(&e.message);
        match load::releases(store) {
            Ok(releases) => {
                self.shown.runs = load::runs(store, &releases).map_err(words);
                self.shown.library = Library::Open(releases);
            }
            Err(e) => {
                self.shown.library = Library::Broken {
                    store: self.root.clone(),
                    reason: words(e),
                }
            }
        }
        // Measuring a large store takes a while, so the rest is shown first.
        self.show();
        let Some(store) = &self.store else { return };
        let places = load::storage(store, self.shown.releases(), Timestamp::now());
        self.shown.storage = Some(places.map_err(words));
        self.show();
    }

    fn log(&self) -> Option<(Id, String)> {
        let run = locked(&self.live).log.clone()?;
        let log = self.store.as_ref()?.log_end(&run, LOG_LINES).ok()?;
        Some((run, model::plain(&log)))
    }

    fn show(&mut self) {
        self.shown.log = self.log();
        let mut snapshot = self.shown.clone();
        add_live(&mut snapshot, &locked(&self.live));
        let _ = self.events.try_send(Event::Changed(Box::new(snapshot)));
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
    let mut running = BTreeSet::new();
    if let Ok(runs) = &mut snapshot.runs {
        for run in runs {
            run.here = live.started.contains(&run.id);
            let stop = live.running.get(&run.id);
            run.stopping = stop.is_some_and(|(_, stop)| stop.load(Ordering::Relaxed));
            if run.is_running() {
                running.insert(run.release.clone());
            }
        }
    }
    if let Library::Open(releases) = &mut snapshot.library {
        for release in releases {
            release.activity = if live.preparing.contains_key(&release.id) {
                Some(Activity::Preparing)
            } else if running.contains(&release.id) {
                Some(Activity::Running)
            } else {
                None
            };
            release.problem = live.problems.get(&release.id).cloned();
        }
    }
}
