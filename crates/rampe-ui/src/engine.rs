//! Does what the window asks for, on threads of its own, and tells it what the store and the
//! build servers look like now. The window never waits for any of it.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use async_channel::Receiver;
use jiff::Timestamp;
use rampe_core::changes::Changes;
use rampe_core::cleanup::{Cleaned, Policy, Usage};
use rampe_core::linked::Linked;
use rampe_core::model::{Id, Target};
use rampe_core::release::Release;
use rampe_core::source::Refused;
use rampe_core::store::{ReleaseRef, Store};
use rampe_core::sync::{self, Follow, Synced};
use rampe_core::{Error, Result, run};

use crate::load;
use crate::model::{
    self, Activity, Intent, Library, Notice, Place, Problem, Sending, Server, Snapshot, State,
    Where,
};

/// How often to look for changes that another process made.
const LOOK: Duration = Duration::from_secs(1);

/// How often to show how far a download is.
const PROGRESS: Duration = Duration::from_millis(100);

/// Lines of a log in the window.
const LOG_LINES: usize = 200;

/// How long the last reports and notes may take when the window closes. What isn't sent by then
/// goes the next time.
const LAST_REPORTS: Duration = Duration::from_secs(10);

/// How often to try again to send something while the server answers.
const AGAIN: Duration = Duration::from_secs(60);

pub enum Event {
    Changed(Box<Snapshot>),
    Notice(Notice),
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
}

type Flag = Arc<AtomicBool>;

/// What is going on in this process and isn't in the store.
#[derive(Default)]
struct Live {
    /// Releases that are being started. Setting the flag gives up.
    preparing: BTreeMap<ReleaseRef, Flag>,
    downloads: BTreeMap<ReleaseRef, Download>,
    /// Apps this window started. Setting the flag stops them.
    running: BTreeMap<Id, (ReleaseRef, Flag)>,
    /// All runs this window started, also those that have ended.
    started: BTreeSet<Id>,
    problems: BTreeMap<ReleaseRef, Problem>,
    /// Runs whose report or note is on its way.
    sending: BTreeSet<Id>,
    servers: BTreeMap<Id, Followed>,
    log: Option<Id>,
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
    /// What it offers and what isn't accepted.
    refused: Vec<Refused>,
    /// `None` until somebody wanted to know.
    measured: Option<std::result::Result<(Usage, Cleaned), String>>,
}

enum Wake {
    /// The store changed, or a server answered.
    Read,
    /// Only something in `Live` changed that is added when it is shown.
    Show,
}

fn locked(live: &Mutex<Live>) -> MutexGuard<'_, Live> {
    live.lock().unwrap_or_else(PoisonError::into_inner)
}

fn words(e: &Error) -> String {
    model::plain(&model::sentence(&e.message))
}

impl Engine {
    /// Starts watching the store in `root`, which doesn't have to exist.
    pub fn start(root: PathBuf) -> (Self, Receiver<Event>) {
        let (events, incoming) = async_channel::unbounded();
        let (wake, woken) = mpsc::channel();
        let work = Work {
            root,
            live: Arc::default(),
            wake,
            events,
        };
        let alive = Arc::new(());
        let watch = Watch {
            work: work.clone(),
            alive: Arc::downgrade(&alive),
            store: None,
            seen: Changes::default(),
            shown: Snapshot::default(),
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
                if let Some((_, stop)) = locked(&self.live).running.get(&run) {
                    stop.store(true, Ordering::Relaxed);
                }
                self.wake(Wake::Show);
            }
            Intent::StopDownload(release) => {
                if let Some(download) = locked(&self.live).downloads.get(&release) {
                    download.stop.store(true, Ordering::Relaxed);
                }
                self.wake(Wake::Show);
            }
            Intent::Measure => {
                let names: Vec<_> = locked(&self.live).servers.keys().cloned().collect();
                for name in names {
                    self.aside(move |work| work.measure(&name));
                }
            }
            Intent::Send(run) => self.send_soon(run, true),
            Intent::Play {
                release,
                action,
                variant,
            } => self.play(release, action, variant),
            Intent::Download(release) => self.download(release),
            other => self.aside(move |work| work.perform(other)),
        }
    }

    /// Does one of the shorter things and waits for it.
    pub fn perform(&self, intent: Intent) {
        match self.try_perform(intent) {
            Ok(None) => {}
            Ok(Some(text)) => self.tell(text, false),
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
                store.remove(&release)?;
                if let Some(name) = model::server_of(&release) {
                    // Its server still offers it. Offline it comes back with the next answer.
                    let _ = sync::sync(&store, &store.source(name)?);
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
                    Where::Here => store.clean(&Policy::read(&store)?, Timestamp::now(), false)?,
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
                    self.send_soon(run, false);
                }
            }
            Intent::AddServer(linked) => {
                store.add_source(&linked)?;
                return Ok(Some(format!("Added {}.", linked.name)));
            }
            Intent::ForgetServer(name) => {
                store.remove_source(&name)?;
                return Ok(Some(format!("{name} is not trusted any more.")));
            }
            // `send` has done these.
            Intent::Play { .. }
            | Intent::Download(_)
            | Intent::StopDownload(_)
            | Intent::Stop(_)
            | Intent::Send(_)
            | Intent::Measure
            | Intent::ShowLog(_) => {}
        }
        Ok(None)
    }

    // Apps

    fn play(&self, release: ReleaseRef, action: Id, variant: Option<Id>) {
        let stop = Flag::default();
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
        self.aside(move |work| {
            let result = work.run_app(&release, action, variant, &stop);
            {
                let mut live = locked(&work.live);
                live.preparing.remove(&release);
                live.running.retain(|_, (r, _)| *r != release);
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
        let build = store.prepare(&source, &release, &Target::current())?;
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let request = run::Request {
            action: Some(action),
            variant,
            ..run::Request::default()
        };
        let running = match run::start(&store, build, request, None) {
            Ok(running) => running,
            Err(e) => {
                // That it couldn't be started is what its author needs to hear.
                let server = id.source.clone();
                self.aside(move |work| work.send_waiting(&server));
                return Err(e);
            }
        };
        let run = running.record().run.clone();
        {
            let mut live = locked(&self.live);
            live.preparing.remove(id);
            live.started.insert(run.clone());
            live.running.insert(run, (id.clone(), stop.clone()));
        }
        self.wake(Wake::Read);
        let ended = running.wait(stop)?;
        if ended.is_waiting() {
            // Marked before this counts as over, so that a window that closes waits for it.
            self.send_soon(ended.run, false);
        }
        Ok(())
    }

    /// Stops everything this window started and waits until that is recorded.
    pub fn stop_all(&self) {
        let deadline = Instant::now() + Duration::from_secs(8);
        for download in locked(&self.live).downloads.values() {
            download.stop.store(true, Ordering::Relaxed);
        }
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

    // Files

    fn download(&self, release: ReleaseRef) {
        let stop = Flag::default();
        {
            let mut live = locked(&self.live);
            if live.downloads.contains_key(&release) {
                return;
            }
            live.problems.remove(&release);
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
        let source = store.source(&id.source)?.online();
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

    // Build servers

    /// Learns what a build server has, and survives every interruption. Ends when the server is
    /// `gone` from the store, or the window from the screen.
    fn follow(&self, linked: Linked, gone: &Flag, alive: &Weak<()>) {
        let name = linked.name.clone();
        let mut follow = Follow::new(linked);
        let mut pause = LOOK;
        loop {
            let result = Store::open(&self.root).and_then(|store| follow.next(&store));
            if gone.load(Ordering::Relaxed) || alive.strong_count() == 0 {
                return;
            }
            let failed = result.is_err();
            let changed = {
                let mut live = locked(&self.live);
                let Some(server) = live.servers.get_mut(&name) else {
                    return;
                };
                let answer = Some(result.as_ref().map(|_| ()).map_err(words));
                let changed = server.answer != answer;
                server.answer = answer;
                changed
            };
            match result {
                Ok(synced) => {
                    pause = LOOK;
                    self.learned(&name, synced);
                }
                Err(_) if changed => self.wake(Wake::Read),
                Err(_) => {}
            }
            if failed {
                thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_secs(30));
            }
        }
    }

    fn learned(&self, name: &Id, synced: Synced) {
        let measured = {
            let mut live = locked(&self.live);
            let Some(server) = live.servers.get_mut(name) else {
                return;
            };
            server.refused = synced.refused;
            server.measured.is_some()
        };
        self.wake(Wake::Read);
        match &synced.new[..] {
            [] => {}
            [one] => self.tell(format!("New from {name}: “{}”", one.record().title), false),
            many => self.tell(format!("{} new releases from {name}", many.len()), false),
        }
        let name = name.clone();
        self.aside(move |work| {
            work.send_waiting(&name);
            if measured {
                work.measure(&name);
            }
        });
    }

    /// Asks a build server what it keeps.
    fn measure(&self, name: &Id) {
        let linked = match locked(&self.live).servers.get(name) {
            Some(server) => server.linked.clone(),
            None => return,
        };
        let measured = load::measure_server(&linked).map_err(|e| words(&e));
        if let Some(server) = locked(&self.live).servers.get_mut(name) {
            server.measured = Some(measured);
        }
        self.wake(Wake::Show);
    }

    /// Sends what is waiting of a run without waiting for that. `asked` also sends what isn't.
    fn send_soon(&self, run: Id, asked: bool) {
        // Whoever is sending it already looks again at the end.
        if locked(&self.live).sending.insert(run.clone()) {
            self.wake(Wake::Show);
            self.aside(move |work| work.send_run(&run, asked));
        }
    }

    /// Sends a run that is marked as being sent, and returns whether the server could be reached.
    fn send_run(&self, run: &Id, mut asked: bool) -> bool {
        loop {
            let sent = Store::open(&self.root).and_then(|store| match asked {
                true => store.send_report(run),
                false => store.send_waiting_run(run),
            });
            asked = false;
            let (reached, told) = match sent {
                Ok(record) => (!record.is_waiting(), None),
                Err(e) => (false, Some(e)),
            };
            locked(&self.live).sending.remove(run);
            self.wake(Wake::Read);
            if let Some(e) = told {
                self.tell(words(&e), true);
            }
            // A note may have been saved after the last look and before the mark was gone.
            let more = reached && self.has_waiting(run);
            if !more || !locked(&self.live).sending.insert(run.clone()) {
                return reached;
            }
        }
    }

    fn has_waiting(&self, run: &Id) -> bool {
        let store = Store::open(&self.root);
        let run = store.and_then(|store| store.run(run.as_str()));
        run.is_ok_and(|run| run.is_waiting())
    }

    /// Sends what an earlier attempt or an earlier window left.
    fn send_waiting(&self, server: &Id) {
        let runs = Store::open(&self.root).and_then(|store| store.waiting_runs(server));
        for run in runs.unwrap_or_default() {
            let free = locked(&self.live).sending.insert(run.run.clone());
            if free {
                self.wake(Wake::Show);
                if !self.send_run(&run.run, false) {
                    return;
                }
            }
        }
    }

    /// Whether [`finish`](Work::finish) has to wait for something that is being sent.
    pub fn is_sending(&self) -> bool {
        !locked(&self.live).sending.is_empty()
    }

    /// Before the window closes: stops what runs, and gives the last reports and notes some time
    /// to go.
    pub fn finish(&self) {
        self.stop_all();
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
        for server in locked(&self.work.live).servers.values() {
            server.gone.store(true, Ordering::Relaxed);
        }
    }

    fn look(&mut self, read: bool) {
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
        {
            self.show();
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
                self.work.aside(move |work| work.send_waiting(&name));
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
            let stays = linked.contains(&server.linked);
            server.gone.store(!stays, Ordering::Relaxed);
            stays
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
                refused: Vec::new(),
                measured: None,
            };
            live.servers.insert(linked.name.clone(), server);
            let alive = self.alive.clone();
            self.work
                .aside(move |work| work.follow(linked, &gone, &alive));
        }
    }

    fn read(&mut self) {
        let Some(store) = &self.store else { return };
        let linked = match store.sources() {
            Ok(linked) => linked,
            Err(e) => return self.closed(Err(words(&e))),
        };
        self.follow(linked);
        // Before the releases: when a server is said to have answered, what it has is there too.
        let (servers, refused) = {
            let live = locked(&self.work.live);
            let servers = live.servers.values().map(|server| Server {
                name: server.linked.name.clone(),
                url: server.linked.url.to_string(),
                keys: server.linked.keys.iter().map(|key| key.id()).collect(),
                answer: server.answer.clone(),
            });
            let refused = live.servers.values().flat_map(|s| s.refused.clone());
            (servers.collect(), refused.collect())
        };
        let releases = match load::releases(store, refused) {
            Ok(releases) => releases,
            Err(e) => return self.closed(Err(words(&e))),
        };
        self.shown.servers = servers;
        self.shown.runs = load::runs(store, &releases).map_err(|e| words(&e));
        self.shown.library = Library::Open(releases);
        if self.shown.storage.is_empty() {
            self.shown.storage.push(Place {
                at: Where::Here,
                name: "This computer".into(),
                location: store.root().display().to_string(),
                kept: None,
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
        let mut snapshot = self.shown.clone();
        add_live(&mut snapshot, &locked(&self.work.live));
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
    let mut running = BTreeSet::new();
    if let Ok(runs) = &mut snapshot.runs {
        for run in runs {
            run.here = live.started.contains(&run.id);
            let stop = live.running.get(&run.id);
            run.stopping = stop.is_some_and(|(_, stop)| stop.load(Ordering::Relaxed));
            if live.sending.contains(&run.id) {
                // Once the report is there, only the note can be on its way.
                let what = match run.sending {
                    Some(Sending::Sent) => &mut run.note_sending,
                    _ => &mut run.sending,
                };
                *what = Some(Sending::Now);
            }
            if run.is_running() {
                running.insert(run.release.clone());
            }
        }
    }
    for server in &snapshot.servers {
        let Some(followed) = live.servers.get(&server.name) else {
            continue;
        };
        let at = Where::Server(server.name.clone());
        let kept = followed.measured.as_ref().map(|measured| {
            let (usage, cleaned) = measured.as_ref().map_err(String::clone)?;
            Ok(load::kept(&at, usage, cleaned, snapshot.releases()))
        });
        snapshot.storage.push(Place {
            at,
            name: server.name.to_string(),
            location: server.url.clone(),
            kept,
        });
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
