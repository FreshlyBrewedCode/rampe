//! What to keep and what to remove.
//!
//! Expiring a release removes its payload files. Its record and the reports of its runs stay.
//! A file goes only when no kept release refers to it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::error::{At, Error, Result};
use crate::files;
use crate::model::BlobId;
use crate::store::{ReleaseRef, Store};

/// A release stays if it is among the newest or young enough. If the store is still too large
/// after that, the oldest go until it isn't. Read from `policy.toml` in the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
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

impl Policy {
    pub fn read(store: &Store) -> Result<Self> {
        let path = store.root().join("policy.toml");
        match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            text => toml::from_str(&text.at(&path)?)
                .map_err(|e| Error::invalid(format!("{}: {e}", path.display()))),
        }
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

/// How much the store holds, in bytes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Usage {
    pub policy: Policy,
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

impl Store {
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
        Ok(Usage {
            policy: Policy::read(self)?,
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

    /// Applies the policy. A dry run decides the same and changes nothing.
    pub fn clean(&self, policy: &Policy, now: Timestamp, dry_run: bool) -> Result<Cleaned> {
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
        if !dry_run {
            let workspace = self.workspace(&lock)?;
            for blob in gone.iter().copied().chain(&orphans) {
                self.discard_payload(&lock, &workspace, blob)?;
            }
            for path in &unfinished {
                workspace.discard(path)?;
            }
            // Deleting many files takes a while. They are out of the way already.
            drop(lock);
        }
        let freed: u64 = gone.iter().map(|b| sizes[*b]).sum::<u64>() + unreferenced;
        releases.extend(unreadable.into_iter().map(|release| Decision {
            release,
            keep: true,
            reason: Reason::Unreadable,
            frees: 0,
        }));
        let total_after = total_before - freed;
        Ok(Cleaned {
            dry_run,
            policy: *policy,
            releases,
            unreferenced,
            total_before,
            total_after,
            over_limit: total_after.saturating_sub(reports) > policy.max_bytes(),
        })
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
