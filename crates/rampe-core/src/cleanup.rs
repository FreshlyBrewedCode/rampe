//! What to keep and what to remove.
//!
//! Expiring a release removes its payload files. Its record and the reports of its runs stay.
//! A file goes only when no kept release refers to it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::model::BlobId;
use crate::store::{ReleaseRef, Store, StoreLock};

/// A release stays if it is among the newest or young enough. If the store is still too large
/// after that, the oldest go until it isn't.
///
/// Build servers send this, and launchers from before [`Settings`] refuse one with a field that
/// they don't know. So nothing can be added here, only next to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    /// Per app and source.
    pub keep_newest: usize,
    pub keep_days: u32,
    /// Without work in progress and without reports from other computers. Those have limits of
    /// their own, or whoever sends enough of them would decide which releases stay.
    pub max_total_mb: u64,
    /// Reports from other computers. When a new one doesn't fit, the oldest go.
    pub max_reports: usize,
    pub max_reports_mb: u64,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            keep_newest: 5,
            keep_days: 14,
            max_total_mb: 20_000,
            max_reports: 1000,
            max_reports_mb: 5000,
        }
    }
}

/// All that `policy.toml` in the store says: what goes, and whether that needs somebody to ask.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub policy: Policy,
    /// Whoever looks after the store, `rampe serve` or the window, cleans up without being asked.
    pub automatic: bool,
}

/// `policy.toml` as it is written. What isn't in it stays out of it when something else changes.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct PolicyFile {
    keep_newest: Option<usize>,
    keep_days: Option<u32>,
    max_total_mb: Option<u64>,
    automatic: Option<bool>,
    max_reports: Option<usize>,
    max_reports_mb: Option<u64>,
}

const POLICY: &str = "policy.toml";

impl PolicyFile {
    fn read(store: &Store) -> Result<Self> {
        let path = store.root().join(POLICY);
        match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            text => toml::from_str(&text.at(&path)?)
                .map_err(|e| Error::invalid(format!("{}: {e}", path.display()))),
        }
    }

    fn settings(&self) -> Settings {
        let usual = Policy::default();
        Settings {
            policy: Policy {
                keep_newest: self.keep_newest.unwrap_or(usual.keep_newest),
                keep_days: self.keep_days.unwrap_or(usual.keep_days),
                max_total_mb: self.max_total_mb.unwrap_or(usual.max_total_mb),
                max_reports: self.max_reports.unwrap_or(usual.max_reports),
                max_reports_mb: self.max_reports_mb.unwrap_or(usual.max_reports_mb),
            },
            automatic: self.automatic.unwrap_or_default(),
        }
    }

    /// Says what `new` says, and leaves the lines about anything that stays the same as they are.
    /// `automatic` is only there while it is on: a Rampe from before it refuses a file with it, so
    /// switching it off is the way back to one.
    fn set(&mut self, new: &Settings) {
        fn put<T: PartialEq>(field: &mut Option<T>, old: T, new: T) {
            if old != new {
                *field = Some(new);
            }
        }
        let old = self.settings();
        let (a, b) = (old.policy, new.policy);
        put(&mut self.keep_newest, a.keep_newest, b.keep_newest);
        put(&mut self.keep_days, a.keep_days, b.keep_days);
        put(&mut self.max_total_mb, a.max_total_mb, b.max_total_mb);
        put(&mut self.max_reports, a.max_reports, b.max_reports);
        put(&mut self.max_reports_mb, a.max_reports_mb, b.max_reports_mb);
        self.automatic = new.automatic.then_some(true);
    }
}

impl Settings {
    pub fn read(store: &Store) -> Result<Self> {
        PolicyFile::read(store).map(|file| file.settings())
    }
}

impl Policy {
    pub fn read(store: &Store) -> Result<Self> {
        Settings::read(store).map(|settings| settings.policy)
    }

    fn max_bytes(&self) -> u64 {
        self.max_total_mb.saturating_mul(1_000_000)
    }

    pub(crate) fn max_report_bytes(&self) -> u64 {
        self.max_reports_mb.saturating_mul(1_000_000)
    }
}

/// Why a release keeps its files or loses them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    Pinned,
    /// Running, or being fetched or unpacked.
    InUse,
    Newest,
    Recent,
    /// Its record can't be read, so nothing is decided about it.
    Unreadable,
    Old,
    /// The store is larger than allowed, and this was the oldest left.
    OverSize,
}

impl Reason {
    pub fn keeps(self) -> bool {
        !matches!(self, Reason::Old | Reason::OverSize)
    }

    pub fn explain(self) -> &'static str {
        match self {
            Reason::Pinned => "pinned",
            Reason::InUse => "running or being prepared",
            Reason::Newest => "among the newest of its app",
            Reason::Recent => "younger than the age limit",
            Reason::Unreadable => {
                "its record can't be read, see `rampe releases verify`, then remove it"
            }
            Reason::Old => "neither among the newest nor recent",
            Reason::OverSize => "the store is over its size limit and this was the oldest left",
        }
    }
}

/// Why a release stays that the policy alone would let go. It stands next to [`Reason::InUse`],
/// because Rampes from before it refuse an answer with a reason that they don't know.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Detail {
    /// Somebody fetched or ran it less than a day ago.
    UsedLately,
    /// Each of its files also belongs to a release that stays, so nothing would go.
    Shared,
    /// The record of another release can't be read, see [`Cleaned::blocked_by`].
    Blocked,
    /// Something that only a newer Rampe knows.
    #[serde(other)]
    Other,
}

impl Detail {
    pub fn explain(self) -> &'static str {
        match self {
            Detail::UsedLately => "fetched or run in the last 24 hours",
            Detail::Shared => "all its files belong to a release that stays",
            Detail::Blocked => "nothing goes while another record can't be read",
            Detail::Other => "kept for a reason that only a newer Rampe knows",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    #[serde(flatten)]
    pub release: ReleaseRef,
    pub keep: bool,
    pub reason: Reason,
    /// Says more than `reason` where it is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Detail>,
    /// Bytes that go with this release. Zero if another one that goes has the same files.
    pub frees: u64,
}

impl Decision {
    pub fn explain(&self) -> &'static str {
        match self.detail {
            Some(detail) => detail.explain(),
            None => self.reason.explain(),
        }
    }
}

/// What to tell somebody about records that can't be read. As long as there is one, a cleanup
/// removes no release and no payload: the record could need any of them.
pub fn explain_blocked(by: &[ReleaseRef]) -> Option<String> {
    let first = by.first()?;
    let more = match by.len() - 1 {
        0 => String::new(),
        more => format!(" and of {more} more"),
    };
    Some(format!(
        "no release loses its files, because the record of {first}{more} can't be read and may need any of them. `rampe releases verify {first}` says why. Update Rampe there if a newer one wrote it, otherwise remove it with `rampe releases remove {first}`"
    ))
}

/// One release that still has files in the store.
#[derive(Clone, Debug)]
struct Item {
    release: ReleaseRef,
    created: Timestamp,
    /// Its place among all releases of its app, 0 is the newest.
    rank: usize,
    pinned: bool,
    in_use: bool,
    used_lately: bool,
    /// Those that are here.
    blobs: BTreeSet<BlobId>,
}

/// Decides about every release. `sizes` has the bytes behind each blob, packed and unpacked, and
/// `other` what the store holds besides. If it is `blocked`, nothing goes. Sorts the items, newest
/// first. Pure, so the rules can be tested alone.
fn plan(
    policy: &Policy,
    now: Timestamp,
    items: &mut [Item],
    sizes: &BTreeMap<BlobId, u64>,
    other: u64,
    blocked: bool,
) -> Vec<Decision> {
    items.sort_by(|a, b| (b.created, &b.release).cmp(&(a.created, &a.release)));
    let young = SignedDuration::from_hours(24 * i64::from(policy.keep_days));
    let used_lately = (Reason::InUse, Some(Detail::UsedLately));
    let mut verdicts: Vec<(Reason, Option<Detail>)> = items
        .iter()
        .map(|item| {
            if item.pinned {
                (Reason::Pinned, None)
            } else if item.in_use {
                (Reason::InUse, None)
            } else if item.rank < policy.keep_newest {
                (Reason::Newest, None)
            } else if now.duration_since(item.created) < young {
                (Reason::Recent, None)
            } else if item.used_lately {
                used_lately
            } else {
                (Reason::Old, None)
            }
        })
        .collect();

    let kept_blobs = |verdicts: &[(Reason, Option<Detail>)]| -> BTreeSet<&BlobId> {
        let kept = items.iter().zip(verdicts).filter(|(_, v)| v.0.keeps());
        kept.flat_map(|(item, _)| &item.blobs).collect()
    };
    let bytes = |blobs: &BTreeSet<&BlobId>| -> u64 { blobs.iter().map(|b| sizes[*b]).sum() };
    // Oldest first. The newest of each app stays whatever its size, or publishing something
    // large would remove the very thing that was just published.
    for index in (0..items.len()).rev() {
        if other + bytes(&kept_blobs(&verdicts)) <= policy.max_bytes() {
            break;
        }
        if matches!(verdicts[index].0, Reason::Newest | Reason::Recent) && items[index].rank > 0 {
            verdicts[index] = match items[index].used_lately {
                true => used_lately,
                false => (Reason::OverSize, None),
            };
        }
    }

    let kept = kept_blobs(&verdicts);
    // A file shared by several expired releases is counted once, for the first of them.
    let mut gone = kept.clone();
    let mut decisions = Vec::new();
    for (item, &(mut reason, mut detail)) in items.iter().zip(&verdicts) {
        if !reason.keeps() {
            if blocked {
                (reason, detail) = (Reason::InUse, Some(Detail::Blocked));
            } else if item.blobs.iter().all(|blob| kept.contains(blob)) {
                // It can still be run. Saying that it expires, again at every cleanup, would be
                // wrong.
                (reason, detail) = (Reason::InUse, Some(Detail::Shared));
            }
        }
        let frees = match reason.keeps() {
            true => 0,
            false => item
                .blobs
                .iter()
                .filter(|b| gone.insert(*b))
                .map(|b| sizes[b])
                .sum(),
        };
        decisions.push(Decision {
            release: item.release.clone(),
            keep: reason.keeps(),
            reason,
            detail,
            frees,
        });
    }
    decisions
}

/// What cleanup did, or would do.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Cleaned {
    pub dry_run: bool,
    pub policy: Policy,
    /// Releases that had files. Those that expired earlier are not repeated.
    pub releases: Vec<Decision>,
    /// Releases whose record can't be read. As long as there is one, nothing goes, see
    /// [`explain_blocked`]. Older servers don't say, and take the files of others all the same.
    #[serde(default)]
    pub blocked_by: Vec<ReleaseRef>,
    /// Bytes of files that no release refers to, from a crash for example, and of downloads that
    /// were broken off more than a day ago.
    pub unreferenced: u64,
    /// Without work in progress.
    pub total_before: u64,
    pub total_after: u64,
    /// What is kept needs more than the policy allows.
    pub over_limit: bool,
}

/// When an automatic cleanup is due.
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    /// This long after the last one, also if nothing new came in. Things get old by themselves.
    pub interval: Duration,
    /// Not before `policy.toml` is this old. A wrong number in it can be put right until then.
    /// Also the pause after a failed cleanup, and before a clock that looks wrong is believed.
    pub settle: Duration,
}

/// For so long a release stays after it was fetched or run, also if the policy says otherwise.
/// Somebody wanted it, and with automatic cleanup it would be gone again within seconds. Also how
/// long an unfinished download waits for its rest, and how long a store can be without a sign of
/// life before the clock is doubted.
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// How far two times are from each other, whichever is first. A time in the future is from a clock
/// that was wrong, and must not count as recent until then.
fn apart(a: Timestamp, b: Timestamp) -> Duration {
    a.duration_since(b).unsigned_abs()
}

/// What the clock says after waiting, for somebody who was told at `asked` that it is `now`.
fn later(now: Timestamp, asked: Instant) -> Timestamp {
    now.checked_add(asked.elapsed()).unwrap_or(now)
}

impl Default for Pace {
    fn default() -> Self {
        Pace {
            interval: Duration::from_secs(60 * 60),
            settle: Duration::from_secs(10 * 60),
        }
    }
}

/// The last cleanup that wasn't a dry run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastCleanup {
    pub at: Timestamp,
    /// Nobody asked for it.
    pub automatic: bool,
    /// How many releases lost their files.
    pub expired: usize,
    /// Bytes, with those that belonged to no release.
    pub freed: u64,
}

/// `cleanup.json` in the store.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct CleanupFile {
    last: Option<LastCleanup>,
    /// What was there when it had ended, to tell whether something came in since.
    contents: String,
    /// When the clock was doubted since then.
    looked: Option<Timestamp>,
}

const LAST_CLEANUP: &str = "cleanup.json";

/// Held for a whole cleanup, longer than the store lock.
struct Turn(File);

// For the same reason as that of the store lock.
impl Drop for Turn {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Clone, Copy)]
enum How<'a> {
    Asked {
        /// If it isn't that of the store.
        policy: Option<&'a Policy>,
        dry_run: bool,
    },
    Automatic(&'a Pace),
}

/// How much the store holds, in bytes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Usage {
    pub policy: Policy,
    /// Whether it cleans up by itself. Older servers don't, and don't say.
    #[serde(default)]
    pub automatic: bool,
    /// Whether a launcher may change these two there, see
    /// [`BuildServer::set_policy`](crate::server::BuildServer::set_policy). Only a build server
    /// says it. `None` from one means that its Rampe is too old for that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_policy: Option<bool>,
    /// `None` if there was none yet, or if an older server doesn't say.
    #[serde(default)]
    pub last_cleanup: Option<LastCleanup>,
    /// Like [`Cleaned::blocked_by`].
    #[serde(default)]
    pub blocked_by: Vec<ReleaseRef>,
    pub total: u64,
    /// Compressed payloads, as published or downloaded.
    pub payloads: u64,
    /// Unpacked builds.
    pub builds: u64,
    /// Output and files of runs, with the reports from other computers.
    pub runs: u64,
    /// The part of `runs` that is reports from other computers.
    #[serde(default)]
    pub reports: u64,
    /// Work in progress, unfinished downloads and what a crash left.
    pub temporary: u64,
    /// Files that are offered besides releases. Older servers don't say.
    #[serde(default)]
    pub downloads: u64,
    pub releases: Vec<ReleaseUsage>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseUsage {
    #[serde(flatten)]
    pub release: ReleaseRef,
    pub pinned: bool,
    pub in_use: bool,
    /// Packed and unpacked. Files shared with another release count for both.
    pub bytes: u64,
}

impl Usage {
    pub fn settings(&self) -> Settings {
        Settings {
            policy: self.policy,
            automatic: self.automatic,
        }
    }
}

impl Cleaned {
    pub fn expired(&self) -> impl Iterator<Item = &ReleaseRef> {
        self.releases.iter().filter(|d| !d.keep).map(|d| &d.release)
    }

    pub fn freed(&self) -> u64 {
        self.total_before.saturating_sub(self.total_after)
    }
}

impl Store {
    /// Changes `policy.toml` in one step. `change` gets what it says now, and nobody else can
    /// change it in between. Cleans nothing. Comments in the file are lost.
    pub fn change_settings(
        &self,
        change: impl FnOnce(&Settings) -> Result<Settings>,
    ) -> Result<Settings> {
        let lock = self.lock()?;
        let mut file = PolicyFile::read(self)?;
        let old = file.settings();
        let new = change(&old)?;
        if new != old {
            file.set(&new);
            let text = toml::to_string(&file)
                .map_err(|e| Error::invalid(format!("can't write the policy: {e}")))?;
            self.replace(&lock, &self.root().join(POLICY), text.as_bytes())?;
        }
        Ok(new)
    }

    /// Measures without holding the store lock, because that takes a while and others can ask for
    /// it over the network. So what changes meanwhile may be counted or not.
    pub fn usage(&self) -> Result<Usage> {
        let live = self.live_releases()?;
        let part = |name: &str| files::size(&self.root().join(name));
        let mut releases = Vec::new();
        let mut blocked_by = Vec::new();
        for release in self.release_refs()? {
            let payloads = match self.unchecked_record(&release) {
                Ok(record) => record.payloads,
                // It may have been removed just now.
                Err(_) if !self.release_dir(&release).exists() => continue,
                Err(_) => {
                    blocked_by.push(release.clone());
                    Vec::new()
                }
            };
            let blobs: BTreeSet<_> = payloads.iter().map(|p| &p.sha256).collect();
            releases.push(ReleaseUsage {
                pinned: self.is_pinned(&release),
                in_use: live.contains(&release),
                bytes: blobs.iter().map(|blob| self.payload_bytes(blob)).sum(),
                release,
            });
        }
        let lock = self.lock()?;
        for usage in &mut releases {
            usage.in_use |= self.is_leased(&lock, &usage.release)?;
        }
        drop(lock);
        let Settings { policy, automatic } = Settings::read(self)?;
        Ok(Usage {
            policy,
            automatic,
            remote_policy: None,
            last_cleanup: self.last_cleanup(),
            blocked_by,
            total: files::size(self.root()),
            payloads: part("blobs"),
            builds: part("builds"),
            runs: part("runs"),
            reports: self.report_bytes()?,
            temporary: part("tmp") + part("partial"),
            downloads: part("downloads"),
            releases,
        })
    }

    fn report_bytes(&self) -> Result<u64> {
        let reports = self.received_runs()?;
        Ok(reports.iter().map(|r| files::size(&self.run_dir(r))).sum())
    }

    fn payload_bytes(&self, blob: &BlobId) -> u64 {
        files::size(&self.blob_path(blob)) + files::size(&self.build_path(blob))
    }

    /// One that can't be read is as good as none. The next cleanup replaces it.
    fn cleanup_file(&self) -> CleanupFile {
        let bytes = files::read_small(&self.root().join(LAST_CLEANUP), 4096);
        let file = bytes.ok().and_then(|b| serde_json::from_slice(&b).ok());
        file.unwrap_or_default()
    }

    pub fn last_cleanup(&self) -> Option<LastCleanup> {
        self.cleanup_file().last
    }

    /// Changes when a release or a file of one comes or goes. Reads only names.
    fn contents(&self) -> Result<String> {
        let mut hash = Sha256::new();
        for release in self.release_refs()? {
            hash.update(format!("{}/{release}\n", release.source));
        }
        for dir in ["blobs", "builds"] {
            for name in files::names(&self.root().join(dir))? {
                hash.update(format!("{dir} {name}\n"));
            }
        }
        Ok(hex::encode(&hash.finalize()[..16]))
    }

    /// When `policy.toml` was written, and when it was put there. A file that is moved or copied
    /// here, or that a link leads to, can bring an old time along, but not both.
    fn policy_times(&self) -> Result<Vec<Timestamp>> {
        let path = self.root().join(POLICY);
        let mut times = Vec::new();
        for meta in [path.symlink_metadata(), path.metadata()] {
            let meta = meta.at(&path)?;
            let nanoseconds = i32::try_from(meta.ctime_nsec()).unwrap_or_default();
            times.extend(Timestamp::new(meta.ctime(), nanoseconds));
            times.extend(files::modified(&meta));
        }
        Ok(times)
    }

    /// Whether the store wants to be cleaned up by itself, and now: something came in since the
    /// last cleanup, or that was a while ago. Reads a few small files and names, so it is cheap to
    /// ask every few seconds.
    pub fn cleanup_due(&self, pace: &Pace, now: Timestamp) -> Result<bool> {
        self.is_due(&Settings::read(self)?, pace, now)
    }

    fn is_due(&self, settings: &Settings, pace: &Pace, now: Timestamp) -> Result<bool> {
        if !settings.automatic {
            return Ok(false);
        }
        let mut changed = self.policy_times()?.into_iter();
        if changed.any(|at| apart(now, at) < pace.settle) {
            return Ok(false);
        }
        let CleanupFile { last, contents, .. } = self.cleanup_file();
        let Some(last) = last else {
            return Ok(true);
        };
        Ok(apart(now, last.at) >= pace.interval || contents != self.contents()?)
    }

    /// With a clock that is wrong by a year everything looks old. One that says that nothing
    /// happened here for more than a day can be right, after a holiday, so it is asked a second
    /// time after a while. Most wrong clocks are put right by then. Fails when it finds this, so
    /// that somebody hears of it, and then says whether to go on waiting.
    fn doubts_clock(&self, lock: &StoreLock, pace: &Pace, now: Timestamp) -> Result<bool> {
        let file = self.cleanup_file();
        let known = self.policy_times()?.into_iter();
        let known = known.chain(file.last.as_ref().map(|last| last.at));
        let Some(nearest) = known.min_by_key(|at| apart(now, *at)) else {
            return Ok(false);
        };
        if apart(now, nearest) < DAY {
            return Ok(false);
        }
        // A look from later than now was one by a clock that has been changed since.
        if let Some(looked) = file.looked
            && looked <= now
        {
            return Ok(apart(now, looked) < pace.settle);
        }
        let looked = Some(now);
        self.remember(lock, &CleanupFile { looked, ..file })?;
        Err(Error::new(
            Kind::Busy,
            format!(
                "the clock of this computer says {}, and the last that is known here is from {}. It was off for that long or its clock is wrong, so nothing goes in the next {} minutes",
                now.strftime("%Y-%m-%d %H:%M UTC"),
                nearest.strftime("%Y-%m-%d %H:%M UTC"),
                pace.settle.as_secs().div_ceil(60)
            ),
        ))
    }

    /// Cleans up if that is [due](Store::cleanup_due), for whoever looks after the store while
    /// nobody asks. Does nothing while another process cleans up. `before` hears what is about to
    /// go and can prevent it with an error. It isn't called if nothing goes.
    ///
    /// Always keeps the newest release of each app, also if the policy says `keep_newest = 0`.
    /// Otherwise a release would go right after it was published.
    ///
    /// Can be called every few seconds. An error comes once: after it, this store and its clones
    /// do nothing for [`Pace::settle`], because every attempt reads the whole store. Another
    /// [`Store::open`] of the same directory doesn't know about that. Only when it can't tell
    /// whether a cleanup is due, which costs little, the error comes each time. The kind `Busy` is
    /// no failure: the clock looks wrong, and it waits before it believes it.
    pub fn clean_if_due(
        &self,
        pace: &Pace,
        now: Timestamp,
        before: &mut dyn FnMut(&Cleaned) -> Result<()>,
    ) -> Result<Option<Cleaned>> {
        if !self.cleanup_due(pace, now)? {
            return Ok(None);
        }
        let failed = || self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        if failed().is_some_and(|at| at.elapsed() < pace.settle) {
            return Ok(None);
        }
        let result = self.clean_in_turn(pace, now, before);
        *failed() = result.is_err().then(Instant::now);
        result
    }

    fn clean_in_turn(
        &self,
        pace: &Pace,
        now: Timestamp,
        before: &mut dyn FnMut(&Cleaned) -> Result<()>,
    ) -> Result<Option<Cleaned>> {
        let (path, file) = self.turn_file()?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e).at(&path),
        }
        let _turn = Turn(file);
        self.apply(How::Automatic(pace), now, before)
    }

    fn turn_file(&self) -> Result<(PathBuf, File)> {
        let path = self.root().join("cleanup.lock");
        let file = files::lock_file(&path)?;
        Ok((path, file))
    }

    /// Applies the store's own policy, as it is when the cleanup begins. If another cleanup is
    /// under way, waits for its end first, and the policy can change until then.
    pub fn clean_by_policy(&self, now: Timestamp, dry_run: bool) -> Result<Cleaned> {
        self.clean_as_asked(None, now, dry_run)
    }

    /// Applies this policy, whatever that of the store says. For what `policy.toml` says, use
    /// [`clean_by_policy`](Store::clean_by_policy): a policy that was read before can be an old one
    /// when it is this cleanup's turn. A dry run decides the same and changes nothing.
    pub fn clean(&self, policy: &Policy, now: Timestamp, dry_run: bool) -> Result<Cleaned> {
        self.clean_as_asked(Some(policy), now, dry_run)
    }

    fn clean_as_asked(
        &self,
        policy: Option<&Policy>,
        now: Timestamp,
        dry_run: bool,
    ) -> Result<Cleaned> {
        let asked = Instant::now();
        let mut turn = None;
        if !dry_run {
            let (path, file) = self.turn_file()?;
            file.lock().at(&path)?;
            turn = Some(Turn(file));
        }
        let how = How::Asked { policy, dry_run };
        let cleaned = self.apply(how, later(now, asked), &mut |_| Ok(()))?;
        drop(turn);
        cleaned.ok_or_else(|| Error::invalid("a cleanup that was asked for didn't happen"))
    }

    /// Only an automatic cleanup can find, when it is its turn, that it isn't wanted any more.
    fn apply(
        &self,
        how: How<'_>,
        now: Timestamp,
        before: &mut dyn FnMut(&Cleaned) -> Result<()>,
    ) -> Result<Option<Cleaned>> {
        let asked = Instant::now();
        let lock = self.lock()?;
        let now = later(now, asked);
        // Not before the lock is held. Whoever changes the policy needs it too, so from here on it
        // can't change any more.
        let (policy, dry_run) = match how {
            How::Asked { policy, dry_run } => match policy {
                Some(policy) => (*policy, dry_run),
                None => (Policy::read(self)?, dry_run),
            },
            How::Automatic(pace) => {
                let Settings { mut policy, .. } = match Settings::read(self)? {
                    settings if self.is_due(&settings, pace, now)? => settings,
                    _ => return Ok(None),
                };
                if self.doubts_clock(&lock, pace, now)? {
                    return Ok(None);
                }
                policy.keep_newest = policy.keep_newest.max(1);
                (policy, false)
            }
        };
        if !dry_run {
            self.sweep(&lock)?;
            self.settle_lost_runs(&lock)?;
        }

        // The signature doesn't matter for bookkeeping: a changed record can at worst change how
        // long files stay. An unreadable one hides which files it needs. It can be from a newer
        // Rampe that names them in another way, so nothing in it is good for guessing either.
        // Until it can be read or is gone, no payload is touched.
        let mut readable = Vec::new();
        let mut unreadable = Vec::new();
        for release in self.release_refs()? {
            match self.unchecked_record(&release) {
                Ok(record) => readable.push((release, record)),
                Err(_) => unreadable.push(release),
            }
        }
        readable.sort_by(|(a, x), (b, y)| (y.created, b).cmp(&(x.created, a)));
        let live = self.live_releases()?;
        let mut ranks: BTreeMap<_, usize> = BTreeMap::new();
        let mut items = Vec::new();
        let mut referenced = BTreeSet::new();
        for (release, record) in readable {
            let next = ranks
                .entry((release.source.clone(), release.app.clone()))
                .or_default();
            let rank = *next;
            *next += 1;
            let mut blobs: BTreeSet<_> = record.payloads.into_iter().map(|p| p.sha256).collect();
            referenced.extend(blobs.iter().cloned());
            blobs.retain(|blob| self.has_payload(blob));
            if !blobs.is_empty() {
                items.push(Item {
                    created: record.created,
                    rank,
                    pinned: self.is_pinned(&release),
                    in_use: live.contains(&release) || self.is_leased(&lock, &release)?,
                    used_lately: self
                        .last_used(&release)
                        .is_some_and(|at| apart(now, at) < DAY),
                    release,
                    blobs,
                });
            }
        }

        let sizes: BTreeMap<BlobId, u64> = referenced
            .iter()
            .map(|blob| (blob.clone(), self.payload_bytes(blob)))
            .collect();
        let orphans = match unreadable.is_empty() {
            true => self.payloads_except(&referenced)?,
            false => BTreeSet::new(),
        };
        let unfinished = self.abandoned_downloads(now)?;
        let orphaned: u64 = orphans.iter().map(|b| self.payload_bytes(b)).sum();
        let broken_off: u64 = unfinished.iter().map(|path| files::size(path)).sum();
        // Work in progress comes and goes, and what it leaves for good is counted then. If it
        // counted here, a report on its way or a build being packed would make releases go. The
        // same for what another cleanup is still deleting.
        let names = files::names(self.root())?;
        let lasting = names
            .iter()
            .filter(|n| !matches!(n.as_str(), "tmp" | "partial"));
        let lasting: u64 = lasting.map(|n| files::size(&self.root().join(n))).sum();
        let known: u64 = sizes.values().sum();
        let reports = self.report_bytes()?;
        let other = lasting.saturating_sub(known + orphaned + reports);
        let blocked = !unreadable.is_empty();
        let mut releases = plan(&policy, now, &mut items, &sizes, other, blocked);

        let removed: BTreeSet<_> = releases
            .iter()
            .filter(|d| !d.keep)
            .map(|d| &d.release)
            .collect();
        let (gone, kept): (Vec<&Item>, Vec<&Item>) =
            items.iter().partition(|i| removed.contains(&i.release));
        let mut gone: BTreeSet<&BlobId> = gone.iter().flat_map(|i| &i.blobs).collect();
        for item in kept {
            gone.retain(|blob| !item.blobs.contains(*blob));
        }
        let unreferenced = orphaned + broken_off;
        let freed: u64 = gone.iter().map(|b| sizes[*b]).sum::<u64>() + unreferenced;
        releases.extend(unreadable.iter().map(|release| Decision {
            release: release.clone(),
            keep: true,
            reason: Reason::Unreadable,
            detail: None,
            frees: 0,
        }));
        let total_before = lasting + broken_off;
        let total_after = total_before.saturating_sub(freed);
        let cleaned = Cleaned {
            dry_run,
            policy,
            releases,
            blocked_by: unreadable,
            unreferenced,
            total_before,
            total_after,
            over_limit: total_after.saturating_sub(reports) > policy.max_bytes(),
        };
        if dry_run {
            return Ok(Some(cleaned));
        }

        if !(gone.is_empty() && orphans.is_empty() && unfinished.is_empty()) {
            before(&cleaned)?;
        }
        let workspace = self.workspace(&lock)?;
        for blob in gone.iter().copied().chain(&orphans) {
            self.discard_payload(&lock, &workspace, blob)?;
        }
        for path in &unfinished {
            workspace.discard(path)?;
        }
        // What comes in from here on is new to this cleanup.
        let contents = self.contents()?;
        // Deleting many files takes a while. They are out of the way already.
        drop(lock);
        drop(workspace);
        let last = LastCleanup {
            at: now,
            automatic: matches!(how, How::Automatic(_)),
            expired: cleaned.expired().count(),
            freed,
        };
        let file = CleanupFile {
            last: Some(last),
            contents,
            looked: None,
        };
        self.lock()
            .and_then(|lock| self.remember(&lock, &file))
            .map_err(|e| {
                let why = "the cleanup is done, but that couldn't be written down";
                Error::new(e.kind, format!("{why}: {e}"))
            })?;
        Ok(Some(cleaned))
    }

    fn remember(&self, lock: &StoreLock, file: &CleanupFile) -> Result<()> {
        let bytes = serde_json::to_vec(file)
            .map_err(|e| Error::invalid(format!("can't write {LAST_CLEANUP}: {e}")))?;
        self.replace(lock, &self.root().join(LAST_CLEANUP), &bytes)
    }

    /// Partly downloaded files that nobody has worked on for a day. Until then somebody may want
    /// to go on with a download that was stopped.
    fn abandoned_downloads(&self, now: Timestamp) -> Result<Vec<PathBuf>> {
        let mut found = Vec::new();
        for name in files::names(&self.partial_dir())? {
            let path = self.partial_dir().join(name);
            let written = path.metadata().ok().and_then(|meta| files::modified(&meta));
            if !files::is_locked(&path)? && written.is_none_or(|at| apart(now, at) >= DAY) {
                found.push(path);
            }
        }
        Ok(found)
    }

    fn payloads_except(&self, referenced: &BTreeSet<BlobId>) -> Result<BTreeSet<BlobId>> {
        let mut found = BTreeSet::new();
        let blobs = |name: &str| files::names(&self.root().join(Path::new(name)));
        for name in blobs("blobs")?.into_iter().chain(blobs("builds")?) {
            if let Ok(blob) = name.parse()
                && !referenced.contains(&blob)
            {
                found.insert(blob);
            }
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1_000_000;

    fn blob(number: u8) -> BlobId {
        format!("{number:064x}").parse().unwrap()
    }

    /// Releases r0 (newest), r1, … of one app, ten days apart and 10 MB each.
    fn items(count: u8) -> Vec<Item> {
        let item = |n: u8| Item {
            release: ReleaseRef {
                source: "local".parse().unwrap(),
                app: "demo".parse().unwrap(),
                release: format!("r{n}").parse().unwrap(),
            },
            created: now() - SignedDuration::from_hours(240 * i64::from(n)),
            rank: n.into(),
            pinned: false,
            in_use: false,
            used_lately: false,
            blobs: BTreeSet::from([blob(n)]),
        };
        (0..count).map(item).collect()
    }

    fn now() -> Timestamp {
        "2026-06-01T00:00:00Z".parse().unwrap()
    }

    fn policy(keep_newest: usize, keep_days: u32, max_total_mb: u64) -> Policy {
        Policy {
            keep_newest,
            keep_days,
            max_total_mb,
            ..Policy::default()
        }
    }

    fn plan_for(policy: Policy, mut items: Vec<Item>, blocked: bool) -> Vec<Decision> {
        let sizes = (0..20).map(|n| (blob(n), 10 * MB)).collect();
        plan(&policy, now(), &mut items, &sizes, 0, blocked)
    }

    fn decide(policy: Policy, items: Vec<Item>) -> Vec<(Reason, u64)> {
        let decisions = plan_for(policy, items, false);
        decisions.iter().map(|d| (d.reason, d.frees / MB)).collect()
    }

    fn details(decisions: &[Decision]) -> Vec<Option<Detail>> {
        decisions.iter().map(|d| d.detail).collect()
    }

    use Reason::*;

    #[test]
    fn keeps_the_newest_and_the_recent() {
        let decided = decide(policy(1, 15, 1000), items(4));
        assert_eq!(decided, [(Newest, 0), (Recent, 0), (Old, 10), (Old, 10)]);
    }

    #[test]
    fn pins_and_use_win() {
        let mut items = items(4);
        items[2].pinned = true;
        items[3].in_use = true;
        let decided = decide(policy(1, 0, 0), items);
        assert_eq!(decided, [(Newest, 0), (Old, 10), (Pinned, 0), (InUse, 0)]);
    }

    #[test]
    fn size_takes_the_oldest_but_never_the_newest() {
        let decided = decide(policy(4, 0, 25), items(4));
        let expected = [(Newest, 0), (Newest, 0), (OverSize, 10), (OverSize, 10)];
        assert_eq!(decided, expected);
        assert_eq!(decide(policy(4, 0, 1), items(1)), [(Newest, 0)]);
    }

    #[test]
    fn shared_files_stay_with_the_release_that_keeps_them() {
        let mut shared = items(3);
        shared[1].blobs = shared[0].blobs.clone();
        let decided = decide(policy(1, 0, 1000), shared.clone());
        assert_eq!(decided, [(Newest, 0), (InUse, 0), (Old, 10)]);
        let decided = plan_for(policy(1, 0, 1000), shared.clone(), false);
        assert_eq!(details(&decided), [None, Some(Detail::Shared), None]);
        // One of two files goes, so it does lose something.
        shared[1].blobs.insert(blob(9));
        let decided = decide(policy(1, 0, 1000), shared);
        assert_eq!(decided, [(Newest, 0), (Old, 10), (Old, 10)]);

        let mut both_go = items(3);
        both_go[1].blobs = both_go[2].blobs.clone();
        let decided = decide(policy(1, 0, 1000), both_go);
        assert_eq!(decided, [(Newest, 0), (Old, 10), (Old, 0)]);
    }

    #[test]
    fn what_was_used_lately_stays_whatever_its_age_and_size() {
        let mut items = items(4);
        items[1].used_lately = true;
        items[3].used_lately = true;
        let lately = Some(Detail::UsedLately);
        let decided = plan_for(policy(1, 0, 1000), items.clone(), false);
        assert_eq!(details(&decided), [None, lately, None, lately]);
        let keep: Vec<_> = decided.iter().map(|d| d.keep).collect();
        assert_eq!(keep, [true, true, false, true]);
        let decided = plan_for(policy(4, 0, 1), items.clone(), false);
        assert_eq!(details(&decided), [None, lately, None, lately]);
        assert_eq!(decided[2].reason, OverSize);
        // Nothing is said about it where it stays anyway.
        let decided = plan_for(policy(4, 0, 1000), items, false);
        assert_eq!(details(&decided), [None; 4]);
    }

    #[test]
    fn nothing_goes_while_a_record_cannot_be_read() {
        let decided = plan_for(policy(1, 0, 1), items(3), true);
        let blocked = Some(Detail::Blocked);
        assert_eq!(details(&decided), [None, blocked, blocked]);
        assert!(decided.iter().all(|d| d.keep && d.frees == 0));
    }

    #[test]
    fn older_and_newer_rampes_understand_a_decision() {
        let mut items = items(2);
        items[1].used_lately = true;
        let decided = plan_for(policy(1, 0, 1000), items, false);
        let mut json = serde_json::to_value(&decided[1]).unwrap();
        // The reasons that the first Rampe knew.
        assert_eq!(json["reason"], "in-use");
        assert_eq!(json["detail"], "used-lately");
        json["detail"] = "surprise".into();
        let read: Decision = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(read.detail, Some(Detail::Other));
        json.as_object_mut().unwrap().remove("detail");
        let read: Decision = serde_json::from_value(json).unwrap();
        assert_eq!(read.detail, None);
        let plain = serde_json::to_value(&decided[0]).unwrap();
        assert!(plain.get("detail").is_none());
    }
}
