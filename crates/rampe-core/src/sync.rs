//! Learning what a source has, now and as it changes: a build server here, a repository on GitHub
//! in [`github`](crate::github).
//!
//! Only verified records are kept. The files stay at the source until somebody wants them.

use std::collections::BTreeSet;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use jiff::Timestamp;

use crate::error::{Error, Kind, Result};
use crate::files;
use crate::github::{self, Pace, Unfinished};
use crate::linked::{Linked, gone};
use crate::model::{BlobId, Id, Target};
use crate::release::Release;
use crate::repositories::{Added, LinkedRepository};
use crate::server::{BuildServer, Offer};
use crate::source::{Refused, TrustedSource};
use crate::store::{ReleaseRef, Store};

/// Asked again at most this often, whatever the server answers.
const PAUSE: Duration = Duration::from_millis(500);

/// How long to leave a server alone after an error. Doubles with each one until it works again.
const FIRST_REST: Duration = Duration::from_secs(1);
const LONGEST_REST: Duration = Duration::from_secs(30);

/// A question that was held this long before it failed is as good as an answer: asking again soon
/// doesn't make it many questions.
const A_WHILE: Duration = Duration::from_secs(10);

/// How much one look at a build server may cost. A server that is broken or hostile could keep it
/// busy for ever otherwise. What was learned until then stays, so the next look gets further.
#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    pub time: Duration,
    /// Releases that aren't known here yet. Each one costs two requests.
    pub releases: usize,
}

impl Default for Bounds {
    fn default() -> Self {
        Bounds {
            time: Duration::from_secs(600),
            releases: 10_000,
        }
    }
}

/// What was learned.
#[derive(Clone, Debug, Default)]
pub struct Synced {
    /// Verified and not known here before.
    pub new: Vec<Release>,
    pub refused: Vec<Refused>,
    /// Why this isn't all of it, although nothing failed. Only GitHub has that.
    pub unfinished: Option<Unfinished>,
}

/// Asks a source once and keeps what is new.
pub fn sync<S: Clone + Into<Added>>(store: &Store, source: &S) -> Result<Synced> {
    Follow::new(source.clone()).next(store)
}

/// For the threads beside the one that waits in [`Follow::next`].
#[derive(Clone, Debug, Default)]
pub struct Handle(Arc<(Mutex<Beside>, Condvar)>);

#[derive(Debug, Default)]
struct Beside {
    wants_look: bool,
    stopped: bool,
    answered: Option<Timestamp>,
}

impl Handle {
    fn beside(&self) -> MutexGuard<'_, Beside> {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Asks the source as soon as it may be asked, for everything, and lets `next` return after
    /// that. Before the time that GitHub named after too many questions this does nothing.
    pub fn look_now(&self) {
        self.beside().wants_look = true;
        self.0.1.notify_all();
    }

    /// Nobody follows the source any more: the `next` that waits fails instead of asking again.
    pub fn stop(&self) {
        self.beside().stopped = true;
        self.0.1.notify_all();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.beside().stopped
    }

    /// When the source last answered, also if it had nothing new and `next` goes on waiting.
    pub fn answered(&self) -> Option<Timestamp> {
        self.beside().answered
    }

    pub(crate) fn has_answered(&self, at: Timestamp) {
        self.beside().answered = Some(at);
    }

    pub(crate) fn take_wish(&self) -> bool {
        std::mem::take(&mut self.beside().wants_look)
    }

    /// Sleeps, but no longer than until somebody wants a look or none any more.
    pub(crate) fn wait(&self, time: Duration) {
        let waits = |beside: &mut Beside| !beside.wants_look && !beside.stopped;
        let _ = self.0.1.wait_timeout_while(self.beside(), time, waits);
    }
}

/// Follows a source. The first [`next`](Follow::next) answers at once.
pub struct Follow(Followed);

enum Followed {
    Server(Box<FollowServer>),
    GitHub(Box<github::Follow>),
}

impl Follow {
    pub fn new(source: impl Into<Added>) -> Self {
        match source.into() {
            Added::Server(linked) => Self::with_bounds(linked, Bounds::default()),
            Added::GitHub(linked) => Self::at_pace(linked, Pace::default()),
        }
    }

    pub fn with_bounds(linked: Linked, bounds: Bounds) -> Self {
        Follow(Followed::Server(Box::new(FollowServer::new(
            linked, bounds,
        ))))
    }

    pub fn at_pace(linked: LinkedRepository, pace: Pace) -> Self {
        Follow(Followed::GitHub(Box::new(github::Follow::new(
            linked, pace,
        ))))
    }

    /// When the source last answered, also if it had nothing new to say.
    pub fn answered(&self) -> Option<Timestamp> {
        match &self.0 {
            Followed::Server(server) => server.answered,
            Followed::GitHub(github) => github.answered(),
        }
    }

    /// Only for a repository. A build server is always being asked, and answers at once.
    pub fn handle(&self) -> Option<Handle> {
        match &self.0 {
            Followed::Server(_) => None,
            Followed::GitHub(github) => Some(github.handle()),
        }
    }

    /// Waits until the source has something else than the last time, and keeps what is new. After
    /// an error it can be called again at once: it leaves a source that fails alone for a while,
    /// and says when it is back, also if that has nothing new.
    ///
    /// Fails for good once the source was removed or has another name, see
    /// [`Store::still_has_added`]. Nothing is kept under a name that belongs to another source now.
    pub fn next(&mut self, store: &Store) -> Result<Synced> {
        match &mut self.0 {
            Followed::Server(server) => server.next(store),
            Followed::GitHub(github) => github.next(store),
        }
    }
}

struct FollowServer {
    linked: Linked,
    server: BuildServer,
    source: TrustedSource,
    token: Option<String>,
    asked: Option<Instant>,
    answered: Option<Timestamp>,
    /// After an error: how long to wait before the next question.
    due: Duration,
    /// How long that is after the next error.
    rest: Duration,
    bounds: Bounds,
}

impl FollowServer {
    fn new(linked: Linked, bounds: Bounds) -> Self {
        FollowServer {
            server: linked.server(),
            source: linked.online(),
            linked,
            token: None,
            asked: None,
            answered: None,
            due: Duration::ZERO,
            rest: FIRST_REST,
            bounds,
        }
    }

    fn next(&mut self, store: &Store) -> Result<Synced> {
        std::thread::sleep(std::mem::take(&mut self.due));
        let start = Instant::now();
        let held = self.token.is_some();
        let result = self.wait(store);
        if result.is_err() {
            if held && start.elapsed() >= A_WHILE {
                self.rest = FIRST_REST;
            }
            self.due = self.rest;
            self.rest = (self.rest * 2).min(LONGEST_REST);
        }
        result
    }

    fn wait(&mut self, store: &Store) -> Result<Synced> {
        loop {
            if !store.still_has(&self.linked) {
                return Err(gone(&self.linked.name));
            }
            if let Some(asked) = self.asked {
                std::thread::sleep(PAUSE.saturating_sub(asked.elapsed()));
            }
            self.asked = Some(Instant::now());
            // After an error the next question is for everything. The server holds any other one,
            // and nobody would hear that it is back.
            let token = self.token.take();
            let offer = self.server.offer(token.as_deref())?;
            self.answered = Some(files::now());
            let Some(offer) = offer else {
                self.token = token;
                self.rest = FIRST_REST;
                continue;
            };
            let synced = self.keep(store, &offer)?;
            // That a server answers the short question says nothing about the long one, which
            // comes next. Only when both work is it well again.
            if token.is_some() {
                self.rest = FIRST_REST;
            }
            self.token = Some(offer.token);
            return Ok(synced);
        }
    }

    fn keep(&self, store: &Store, offer: &Offer) -> Result<Synced> {
        let added = self.linked.clone().into();
        let names = offer.releases.iter();
        let names = names.map(|r| (r.app.clone(), r.release.clone()));
        let start = Instant::now();
        let (mut asked, mut learned) = (0, 0);
        let mut more = false;
        let kept = keep_new(store, &added, names.clone(), |app, release| {
            if asked == self.bounds.releases || start.elapsed() > self.bounds.time {
                more = true;
                return Ok(None);
            }
            asked += 1;
            let release = self.source.verified(app, release)?;
            learned += 1;
            Ok(Some(release))
        })?;
        let offered: BTreeSet<_> = names.collect();
        let files: BTreeSet<_> = offer.payloads.iter().collect();
        update_states(store, &added, &kept.known, true, |name, blob| {
            match (offered.contains(name), blob) {
                (false, _) => Offered::Nothing,
                (true, Some(blob)) if !files.contains(blob) => Offered::Record,
                (true, _) => Offered::Files,
            }
        })?;
        let synced = kept.done()?;
        if more {
            return Err(Error::unreachable(format!(
                "{}: it offers more than can be read at once. {learned} releases are new here, sync again for the rest",
                self.linked.url,
            )));
        }
        Ok(synced)
    }
}

pub(crate) struct Kept {
    /// All releases of this source that are here now.
    pub known: Vec<Release>,
    pub synced: Synced,
    /// The first error with one of them. The others were asked for all the same.
    pub failed: Option<Error>,
}

impl Kept {
    /// What was learned, or the error that kept it from being all.
    pub(crate) fn done(self) -> Result<Synced> {
        let new = self.synced.new.len();
        match self.failed {
            None => Ok(self.synced),
            Some(e) if new == 0 => Err(e),
            Some(e) => Err(Error {
                message: format!("{}. Others were learned all the same: {new}", e.message),
                ..e
            }),
        }
    }
}

/// So many errors in a row are about the source and not about its releases.
const MOST_FAILURES: usize = 3;

/// Keeps the verified releases among these that aren't here yet. `ask` gets one, or nothing if it
/// has to wait for another time. One that can't be got doesn't keep the others from being learned.
pub(crate) fn keep_new(
    store: &Store,
    added: &Added,
    names: impl Iterator<Item = (Id, Id)>,
    mut ask: impl FnMut(&Id, &Id) -> Result<Option<Release>>,
) -> Result<Kept> {
    let mut known = store.trusted(added.name())?.releases()?.releases;
    let have: BTreeSet<(Id, Id)> = known.iter().map(name).collect();
    let mut synced = Synced::default();
    let mut failed = None;
    let mut failures = 0;
    for (app, release) in names {
        if have.contains(&(app.clone(), release.clone())) {
            continue;
        }
        let asked = ask(&app, &release);
        failures = match &asked {
            Err(e) if !matches!(e.kind, Kind::NotFound | Kind::Refused) => failures + 1,
            _ => 0,
        };
        let kept = match asked {
            Ok(None) => continue,
            Err(e) if failures > 0 => {
                failed.get_or_insert(e);
                if failures == MOST_FAILURES {
                    break;
                }
                continue;
            }
            Ok(Some(release)) => {
                let lock = store.lock_for(added)?;
                store.keep_record(&lock, &release).map(|()| release)
            }
            Err(e) => Err(e),
        };
        match kept {
            Ok(release) => synced.new.push(release),
            // Removed since the names were read.
            Err(e) if e.kind == Kind::NotFound => {}
            Err(e) if e.kind == Kind::Refused => synced.refused.push(Refused {
                source: added.name().clone(),
                app,
                release,
                reason: e.message,
            }),
            Err(e) => return Err(e),
        }
    }
    known.extend(synced.new.iter().cloned());
    Ok(Kept {
        known,
        synced,
        failed,
    })
}

fn name(release: &Release) -> (Id, Id) {
    let record = release.record();
    (record.app.id.clone(), record.release.clone())
}

/// What a source has of a release.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Offered {
    Nothing,
    Record,
    Files,
}

/// Notes which files the source has lost, and forgets releases that are neither there nor here.
/// `offered` also gets the file that this platform needs, if the release has one.
///
/// Unless `all` of the source was looked at, nothing counts as lost.
pub(crate) fn update_states(
    store: &Store,
    added: &Added,
    known: &[Release],
    all: bool,
    offered: impl Fn(&(Id, Id), Option<&BlobId>) -> Offered,
) -> Result<()> {
    // Also if there is nothing to do: what was read may be of another source already.
    store.lock_for(added)?;
    for release in known {
        let id = ReleaseRef::from(release);
        let needed = release.record().needed_on(&Target::current());
        let offered = offered(&name(release), needed.map(|p| &p.sha256));
        let is_there = offered == Offered::Files;
        if !is_there && !all {
            continue;
        }
        let files = || store.files_of(&id, release.record());
        let has_files = || files().iter().any(|f| store.has_any(f));
        let done = if offered == Offered::Nothing && !has_files() {
            store.remove_release(&store.lock_for(added)?, &id)
        } else if store.is_expired_there(&id) == is_there {
            store.set_expired_there(&store.lock_for(added)?, &id, !is_there)
        } else {
            continue;
        };
        match done {
            // Pinned, in use, or removed by somebody else meanwhile.
            Err(e) if matches!(e.kind, Kind::Busy | Kind::NotFound) => {}
            other => other?,
        }
    }
    if !all {
        return Ok(());
    }
    store.forget_removed(&store.lock_for(added)?, added.name(), &|app, release| {
        offered(&(app.clone(), release.clone()), None) != Offered::Nothing
    })
}
