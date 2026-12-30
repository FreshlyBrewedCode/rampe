//! What to keep and what to remove.
//!
//! Expiring a release removes its payload files. Its record and the reports of its runs stay.
//! A file goes only when no kept release refers to it.
//!
//! A release that names a branch can need a compiled file from the build of an earlier one, see
//! [`Note`]. As long as such a release is kept, so is that build.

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
use crate::made::MADE_HERE;
use crate::model::{BlobId, ReleaseRecord, Target, size_text};
use crate::publish::Note;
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
    /// Without work in progress and without runs, those of this computer and the reports from
    /// others. Releases don't have to make room for what no cleanup removes, or for what somebody
    /// else sends.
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

    /// What the next cleanup goes by. One that nobody asks for always keeps the newest release of
    /// each app, also if the policy says `keep_newest = 0`. Otherwise a release would go right
    /// after it was published.
    pub(crate) fn applied(&self) -> Policy {
        let mut policy = self.policy;
        if self.automatic {
            policy.keep_newest = policy.keep_newest.max(1);
        }
        policy
    }
}

/// Whether something new fits below the size limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Room {
    Enough,
    /// If an automatic cleanup makes room first.
    AfterCleanup,
    Missing,
}

impl Policy {
    pub fn read(store: &Store) -> Result<Self> {
        Settings::read(store).map(|settings| settings.policy)
    }

    /// The same with room for so many bytes more, if there can be that.
    fn with_room_for(&self, bytes: u64) -> Option<Policy> {
        let max_total_mb = self.max_total_mb.checked_sub(bytes.div_ceil(1_000_000))?;
        Some(Policy {
            max_total_mb,
            ..*self
        })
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
    /// A release that stays is opened as a branch, and takes compiled files from its build.
    Needed,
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
            Detail::Needed => "a release that stays takes compiled files from it",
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

/// One release that has files in the store, or needs those of another one.
#[derive(Clone, Debug)]
struct Item {
    release: ReleaseRef,
    created: Timestamp,
    /// Its place among the releases of its app, 0 is the newest. One that has builds is counted
    /// only among those that have some, so that a branch that is published often pushes none out.
    rank: usize,
    pinned: bool,
    in_use: bool,
    used_lately: bool,
    /// Those that are here.
    blobs: BTreeSet<BlobId>,
    /// The builds of other releases that are here and have compiled files for its branch.
    borrowed: BTreeSet<BlobId>,
    /// It never had any files.
    only_branch: bool,
    /// None of its builds are, and nothing that was built here. What is left of it is its source.
    builds_gone: bool,
}

impl Item {
    /// All that has to be here as long as it stays.
    fn needs(&self) -> impl Iterator<Item = &BlobId> {
        self.blobs.iter().chain(&self.borrowed)
    }

    /// Whether something else than the policy keeps it. Those are no reason for another one to go,
    /// or running an old release would remove newer ones that nobody has tried yet.
    ///
    /// The newest of an app isn't among them, unless the policy keeps none: that one stays anyway,
    /// and has always counted.
    fn is_held(&self, by_policy: Reason) -> bool {
        (self.pinned || self.in_use || self.used_lately)
            && (self.rank > 0 || by_policy == Reason::Old)
    }
}

/// Decides about every release. `sizes` has the bytes behind each blob, packed and unpacked, and
/// `other` what else counts towards the size. If it is `blocked`, nothing goes. Sorts the items, newest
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
    let by_policy = |item: &Item| {
        if item.rank < policy.keep_newest {
            Reason::Newest
        } else if now.duration_since(item.created) < young {
            Reason::Recent
        } else {
            Reason::Old
        }
    };
    let mut verdicts: Vec<(Reason, Option<Detail>)> = items
        .iter()
        .map(|item| match by_policy(item) {
            _ if item.pinned => (Reason::Pinned, None),
            _ if item.in_use => (Reason::InUse, None),
            Reason::Old if item.used_lately => (Reason::InUse, Some(Detail::UsedLately)),
            reason => (reason, None),
        })
        .collect();

    let held: Vec<bool> = items.iter().map(|i| i.is_held(by_policy(i))).collect();
    let held_blobs: BTreeSet<&BlobId> = items
        .iter()
        .zip(&held)
        .filter(|(_, held)| **held)
        .flat_map(|(item, _)| item.needs())
        .collect();
    let kept_blobs = |verdicts: &[(Reason, Option<Detail>)]| -> BTreeSet<&BlobId> {
        let kept = items.iter().zip(verdicts).filter(|(_, v)| v.0.keeps());
        kept.flat_map(|(item, _)| item.needs()).collect()
    };
    let bytes = |blobs: &BTreeSet<&BlobId>| -> u64 { blobs.iter().map(|b| sizes[*b]).sum() };
    // Oldest first. The newest of each app stays whatever its size, or publishing something
    // large would remove the very thing that was just published.
    for index in (0..items.len()).rev() {
        let mut counted = kept_blobs(&verdicts);
        counted.retain(|blob| !held_blobs.contains(blob));
        if other + bytes(&counted) <= policy.max_bytes() {
            break;
        }
        if matches!(verdicts[index].0, Reason::Newest | Reason::Recent)
            && items[index].rank > 0
            && !held[index]
        {
            verdicts[index] = (Reason::OverSize, None);
        }
    }

    let kept = kept_blobs(&verdicts);
    if other + bytes(&kept) > policy.max_bytes() {
        // These would have been asked to go too.
        for (index, item) in items.iter().enumerate() {
            let has_other_reason = item.pinned || item.in_use;
            if held[index] && !has_other_reason {
                verdicts[index] = (Reason::InUse, Some(Detail::UsedLately));
            }
        }
    }
    let stay = items.iter().zip(&verdicts).filter(|(_, v)| v.0.keeps());
    let owned: BTreeSet<&BlobId> = stay.flat_map(|(item, _)| &item.blobs).collect();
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
                let is_shared = item.blobs.iter().all(|blob| owned.contains(blob));
                let why = if is_shared {
                    Detail::Shared
                } else {
                    Detail::Needed
                };
                (reason, detail) = (Reason::InUse, Some(why));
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

/// How far a store is over `max_total_mb`, and what keeps it there. All in bytes. Each file counts
/// for the first of these that applies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverLimit {
    pub limit: u64,
    /// So much more than that there is.
    pub by: u64,
    /// What a cleanup now would free. Zero after one.
    pub goes: u64,
    pub pinned: u64,
    pub in_use: u64,
    /// The newest release of each app, and the builds that newer releases without one need.
    pub newest: u64,
    /// Fetched or run in the last 24 hours.
    pub used_lately: u64,
    /// Would go if there were no record that can't be read.
    pub blocked: u64,
    /// Files offered for download, records and whatever else isn't a release's file.
    pub other: u64,
}

impl OverLimit {
    /// How it is after a cleanup with these `decisions`, one for each of the `items`. `other` is
    /// what counts besides their files.
    fn measure(
        policy: &Policy,
        items: &[Item],
        decisions: &[Decision],
        sizes: &BTreeMap<BlobId, u64>,
        other: u64,
    ) -> Option<Self> {
        // By the first that applies. The last is what the limit has room for.
        let part = |item: &Item, decision: &Decision| match decision.detail {
            _ if item.pinned => 0,
            _ if item.in_use => 1,
            Some(Detail::UsedLately) => 3,
            Some(Detail::Blocked) => 4,
            Some(Detail::Needed) => 2,
            _ if item.rank == 0 => 2,
            _ => 5,
        };
        let mut kept: Vec<_> = items
            .iter()
            .zip(decisions)
            .filter(|(_, decision)| decision.keep)
            .map(|(item, decision)| (part(item, decision), item))
            .collect();
        kept.sort_by_key(|(part, _)| *part);
        let mut bytes = [0; 6];
        let mut seen = BTreeSet::new();
        for (part, item) in kept {
            let new = item.blobs.iter().filter(|blob| seen.insert(*blob));
            bytes[part] += new.map(|blob| sizes[blob]).sum::<u64>();
        }
        let limit = policy.max_bytes();
        let by = (other + bytes.iter().sum::<u64>()).saturating_sub(limit);
        let [pinned, in_use, newest, used_lately, blocked, _] = bytes;
        (by > 0).then_some(OverLimit {
            limit,
            by,
            goes: 0,
            pinned,
            in_use,
            newest,
            used_lately,
            blocked,
            other,
        })
    }

    /// In a sentence or two, for somebody who wonders why it doesn't get smaller.
    pub fn explain(&self) -> String {
        let mut text = format!(
            "the store is {} over its limit of {}",
            size_text(self.by),
            size_text(self.limit)
        );
        if self.goes > 0 {
            text.push_str(&format!(". A cleanup frees {}", size_text(self.goes)));
        }
        if self.goes >= self.by {
            return text;
        }
        let mut parts = vec![
            (self.pinned, "are pinned"),
            (self.in_use, "are running or being prepared"),
            (self.used_lately, "were fetched or run in the last 24 hours"),
            (self.blocked, "stay while a record can't be read"),
        ];
        parts.retain(|(bytes, _)| *bytes > 0);
        // They have room inside the limit unless they are larger than all of it.
        if parts.is_empty() || self.newest + self.other > self.limit {
            parts.push((self.newest, "are the newest of their app"));
            parts.push((self.other, "are downloads and other files besides releases"));
            parts.retain(|(bytes, _)| *bytes > 0);
        }
        let parts: Vec<_> = parts
            .iter()
            .map(|(bytes, what)| format!("{} {what}", size_text(*bytes)))
            .collect();
        if !parts.is_empty() {
            text.push_str(&format!(". Nothing more goes: {}", parts.join(", ")));
        }
        text
    }
}

const RUNS: &str = "runs";

/// What `max_total_mb` is about. Nothing removes runs, so counting them would let releases go for
/// good.
fn counted(parts: &BTreeMap<String, u64>) -> u64 {
    let counted = parts.iter().filter(|(name, _)| *name != RUNS);
    counted.map(|(_, bytes)| bytes).sum()
}

/// What a store holds, as far as it matters for a cleanup.
struct Survey {
    /// Each whose record can be read, also without files.
    releases: Vec<Item>,
    unreadable: Vec<ReleaseRef>,
    /// The bytes behind each blob of the releases, packed and unpacked.
    sizes: BTreeMap<BlobId, u64>,
    /// Payloads that belong to no release. None are known while a record can't be read.
    orphans: BTreeSet<BlobId>,
    orphaned: u64,
    /// The bytes of everything in the store, by its name there. Without work in progress.
    parts: BTreeMap<String, u64>,
    /// What counts towards the size besides `sizes` and `orphaned`.
    other: u64,
}

struct Planned {
    /// The releases with files, newest first.
    items: Vec<Item>,
    /// One for each of them.
    decisions: Vec<Decision>,
    gone: BTreeSet<BlobId>,
}

impl Survey {
    fn plan(&self, policy: &Policy, now: Timestamp) -> Planned {
        // Also those that only need files of others. They keep them, and nothing is said of them.
        let with_files = self.releases.iter();
        let with_files = with_files.filter(|item| item.needs().next().is_some());
        let mut items: Vec<Item> = with_files.cloned().collect();
        let blocked = !self.unreadable.is_empty();
        let decisions = plan(policy, now, &mut items, &self.sizes, self.other, blocked);
        // Many releases have the same source. One that has lost its builds has expired, also while
        // a newer one keeps that source here, and isn't told of again at every cleanup.
        let (items, decisions): (Vec<_>, Vec<_>) = items
            .into_iter()
            .zip(decisions)
            .filter(|(item, decision)| !item.builds_gone || decision.detail != Some(Detail::Shared))
            .unzip();
        let mut gone = BTreeSet::new();
        let mut kept = BTreeSet::new();
        for (item, decision) in items.iter().zip(&decisions) {
            match decision.keep {
                true => kept.extend(item.needs().cloned()),
                false => gone.extend(item.blobs.iter().cloned()),
            }
        }
        gone.retain(|blob| !kept.contains(blob));
        let (items, decisions) = items
            .into_iter()
            .zip(decisions)
            .filter(|(item, _)| !item.blobs.is_empty())
            .unzip();
        Planned {
            items,
            decisions,
            gone,
        }
    }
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
    /// The same in detail. Older servers don't say.
    #[serde(default)]
    pub over: Option<OverLimit>,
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
    Automatic {
        pace: &'a Pace,
        /// For so many bytes that are about to come in, whether or not it is due.
        room: Option<u64>,
    },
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
    /// Whether it is larger than its policy allows, and why. Older servers don't say.
    #[serde(default)]
    pub over: Option<OverLimit>,
    pub total: u64,
    /// Compressed payloads, as published or downloaded.
    pub payloads: u64,
    /// Unpacked builds.
    pub builds: u64,
    /// What was built there from source. Older servers don't say, and count it only in `total`.
    #[serde(default)]
    pub made_here: u64,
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
    /// It never had files, because it is opened as a branch. Older servers know no such release.
    #[serde(default)]
    pub only_branch: bool,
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
        // One that says that it is off means the same, but an older Rampe refuses it.
        if new != old || (!new.automatic && file.automatic.is_some()) {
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
        let now = Timestamp::now();
        let mut survey = self.survey(now)?;
        let lock = self.lock()?;
        self.add_leases(&lock, &mut survey)?;
        let mut releases = Vec::new();
        for item in &survey.releases {
            releases.push(ReleaseUsage {
                release: item.release.clone(),
                pinned: item.pinned,
                in_use: item.in_use,
                bytes: item.blobs.iter().map(|blob| survey.sizes[blob]).sum(),
                only_branch: item.only_branch,
            });
        }
        // They count as nothing, because nobody knows what they need.
        for release in &survey.unreadable {
            releases.push(ReleaseUsage {
                pinned: self.is_pinned(release),
                in_use: self.is_leased(&lock, release)?,
                bytes: 0,
                only_branch: false,
                release: release.clone(),
            });
        }
        drop(lock);
        releases.sort_by(|a, b| a.release.cmp(&b.release));

        let settings = Settings::read(self)?;
        let policy = settings.applied();
        let planned = survey.plan(&policy, now);
        let over = OverLimit::measure(
            &policy,
            &planned.items,
            &planned.decisions,
            &survey.sizes,
            survey.other,
        );
        let goes = planned.gone.iter().map(|b| survey.sizes[b]).sum::<u64>() + survey.orphaned;
        // Over the limit now, whether or not it still is after the next cleanup.
        let limit = policy.max_bytes();
        let by = counted(&survey.parts).saturating_sub(limit);
        let over = (by > 0).then(|| OverLimit {
            limit,
            by,
            goes,
            ..over.unwrap_or_default()
        });
        let size = |name: &str| survey.parts.get(name).copied().unwrap_or_default();
        let part = |name: &str| files::size(&self.root().join(name));
        let temporary = part("tmp") + part("partial");
        Ok(Usage {
            policy: settings.policy,
            automatic: settings.automatic,
            remote_policy: None,
            last_cleanup: self.last_cleanup(),
            blocked_by: survey.unreadable.clone(),
            over,
            total: survey.parts.values().sum::<u64>() + temporary,
            payloads: size("blobs"),
            builds: size("builds"),
            made_here: size(MADE_HERE),
            runs: size(RUNS),
            reports: self.report_bytes()?,
            temporary,
            downloads: size("downloads"),
            releases,
        })
    }

    /// Looks at everything that a cleanup decides by. Only leases need the store lock, see
    /// [`add_leases`](Store::add_leases). Without it, what goes meanwhile may be counted or not.
    fn survey(&self, now: Timestamp) -> Result<Survey> {
        // The signature doesn't matter for bookkeeping: a changed record can at worst change how
        // long files stay. An unreadable one hides which files it needs. It can be from a newer
        // Rampe that names them in another way, so nothing in it is good for guessing either.
        // Until it can be read or is gone, no payload is touched.
        let mut readable = Vec::new();
        let mut unreadable = Vec::new();
        for release in self.release_refs()? {
            match self.unchecked_record(&release) {
                Ok(record) => readable.push((release, record)),
                // Removed since the names were read.
                Err(_) if !self.release_dir(&release).exists() => {}
                Err(_) => unreadable.push(release),
            }
        }
        readable.sort_by(|(a, x), (b, y)| (y.created, b).cmp(&(x.created, a)));
        let live = self.live_releases()?;
        let mut ranks: BTreeMap<_, (usize, usize)> = BTreeMap::new();
        let mut releases = Vec::new();
        let mut referenced = BTreeSet::new();
        for (release, record) in &readable {
            let (all, built) = ranks
                .entry((release.source.clone(), release.app.clone()))
                .or_default();
            let rank = if record.is_only_branch() {
                *all
            } else {
                *built
            };
            *all += 1;
            *built += usize::from(!record.is_only_branch());
            let made = self.made_id(&release.source, record, &Target::current());
            let builds_gone = !record.builds().any(|p| self.has_payload(&p.sha256))
                && !made.is_some_and(|id| self.made_path(&id).exists());
            let mut blobs = self.files_of(release, record);
            referenced.extend(blobs.iter().cloned());
            blobs.retain(|blob| self.has_any(blob));
            releases.push(Item {
                created: record.created,
                rank,
                pinned: self.is_pinned(release),
                in_use: live.contains(release),
                used_lately: self
                    .last_used(release)
                    .is_some_and(|at| apart(now, at) < DAY),
                release: release.clone(),
                blobs,
                borrowed: BTreeSet::new(),
                only_branch: record.is_only_branch(),
                builds_gone,
            });
        }

        self.borrow(&readable, &mut releases);

        let sizes: BTreeMap<BlobId, u64> = referenced
            .iter()
            .map(|blob| (blob.clone(), self.payload_bytes(blob)))
            .collect();
        let orphans = match unreadable.is_empty() {
            true => self.payloads_except(&referenced)?,
            false => BTreeSet::new(),
        };
        let orphaned: u64 = orphans.iter().map(|b| self.payload_bytes(b)).sum();
        let mut survey = Survey {
            releases,
            unreadable,
            sizes,
            orphans,
            orphaned,
            parts: self.parts()?,
            other: 0,
        };
        let known: u64 = survey.sizes.values().sum();
        survey.other = counted(&survey.parts).saturating_sub(known + orphaned);
        Ok(survey)
    }

    /// Finds the builds that releases published here need for their branches. A release that came
    /// from somewhere else can get such a build from there again.
    fn borrow(&self, readable: &[(ReleaseRef, ReleaseRecord)], items: &mut [Item]) {
        let is_local = |release: &ReleaseRef| release.source.as_str() == Self::LOCAL;
        let local = readable.iter().enumerate();
        let local: Vec<_> = local
            .filter(|(_, (release, _))| is_local(release))
            .map(|(index, (release, record))| {
                let note = record.checkout.is_some().then(|| self.note_of(release));
                (index, release, record, note)
            })
            .collect();
        // The build of a release for a platform, if it can still be downloaded.
        let build = |record: &ReleaseRecord, target: &Target| {
            let build = record.build(target).map(|p| p.sha256.clone());
            build.filter(|blob| self.has_file(blob))
        };
        let mut all = Vec::new();
        for (index, release, record, note) in &local {
            let of_app = || {
                local
                    .iter()
                    .filter(|(_, other, ..)| other.app == release.app)
            };
            let files = match note {
                None => continue,
                Some(Some(Note { files })) => files,
                // Nobody can say any more what it needs, so all of them stay with it.
                Some(None) if record.is_only_branch() => {
                    let builds = of_app().flat_map(|(_, _, other, _)| other.builds());
                    let builds = builds.map(|p| p.sha256.clone());
                    all.push((*index, builds.filter(|b| self.has_file(b)).collect()));
                    continue;
                }
                Some(None) => continue,
            };
            let mut borrowed = BTreeSet::new();
            for file in files {
                let Some(named) = &file.release else { continue };
                let has_it = |other: &ReleaseRef, note: &Option<Option<Note>>| {
                    let own = note.iter().flatten().flat_map(|note| &note.files);
                    let mut own = own.filter(|f| f.release.is_none());
                    other.release == *named
                        || own.any(|f| f.target == file.target && f.key == file.key)
                };
                let found = of_app().filter(|(_, other, _, note)| has_it(other, note));
                let found = found.filter_map(|(index, _, other, _)| {
                    let item = &items[*index];
                    let goes_later = item.pinned || item.in_use;
                    Some(((!goes_later, *index), build(other, &file.target)?))
                });
                // They are in order, the newest first.
                borrowed.extend(found.min_by_key(|(order, _)| *order).map(|(_, blob)| blob));
            }
            all.push((*index, borrowed));
        }
        for (index, borrowed) in all {
            items[index].borrowed = borrowed;
        }
    }

    fn add_leases(&self, lock: &StoreLock, survey: &mut Survey) -> Result<()> {
        for item in &mut survey.releases {
            item.in_use = item.in_use || self.is_leased(lock, &item.release)?;
        }
        Ok(())
    }

    fn report_bytes(&self) -> Result<u64> {
        let reports = self.received_runs()?;
        Ok(reports.iter().map(|r| files::size(&self.run_dir(r))).sum())
    }

    fn payload_bytes(&self, blob: &BlobId) -> u64 {
        let paths = [
            self.blob_path(blob),
            self.build_path(blob),
            self.made_path(blob),
        ];
        paths.iter().map(|path| files::size(path)).sum()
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
        for dir in ["blobs", "builds", MADE_HERE] {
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

    /// Whether something may go without anybody asking.
    fn is_allowed(&self, settings: &Settings, pace: &Pace, now: Timestamp) -> Result<bool> {
        if !settings.automatic {
            return Ok(false);
        }
        let mut changed = self.policy_times()?.into_iter();
        Ok(!changed.any(|at| apart(now, at) < pace.settle))
    }

    fn is_due(&self, settings: &Settings, pace: &Pace, now: Timestamp) -> Result<bool> {
        if !self.is_allowed(settings, pace, now)? {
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
        let Some(nearest) = self.clock_gap(now)? else {
            return Ok(false);
        };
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

    /// Forgets that the clock was doubted once it says something plausible again. Otherwise the
    /// next time that it is wrong would be the second look.
    fn trust_clock(&self, now: Timestamp) -> Result<()> {
        let is_stale = || -> Result<bool> {
            let doubted = self.cleanup_file().looked.is_some();
            Ok(doubted && Settings::read(self)?.automatic && self.clock_gap(now)?.is_none())
        };
        // Looked at again with the lock, because a cleanup may just have written it.
        if is_stale()? {
            let lock = self.lock()?;
            if is_stale()? {
                let file = CleanupFile {
                    looked: None,
                    ..self.cleanup_file()
                };
                self.remember(&lock, &file)?;
            }
        }
        Ok(())
    }

    /// The last time that is known here, if it is more than a day away from now.
    fn clock_gap(&self, now: Timestamp) -> Result<Option<Timestamp>> {
        let known = self.policy_times()?.into_iter();
        let known = known.chain(self.last_cleanup().map(|last| last.at));
        let nearest = known.min_by_key(|at| apart(now, *at));
        Ok(nearest.filter(|at| apart(now, *at) >= DAY))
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
        self.trust_clock(now)?;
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
        self.apply(How::Automatic { pace, room: None }, now, before)
    }

    /// Whether `bytes` more fit, for a release from `created`. Room is only made for it if the
    /// store cleans up by itself, and if what has to go is older.
    pub(crate) fn room_for(
        &self,
        bytes: u64,
        created: Timestamp,
        pace: &Pace,
        now: Timestamp,
    ) -> Result<Room> {
        let settings = Settings::read(self)?;
        let policy = settings.applied();
        // With what is held, unlike a cleanup: the disk fills up all the same.
        let total = counted(&self.parts()?);
        if total.saturating_add(bytes) <= policy.max_bytes() {
            return Ok(Room::Enough);
        }
        if !self.is_allowed(&settings, pace, now)? {
            return Ok(Room::Missing);
        }
        let Some(policy) = policy.with_room_for(bytes) else {
            return Ok(Room::Missing);
        };
        let planned = self.clean(&policy, now, true)?;
        let mut for_size = planned.releases.iter();
        let is_newer = for_size.any(|d| {
            let record = self.unchecked_record(&d.release);
            d.reason == Reason::OverSize && record.is_ok_and(|r| r.created >= created)
        });
        Ok(match planned.over_limit || is_newer {
            true => Room::Missing,
            false => Room::AfterCleanup,
        })
    }

    /// Cleans up so far that `bytes` more fit. Returns whether it could.
    pub(crate) fn clean_for(&self, bytes: u64, pace: &Pace, now: Timestamp) -> Result<bool> {
        let (path, file) = self.turn_file()?;
        file.lock().at(&path)?;
        let _turn = Turn(file);
        let how = How::Automatic {
            pace,
            room: Some(bytes),
        };
        let cleaned = self.apply(how, now, &mut |_| Ok(()))?;
        Ok(cleaned.is_some_and(|cleaned| !cleaned.over_limit))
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
            How::Automatic { pace, room } => {
                let settings = Settings::read(self)?;
                let wanted = match room {
                    None => self.is_due(&settings, pace, now)?,
                    Some(_) => self.is_allowed(&settings, pace, now)?,
                };
                if !wanted || self.doubts_clock(&lock, pace, now)? {
                    return Ok(None);
                }
                match settings.applied().with_room_for(room.unwrap_or(0)) {
                    Some(policy) => (policy, false),
                    None => return Ok(None),
                }
            }
        };
        if !dry_run {
            self.sweep(&lock)?;
            self.settle_lost_runs(&lock)?;
            self.sweep_made(&lock, &self.workspace(&lock)?)?;
            // That is no reason to make no room.
            let _ = self.forget_lost_tokens(&lock);
        }

        let mut survey = self.survey(now)?;
        self.add_leases(&lock, &mut survey)?;
        let Planned {
            items,
            decisions: mut releases,
            gone,
        } = survey.plan(&policy, now);
        let over = OverLimit::measure(&policy, &items, &releases, &survey.sizes, survey.other);
        let unfinished = self.abandoned_downloads(now)?;
        let broken_off: u64 = unfinished.iter().map(|path| files::size(path)).sum();
        let unreferenced = survey.orphaned + broken_off;
        let freed = gone.iter().map(|b| survey.sizes[b]).sum::<u64>() + unreferenced;
        let Survey {
            unreadable,
            orphans,
            parts,
            ..
        } = survey;
        releases.extend(unreadable.iter().map(|release| Decision {
            release: release.clone(),
            keep: true,
            reason: Reason::Unreadable,
            detail: None,
            frees: 0,
        }));
        let total_before = parts.values().sum::<u64>() + broken_off;
        let cleaned = Cleaned {
            dry_run,
            policy,
            releases,
            blocked_by: unreadable,
            unreferenced,
            total_before,
            total_after: total_before.saturating_sub(freed),
            over_limit: over.is_some(),
            over,
        };
        if dry_run {
            return Ok(Some(cleaned));
        }

        if !(gone.is_empty() && orphans.is_empty() && unfinished.is_empty()) {
            before(&cleaned)?;
        }
        let workspace = self.workspace(&lock)?;
        for blob in gone.iter().chain(&orphans) {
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
            automatic: matches!(how, How::Automatic { .. }),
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

    /// The bytes of everything but work in progress. That comes and goes, and what it leaves for
    /// good is counted then. If it counted, a report on its way or a build being packed would make
    /// releases go. The same for what another cleanup is still deleting.
    fn parts(&self) -> Result<BTreeMap<String, u64>> {
        let mut names = files::names(self.root())?;
        names.retain(|name| !matches!(name.as_str(), "tmp" | "partial"));
        let parts = names.into_iter().map(|name| {
            let bytes = files::size(&self.root().join(&name));
            (name, bytes)
        });
        Ok(parts.collect())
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
        let packed = blobs("blobs")?.into_iter();
        found.extend(self.stray_made()?);
        for name in packed.chain(blobs("builds")?) {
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
            borrowed: BTreeSet::new(),
            only_branch: false,
            builds_gone: false,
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
    fn a_build_stays_as_long_as_a_branch_needs_it() {
        let branch = |items: &mut [Item], at: usize, needs: u8| {
            items[at].blobs.clear();
            items[at].borrowed = BTreeSet::from([blob(needs)]);
        };
        let mut items = items(6);
        branch(&mut items, 1, 5);
        let needed = (InUse, Some(Detail::Needed));
        let gone = (Old, None);
        let is = |policy, items: &[Item]| -> Vec<_> {
            let decided = plan_for(policy, items.to_vec(), false);
            decided.iter().map(|d| (d.reason, d.detail)).collect()
        };
        assert_eq!(
            is(policy(2, 0, 1000), &items)[2..],
            [gone, gone, gone, needed]
        );
        // Not any longer than that.
        assert_eq!(is(policy(1, 0, 1000), &items)[5], gone);
        items[1].pinned = true;
        assert_eq!(is(policy(1, 0, 1000), &items)[5], needed);
        // And what somebody holds that way makes nothing newer go.
        let decided = is(policy(5, 0, 10), &items);
        assert_eq!(
            (decided[0].0, decided[2].0, decided[5]),
            (Newest, OverSize, needed)
        );
        items[1].pinned = false;
        let decided = is(policy(5, 0, 10), &items);
        assert_eq!((decided[2].0, decided[5]), (OverSize, gone));

        // One of two builds goes, and what it frees is only that.
        items[1].pinned = true;
        items[5].blobs.insert(blob(9));
        let decided = plan_for(policy(1, 0, 1000), items.clone(), false);
        assert_eq!((decided[5].keep, decided[5].frees), (false, 10 * MB));
        // What it shares with one that stays is that, and not needed.
        items[5].blobs = BTreeSet::from([blob(0)]);
        items[1].borrowed = BTreeSet::from([blob(0)]);
        let decided = is(policy(1, 0, 1000), &items);
        assert_eq!(decided[5], (InUse, Some(Detail::Shared)));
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

    #[test]
    fn what_is_held_makes_nothing_newer_go() {
        type Hold = fn(&mut Item);
        let holds: [(Hold, Reason, Option<Detail>); 3] = [
            (|i| i.pinned = true, Pinned, None),
            (|i| i.in_use = true, InUse, None),
            (|i| i.used_lately = true, InUse, Some(Detail::UsedLately)),
        ];
        for (hold, reason, detail) in holds {
            let mut items = items(10);
            items[6..].iter_mut().for_each(hold);
            // Without the 40 MB that are held there are 60.
            let decided = plan_for(policy(10, 0, 50), items.clone(), false);
            let reasons: Vec<_> = decided.iter().map(|d| (d.reason, d.detail)).collect();
            assert_eq!(reasons[..5], [(Newest, None); 5]);
            assert_eq!(reasons[5], (OverSize, None));
            assert_eq!(reasons[6..], [(reason, detail); 4]);
            // Also if the policy alone would let them go.
            let decided = plan_for(policy(5, 0, 50), items, false);
            assert!(decided[..5].iter().all(|d| d.reason == Newest));
        }
    }

    #[test]
    fn holding_a_release_never_costs_another_one() {
        // Small numbers that look random, the same each time.
        let mut state = 7_u32;
        let mut pick = |below: u32| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16) % below
        };
        for _ in 0..3000 {
            let mut items = items(8);
            let mut ranks = [0; 2];
            for item in &mut items {
                let app = pick(2) as usize;
                item.release.app = ["one", "two"][app].parse().unwrap();
                item.rank = ranks[app];
                ranks[app] += 1;
                item.pinned = pick(6) == 0;
                item.in_use = pick(6) == 0;
                item.used_lately = pick(4) == 0;
                // Some share a file.
                item.blobs = (0..=pick(2)).map(|_| blob(pick(10) as u8)).collect();
                // Some are a branch that takes files from another one.
                if pick(4) == 0 {
                    item.borrowed = std::mem::take(&mut item.blobs);
                }
            }
            let policy = policy(pick(6) as usize, pick(60), u64::from(pick(9)) * 10);
            let before = plan_for(policy, items.clone(), false);
            let chosen = pick(8) as usize;
            match pick(3) {
                0 => items[chosen].pinned = true,
                1 => items[chosen].in_use = true,
                _ => items[chosen].used_lately = true,
            }
            let after = plan_for(policy, items.clone(), false);
            for (was, is) in before.iter().zip(&after) {
                assert!(is.keep || !was.keep, "{chosen}: {policy:?} {items:#?}");
            }
        }
    }

    #[test]
    fn being_over_the_limit_is_explained() {
        let mut items = items(8);
        items[1].pinned = true;
        items[2].in_use = true;
        items[3].used_lately = true;
        items[4].used_lately = true;
        // A file that is pinned already isn't counted again.
        items[4].blobs.insert(blob(1));
        let sizes = (0..20).map(|n| (blob(n), 10 * MB)).collect();
        let measure = |mb: u64, blocked| {
            let policy = policy(5, 0, mb);
            let mut items = items.clone();
            let decisions = plan(&policy, now(), &mut items, &sizes, 3 * MB, blocked);
            OverLimit::measure(&policy, &items, &decisions, &sizes, 3 * MB)
        };
        let over = measure(20, false).unwrap();
        let expected = OverLimit {
            limit: 20 * MB,
            by: 33 * MB,
            goes: 0,
            pinned: 10 * MB,
            in_use: 10 * MB,
            newest: 10 * MB,
            used_lately: 20 * MB,
            blocked: 0,
            other: 3 * MB,
        };
        assert_eq!(over, expected);
        assert_eq!(
            over.explain(),
            "the store is 33.0 MB over its limit of 20.0 MB. Nothing more goes: 10.0 MB are pinned, 10.0 MB are running or being prepared, 20.0 MB were fetched or run in the last 24 hours"
        );
        assert_eq!(measure(20, true).unwrap().blocked, 30 * MB);
        assert_eq!(measure(53, false), None);
        // Then these alone are too much.
        let text = measure(10, false).unwrap().explain();
        assert!(
            text.contains("10.0 MB are the newest of their app"),
            "{text}"
        );
        assert!(text.contains("3.0 MB are downloads"), "{text}");
        // Before a cleanup, which is enough here and not there.
        let text = OverLimit {
            goes: 33 * MB,
            ..over
        }
        .explain();
        assert!(text.ends_with("A cleanup frees 33.0 MB"), "{text}");
        let text = OverLimit { goes: MB, ..over }.explain();
        assert!(text.contains("frees 1.0 MB. Nothing more goes"), "{text}");
    }
}
