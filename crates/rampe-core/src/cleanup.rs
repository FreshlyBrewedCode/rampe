//! What to keep and what to remove.
//!
//! Expiring a release removes its payload files. Its record and the reports of its runs stay.
//! A file goes only when no kept release refers to it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::model::BlobId;
use crate::store::{ReleaseRef, Store};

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
    /// Without reports from other computers. Those have limits of their own, or whoever sends
    /// enough of them would decide which releases stay.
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
        put(&mut self.automatic, old.automatic, new.automatic);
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    #[serde(flatten)]
    pub release: ReleaseRef,
    pub keep: bool,
    pub reason: Reason,
    /// Bytes that go with this release. Zero if kept releases use the same files.
    pub frees: u64,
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
    blobs: BTreeSet<BlobId>,
}

/// Decides about every release. `sizes` has the bytes behind each blob, packed and unpacked, and
/// `other` what the store holds besides. Pure, so the rules can be tested alone.
fn plan(
    policy: &Policy,
    now: Timestamp,
    mut items: Vec<Item>,
    sizes: &BTreeMap<BlobId, u64>,
    other: u64,
) -> Vec<Decision> {
    items.sort_by(|a, b| (b.created, &b.release).cmp(&(a.created, &a.release)));
    let young = SignedDuration::from_hours(24 * i64::from(policy.keep_days));
    let mut reasons: Vec<Reason> = items
        .iter()
        .map(|item| {
            if item.pinned {
                Reason::Pinned
            } else if item.in_use {
                Reason::InUse
            } else if item.rank < policy.keep_newest {
                Reason::Newest
            } else if now.duration_since(item.created) < young {
                Reason::Recent
            } else {
                Reason::Old
            }
        })
        .collect();

    let kept_blobs = |reasons: &[Reason]| -> BTreeSet<&BlobId> {
        let kept = items.iter().zip(reasons).filter(|(_, r)| r.keeps());
        kept.flat_map(|(item, _)| &item.blobs).collect()
    };
    let bytes = |blobs: &BTreeSet<&BlobId>| -> u64 { blobs.iter().map(|b| sizes[*b]).sum() };
    // Oldest first. The newest of each app stays whatever its size, or publishing something
    // large would remove the very thing that was just published.
    for index in (0..items.len()).rev() {
        if other + bytes(&kept_blobs(&reasons)) <= policy.max_bytes() {
            break;
        }
        if matches!(reasons[index], Reason::Newest | Reason::Recent) && items[index].rank > 0 {
            reasons[index] = Reason::OverSize;
        }
    }

    // A file shared by several expired releases is counted once, for the first of them.
    let mut gone = kept_blobs(&reasons);
    let mut decisions = Vec::new();
    for (item, reason) in items.iter().zip(&reasons) {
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
            reason: *reason,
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
    /// Bytes of files that no release refers to, from a crash for example, and of downloads that
    /// were broken off.
    pub unreferenced: u64,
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
    pub settle: Duration,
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
#[derive(Serialize, Deserialize)]
struct CleanupFile {
    #[serde(flatten)]
    last: LastCleanup,
    /// What was there when it had ended, to tell whether something came in since.
    contents: String,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum How {
    DryRun,
    Asked,
    Automatic,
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
        for release in self.release_refs()? {
            // An unreadable record counts as nothing here. `clean` reports it.
            let payloads = self.unchecked_record(&release).map(|r| r.payloads);
            let payloads = payloads.unwrap_or_default();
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

    fn cleanup_file(&self) -> Option<CleanupFile> {
        // One that can't be read is as good as none. The next cleanup replaces it.
        let bytes = files::read_small(&self.root().join(LAST_CLEANUP), 4096).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn last_cleanup(&self) -> Option<LastCleanup> {
        self.cleanup_file().map(|file| file.last)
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
        // In both directions: a time in the future is from a clock that was wrong, and must not
        // put this off until then.
        let away = |at: Timestamp| now.duration_since(at).unsigned_abs();
        let path = self.root().join(POLICY);
        let written = path.metadata().and_then(|meta| meta.modified()).at(&path)?;
        let written = Timestamp::try_from(written)
            .map_err(|e| Error::new(Kind::Io, format!("{}: {e}", path.display())))?;
        if away(written) < pace.settle {
            return Ok(false);
        }
        let Some(file) = self.cleanup_file() else {
            return Ok(true);
        };
        Ok(away(file.last.at) >= pace.interval || file.contents != self.contents()?)
    }

    /// Cleans up if that is [due](Store::cleanup_due), for whoever looks after the store while
    /// nobody asks. Does nothing while another process cleans up. `before` hears what is about to
    /// go and can prevent it with an error. It isn't called if nothing goes.
    ///
    /// Always keeps the newest release of each app, also if the policy says `keep_newest = 0`.
    /// Otherwise a release would go right after it was published.
    pub fn clean_if_due(
        &self,
        pace: &Pace,
        now: Timestamp,
        before: &mut dyn FnMut(&Cleaned) -> Result<()>,
    ) -> Result<Option<Cleaned>> {
        if !self.cleanup_due(pace, now)? {
            return Ok(None);
        }
        let (path, file) = self.turn_file()?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e).at(&path),
        }
        let _turn = Turn(file);
        // Another process may just have done it.
        let Settings { mut policy, .. } = match Settings::read(self)? {
            settings if self.is_due(&settings, pace, now)? => settings,
            _ => return Ok(None),
        };
        policy.keep_newest = policy.keep_newest.max(1);
        self.apply(&policy, now, How::Automatic, before).map(Some)
    }

    fn turn_file(&self) -> Result<(PathBuf, File)> {
        let path = self.root().join("cleanup.lock");
        let file = files::lock_file(&path)?;
        Ok((path, file))
    }

    /// Applies the policy. A dry run decides the same and changes nothing. If another cleanup is
    /// under way, waits for its end.
    pub fn clean(&self, policy: &Policy, now: Timestamp, dry_run: bool) -> Result<Cleaned> {
        if dry_run {
            return self.apply(policy, now, How::DryRun, &mut |_| Ok(()));
        }
        let (path, file) = self.turn_file()?;
        file.lock().at(&path)?;
        let _turn = Turn(file);
        self.apply(policy, now, How::Asked, &mut |_| Ok(()))
    }

    fn apply(
        &self,
        policy: &Policy,
        now: Timestamp,
        how: How,
        before: &mut dyn FnMut(&Cleaned) -> Result<()>,
    ) -> Result<Cleaned> {
        let dry_run = how == How::DryRun;
        let lock = self.lock()?;
        if !dry_run {
            self.sweep(&lock)?;
            self.settle_lost_runs(&lock)?;
        }

        // The signature doesn't matter for bookkeeping: a changed record can at worst change how
        // long files stay. An unreadable one hides which files it needs, so then nothing that
        // looks unreferenced is touched.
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
            let blobs: BTreeSet<BlobId> = record.payloads.into_iter().map(|p| p.sha256).collect();
            let present = blobs.iter().any(|b| self.has_payload(b));
            referenced.extend(blobs.iter().cloned());
            if present {
                items.push(Item {
                    created: record.created,
                    rank,
                    pinned: self.is_pinned(&release),
                    in_use: live.contains(&release) || self.is_leased(&lock, &release)?,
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
        let unfinished = self.unfinished_downloads()?;
        let unreferenced = orphans.iter().map(|b| self.payload_bytes(b)).sum::<u64>()
            + unfinished.iter().map(|path| files::size(path)).sum::<u64>();
        let total_before = files::size(self.root());
        let known: u64 = sizes.values().sum();
        let reports = self.report_bytes()?;
        let other = total_before.saturating_sub(known + unreferenced + reports);
        let mut releases = plan(policy, now, items.clone(), &sizes, other);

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
        let freed: u64 = gone.iter().map(|b| sizes[*b]).sum::<u64>() + unreferenced;
        releases.extend(unreadable.into_iter().map(|release| Decision {
            release,
            keep: true,
            reason: Reason::Unreadable,
            frees: 0,
        }));
        let total_after = total_before - freed;
        let cleaned = Cleaned {
            dry_run,
            policy: *policy,
            releases,
            unreferenced,
            total_before,
            total_after,
            over_limit: total_after.saturating_sub(reports) > policy.max_bytes(),
        };
        if dry_run {
            return Ok(cleaned);
        }

        if !gone.is_empty() || unreferenced > 0 {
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
            automatic: how == How::Automatic,
            expired: cleaned.expired().count(),
            freed,
        };
        self.remember(&CleanupFile { last, contents })
            .map_err(|e| {
                let why = "the cleanup is done, but that couldn't be written down";
                Error::new(e.kind, format!("{why}: {e}"))
            })?;
        Ok(cleaned)
    }

    fn remember(&self, file: &CleanupFile) -> Result<()> {
        let bytes = serde_json::to_vec(file)
            .map_err(|e| Error::invalid(format!("can't write {LAST_CLEANUP}: {e}")))?;
        let lock = self.lock()?;
        self.replace(&lock, &self.root().join(LAST_CLEANUP), &bytes)
    }

    /// Partly downloaded files that nobody is working on.
    fn unfinished_downloads(&self) -> Result<Vec<PathBuf>> {
        let mut found = Vec::new();
        for name in files::names(&self.partial_dir())? {
            let path = self.partial_dir().join(name);
            if !files::is_locked(&path)? {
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

    fn decide(policy: Policy, items: Vec<Item>) -> Vec<(Reason, u64)> {
        let sizes = (0..20).map(|n| (blob(n), 10 * MB)).collect();
        let decisions = plan(&policy, now(), items, &sizes, 0);
        decisions.iter().map(|d| (d.reason, d.frees / MB)).collect()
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
        let decided = decide(policy(1, 0, 1000), shared);
        assert_eq!(decided, [(Newest, 0), (Old, 0), (Old, 10)]);

        let mut both_go = items(3);
        both_go[1].blobs = both_go[2].blobs.clone();
        let decided = decide(policy(1, 0, 1000), both_go);
        assert_eq!(decided, [(Newest, 0), (Old, 10), (Old, 0)]);
    }
}
