//! Downloading releases before anybody asks for them, as the settings of each build server say.
//! Nothing in here starts one.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};

use crate::cleanup::{Pace, Policy, Room, Settings};
use crate::error::{Error, Kind, Result};
use crate::linked::Preparation;
use crate::model::{Id, Target};
use crate::release::Release;
use crate::store::{Progress, ReleaseRef, State, Store};

/// What there is to download ahead of time.
#[derive(Clone, Debug, Default)]
pub struct Ahead {
    /// The first one to get now.
    pub next: Option<Release>,
    /// What would be next of an app if the size limit of the store left room for it.
    pub no_room: Vec<Release>,
}

/// Where a release is among those of its app.
struct Place {
    created: Timestamp,
    /// 0 is the newest.
    rank: usize,
}

impl Store {
    /// Finds what the settings want on this computer and isn't here. The newest of each app come
    /// first. Leaves out what `skip` says, what somebody removed here by hand, and what the next
    /// cleanup would remove again. `pace` is that of the cleanup, if the store does it by itself.
    pub fn look_ahead(
        &self,
        target: &Target,
        pace: &Pace,
        now: Timestamp,
        skip: &dyn Fn(&ReleaseRef) -> bool,
    ) -> Result<Ahead> {
        let policy = Settings::read(self)?.applied();
        let mut wanted = Vec::new();
        for linked in self.sources()? {
            if linked.preparing.is_nothing() {
                continue;
            }
            let places = self.places(&linked.name)?;
            let mut releases = self.trusted(&linked.name)?.releases()?.releases;
            releases.sort_by_key(|r| Reverse((r.record().created, r.record().release.clone())));
            let mut seen: BTreeSet<Id> = BTreeSet::new();
            for release in releases {
                let app = release.record().app.id.clone();
                let what = linked.preparing.of(&app);
                let state = self.state(&release, target);
                if what == Preparation::Nothing || !matches!(state, State::Ready | State::Available)
                {
                    continue;
                }
                let newest = seen.insert(app);
                let id = ReleaseRef::from(&release);
                if (newest || what == Preparation::All)
                    && state == State::Available
                    && !skip(&id)
                    && !self.was_removed(&id)
                    && places.get(&id).is_some_and(|p| p.is_kept(&policy, now))
                {
                    wanted.push((!newest, release));
                }
            }
        }
        wanted.sort_by_key(|(older, release)| (*older, Reverse(release.record().created)));

        let mut ahead = Ahead::default();
        // An older one must not take the room that a newer one of the same app needs.
        let mut full: BTreeSet<(Id, Id)> = BTreeSet::new();
        for (_, release) in wanted {
            let app = (release.source().clone(), release.record().app.id.clone());
            if full.contains(&app) {
                continue;
            }
            if self.room_for(bytes(&release, target), release.record().created, pace, now)?
                == Room::Missing
            {
                full.insert(app);
                ahead.no_room.push(release);
                continue;
            }
            ahead.next = Some(release);
            break;
        }
        Ok(ahead)
    }

    /// Downloads one that [`look_ahead`](Store::look_ahead) found. If the store cleans up by
    /// itself, that happens first where it is needed, so the store never gets larger than allowed.
    pub fn prepare_ahead(
        &self,
        release: &Release,
        target: &Target,
        pace: &Pace,
        now: Timestamp,
        progress: Progress<'_>,
    ) -> Result<()> {
        let source = self.source(release.source())?.online();
        let id = ReleaseRef::from(release);
        let bytes = bytes(release, target);
        match self.room_for(bytes, release.record().created, pace, now)? {
            Room::Enough => {}
            Room::AfterCleanup if self.clean_for(bytes, pace, now)? => {}
            _ => {
                let message = format!("there is no room for {id} below the size limit");
                return Err(Error::new(Kind::Unavailable, message));
            }
        }
        self.download(&source, release, target, progress)?;
        self.set_prepared(&id)
    }

    /// Counts like cleanup does, so the releases that are refused too.
    fn places(&self, source: &Id) -> Result<BTreeMap<ReleaseRef, Place>> {
        let mut found = Vec::new();
        for release in self.release_refs()? {
            if release.source == *source
                && let Ok(record) = self.unchecked_record(&release)
            {
                found.push((record.created, release));
            }
        }
        found.sort_by(|a, b| b.cmp(a));
        let mut counts: BTreeMap<Id, usize> = BTreeMap::new();
        let places = found.into_iter().map(|(created, release)| {
            let next = counts.entry(release.app.clone()).or_default();
            let rank = *next;
            *next += 1;
            (release, Place { created, rank })
        });
        Ok(places.collect())
    }
}

/// What a release takes once it is unpacked too. With less, starting it would go over the limit.
fn bytes(release: &Release, target: &Target) -> u64 {
    let build = release.record().build(target);
    build.map_or(0, |p| p.size.saturating_add(p.unpacked_size))
}

impl Place {
    fn is_kept(&self, policy: &Policy, now: Timestamp) -> bool {
        let young = SignedDuration::from_hours(24 * i64::from(policy.keep_days));
        self.rank < policy.keep_newest || now.duration_since(self.created) < young
    }
}
