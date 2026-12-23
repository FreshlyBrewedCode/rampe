//! Learning what a build server has, now and as it changes.
//!
//! Only verified records are kept. The files stay on the server until somebody wants them.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use jiff::Timestamp;

use crate::error::{Error, Kind, Result};
use crate::files;
use crate::linked::{Linked, gone};
use crate::model::{Id, Target};
use crate::release::Release;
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
}

/// Asks a build server once and keeps what is new.
pub fn sync(store: &Store, linked: &Linked) -> Result<Synced> {
    Follow::new(linked.clone()).next(store)
}

/// Follows a build server. The first [`next`](Follow::next) answers at once.
pub struct Follow {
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

impl Follow {
    pub fn new(linked: Linked) -> Self {
        Self::with_bounds(linked, Bounds::default())
    }

    pub fn with_bounds(linked: Linked, bounds: Bounds) -> Self {
        Follow {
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

    pub fn source(&self) -> &Linked {
        &self.linked
    }

    /// When the server last answered, also if it had nothing new to say.
    pub fn answered(&self) -> Option<Timestamp> {
        self.answered
    }

    /// Waits until the server has something else than the last time, and keeps what is new. After
    /// an error it can be called again at once: it leaves a server that fails alone for a while,
    /// and says when it is back, also if that has nothing new.
    ///
    /// Fails for good once the source was removed or has another name, see
    /// [`Store::still_has`]. Nothing is kept under a name that belongs to another server now.
    pub fn next(&mut self, store: &Store) -> Result<Synced> {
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
        let mut known = store.trusted(&self.linked.name)?.releases()?.releases;
        let have: BTreeSet<(Id, Id)> = known.iter().map(name).collect();
        let mut synced = Synced::default();
        let start = Instant::now();
        let mut asked = 0;
        for offered in &offer.releases {
            let (app, release) = (offered.app.clone(), offered.release.clone());
            if have.contains(&(app.clone(), release.clone())) {
                continue;
            }
            if asked == self.bounds.releases || start.elapsed() > self.bounds.time {
                return Err(Error::unreachable(format!(
                    "{}: it offers more than can be read at once. {} releases are new here, sync again for the rest",
                    self.linked.url,
                    synced.new.len()
                )));
            }
            asked += 1;
            let kept = match self.source.verified(&app, &release) {
                Ok(release) => {
                    let lock = store.lock_for(&self.linked)?;
                    store.keep_record(&lock, &release).map(|()| release)
                }
                Err(e) => Err(e),
            };
            match kept {
                Ok(release) => synced.new.push(release),
                // Removed since the names were read.
                Err(e) if e.kind == Kind::NotFound => {}
                Err(e) if e.kind == Kind::Refused => synced.refused.push(Refused {
                    source: self.linked.name.clone(),
                    app,
                    release,
                    reason: e.message,
                }),
                Err(e) => return Err(e),
            }
        }
        known.extend(synced.new.iter().cloned());
        update_states(store, &self.linked, offer, &known)?;
        Ok(synced)
    }
}

fn name(release: &Release) -> (Id, Id) {
    let record = release.record();
    (record.app.id.clone(), record.release.clone())
}

/// Notes which files the server has lost, and forgets releases that are neither there nor here.
fn update_states(store: &Store, linked: &Linked, offer: &Offer, known: &[Release]) -> Result<()> {
    // Also if there is nothing to do: what was read may be of another server already.
    store.lock_for(linked)?;
    let offered = offer
        .releases
        .iter()
        .map(|r| (r.app.clone(), r.release.clone()));
    let offered: BTreeSet<_> = offered.collect();
    let files: BTreeSet<_> = offer.payloads.iter().collect();
    for release in known {
        let id = ReleaseRef::from(release);
        let payloads = &release.record().payloads;
        let is_offered = offered.contains(&name(release));
        // Without a build for this computer, its source is what somebody could still want.
        let record = release.record();
        let needed = record.build(&Target::current()).or_else(|| record.source());
        let is_there = is_offered && needed.is_none_or(|p| files.contains(&p.sha256));
        let has_files = || payloads.iter().any(|p| store.has_payload(&p.sha256));
        let done = if !is_offered && !has_files() {
            store.remove_release(&store.lock_for(linked)?, &id)
        } else if store.is_expired_there(&id) == is_there {
            store.set_expired_there(&store.lock_for(linked)?, &id, !is_there)
        } else {
            continue;
        };
        match done {
            // Pinned, in use, or removed by somebody else meanwhile.
            Err(e) if matches!(e.kind, Kind::Busy | Kind::NotFound) => {}
            other => other?,
        }
    }
    store.forget_removed(&store.lock_for(linked)?, &linked.name, &|app, release| {
        offered.contains(&(app.clone(), release.clone()))
    })
}
