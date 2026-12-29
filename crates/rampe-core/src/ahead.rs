//! Downloading and unpacking releases before anybody asks for them, as the settings of each
//! source say. Nothing in here starts one.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};

use crate::cleanup::{Pace, Policy, Room, Settings};
use crate::error::{At, Error, Kind, Result};
use crate::linked::Preparation;
use crate::model::{Id, Target};
use crate::release::Release;
use crate::store::{Progress, ReleaseRef, State, Store};

/// What there is to download ahead of time.
#[derive(Clone, Debug, Default)]
pub struct Ahead {
    /// The first one to get now.
    pub next: Option<Release>,
    /// All that is wanted and isn't here, whether there is room for it or not. In this order.
    pub wanted: Vec<ReleaseRef>,
    /// What would be next of an app if the size limit of the store left room for it.
    pub no_room: Vec<Release>,
    /// What would be next of an app if there was more free space on the disk.
    pub disk_full: Vec<Release>,
}

/// What preparing has to leave alone.
#[derive(Clone, Copy, Debug, Default)]
pub struct Care {
    /// That of the cleanup, if the store does it by itself.
    pub cleanup: Pace,
    pub margin: Margin,
}

/// How much of a disk stays free. A full one stops everything else on the computer, so nothing
/// that nobody asked for may bring it there. The smaller of the two counts: a tenth of a large
/// disk is more than anybody needs, and 2 GB are half of a small one.
#[derive(Clone, Copy, Debug)]
pub struct Margin {
    pub bytes: u64,
    pub percent: u64,
}

impl Default for Margin {
    fn default() -> Self {
        Margin {
            bytes: 2_000_000_000,
            percent: 10,
        }
    }
}

/// How much is free on the disk of the store, and how much a release needs with the margin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub free: u64,
    pub needed: u64,
}

impl Space {
    pub fn is_enough(self) -> bool {
        self.free >= self.needed
    }
}

/// Where a release is among those of its app.
struct Place {
    created: Timestamp,
    /// 0 is the newest.
    rank: usize,
}

impl Store {
    /// Finds what the settings want on this computer and isn't here, or isn't unpacked. The newest
    /// of each app come first. Leaves out what `skip` says, what somebody removed here by hand, and
    /// what the next cleanup would remove again.
    pub fn look_ahead(
        &self,
        target: &Target,
        care: &Care,
        now: Timestamp,
        skip: &dyn Fn(&ReleaseRef) -> bool,
    ) -> Result<Ahead> {
        let policy = Settings::read(self)?.applied();
        let mut wanted = Vec::new();
        for added in self.all_added()? {
            if added.preparing().is_nothing() {
                continue;
            }
            let places = self.places(added.name())?;
            let mut releases = self.trusted(added.name())?.releases()?.releases;
            releases.sort_by_key(|r| Reverse((r.record().created, r.record().release.clone())));
            let mut seen: BTreeSet<Id> = BTreeSet::new();
            for release in releases {
                let app = release.record().app.id.clone();
                let what = added.preparing().of(&app);
                let state = self.state(&release, target);
                if what == Preparation::Nothing || !matches!(state, State::Ready | State::Available)
                {
                    continue;
                }
                let newest = seen.insert(app);
                let id = ReleaseRef::from(&release);
                if (newest || what == Preparation::All)
                    && !self.is_unpacked(&release, target)
                    && !skip(&id)
                    && !self.was_removed(&id)
                    && places.get(&id).is_some_and(|p| p.is_kept(&policy, now))
                {
                    wanted.push((!newest, release));
                }
            }
        }
        wanted.sort_by_key(|(older, release)| (*older, Reverse(release.record().created)));

        let is_here = |release: &Release| self.state(release, target) == State::Ready;
        let missing = wanted.iter().map(|(_, release)| release);
        let mut ahead = Ahead {
            wanted: missing
                .filter(|r| !is_here(r))
                .map(ReleaseRef::from)
                .collect(),
            ..Ahead::default()
        };
        // An older one must not take the room that a newer one of the same app needs.
        let mut full: BTreeSet<(Id, Id)> = BTreeSet::new();
        for (_, release) in wanted {
            let app = (release.source().clone(), release.record().app.id.clone());
            if full.contains(&app) {
                continue;
            }
            let has_disk = self.space_for(&release, target, &care.margin)?.is_enough();
            if has_disk && self.has_room(&release, target, care, now)? {
                ahead.next = Some(release);
                break;
            }
            // One that only isn't unpacked can be started all the same.
            if !is_here(&release) {
                full.insert(app);
                match has_disk {
                    true => ahead.no_room.push(release),
                    false => ahead.disk_full.push(release),
                }
            }
        }
        Ok(ahead)
    }

    fn has_room(
        &self,
        release: &Release,
        target: &Target,
        care: &Care,
        now: Timestamp,
    ) -> Result<bool> {
        let bytes = self.bytes(release, target);
        let room = self.room_for(bytes, release.record().created, &care.cleanup, now)?;
        Ok(room != Room::Missing)
    }

    /// Gets one that [`look_ahead`](Store::look_ahead) found, so far that starting it takes no
    /// time. If the store cleans up by itself, that happens first where it is needed, so the store
    /// never gets larger than allowed.
    pub fn prepare_ahead(
        &self,
        release: &Release,
        target: &Target,
        care: &Care,
        now: Timestamp,
        progress: Progress<'_>,
    ) -> Result<()> {
        let source = self.online(release.source())?;
        let id = ReleaseRef::from(release);
        if !self.space_for(release, target, &care.margin)?.is_enough() {
            let message = format!("there is too little free space on the disk for {id}");
            return Err(Error::new(Kind::Unavailable, message));
        }
        let bytes = self.bytes(release, target);
        match self.room_for(bytes, release.record().created, &care.cleanup, now)? {
            Room::Enough => {}
            Room::AfterCleanup if self.clean_for(bytes, &care.cleanup, now)? => {}
            _ => {
                let message = format!("there is no room for {id} below the size limit");
                return Err(Error::new(Kind::Unavailable, message));
            }
        }
        self.get_ready(&source, release, target, progress)
    }

    /// Whether the disk has room for a release and stays usable. Somebody who asks for one can be
    /// told, and decides that alone.
    pub fn space_for(&self, release: &Release, target: &Target, margin: &Margin) -> Result<Space> {
        self.space_for_bytes(self.bytes(release, target), margin)
    }

    /// The same for so many bytes more.
    pub fn space_for_bytes(&self, missing: u64, margin: &Margin) -> Result<Space> {
        let disk = rustix::fs::statvfs(self.root())
            .map_err(std::io::Error::from)
            .at(self.root())?;
        let bytes = |blocks: u64| blocks.saturating_mul(disk.f_frsize);
        let part = bytes(disk.f_blocks) / 100 * margin.percent;
        Ok(Space {
            free: bytes(disk.f_bavail),
            needed: missing.saturating_add(margin.bytes.min(part)),
        })
    }

    /// What a release still takes until it is unpacked. With less, starting it would go over the
    /// limit. Its source is not in it, because nothing here gets that.
    fn bytes(&self, release: &Release, target: &Target) -> u64 {
        let Some(payload) = release.record().build(target) else {
            return 0;
        };
        match (
            self.is_unpacked(release, target),
            self.has_file(&payload.sha256),
        ) {
            (true, _) => 0,
            (false, true) => payload.unpacked_size,
            (false, false) => payload.size.saturating_add(payload.unpacked_size),
        }
    }

    /// Counts like cleanup does: the releases that are refused too, and not those without a build.
    fn places(&self, source: &Id) -> Result<BTreeMap<ReleaseRef, Place>> {
        let mut found = Vec::new();
        for release in self.release_refs()? {
            if release.source == *source
                && let Ok(record) = self.unchecked_record(&release)
                && !record.is_only_branch()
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

impl Place {
    fn is_kept(&self, policy: &Policy, now: Timestamp) -> bool {
        let young = SignedDuration::from_hours(24 * i64::from(policy.keep_days));
        self.rank < policy.keep_newest || now.duration_since(self.created) < young
    }
}
