//! The one place where the view model is made from `rampe-core`. No GPUI in here either.

use std::collections::BTreeMap;

use jiff::Timestamp;
use rampe_core::Result;
use rampe_core::cleanup::Policy;
use rampe_core::model::{Id, ReleaseRecord, Target};
use rampe_core::release::Release as Verified;
use rampe_core::source::TrustedSource;
use rampe_core::store::{self, ReleaseRef, Store};

use crate::model::{self, Choice, Cleanup, Details, Item, Place, Release, Run, State};

/// Everything that releases come from. The server client adds the linked servers here.
fn sources(store: &Store) -> Result<Vec<TrustedSource>> {
    Ok(vec![TrustedSource::local(store)?])
}

/// The source of a release, for checking it again right before it is used.
pub fn source(store: &Store, id: &Id) -> Result<TrustedSource> {
    let found = sources(store)?.into_iter().find(|s| s.id() == id);
    found.ok_or_else(|| rampe_core::Error::not_found(format!("the source `{id}` is unknown")))
}

/// All releases, newest first, with the refused ones among them.
pub fn releases(store: &Store) -> Result<Vec<Release>> {
    let target = Target::current();
    let mut verified = Vec::new();
    let mut refused = Vec::new();
    for source in sources(store)? {
        let listing = source.releases()?;
        verified.extend(listing.releases);
        refused.extend(listing.refused.into_iter().map(|r| {
            let id = ReleaseRef {
                source: source.id().clone(),
                app: r.app,
                release: r.release,
            };
            (id, r.reason)
        }));
    }
    verified.sort_by(|a, b| {
        let key = |r: &Verified| (r.record().created, r.record().release.clone());
        key(b).cmp(&key(a))
    });
    let names: BTreeMap<_, _> = verified
        .iter()
        .rev()
        .map(|r| (r.record().app.id.clone(), r.record().app.name.clone()))
        .collect();
    let mut releases: Vec<_> = verified
        .iter()
        .map(|r| release(store, r, &target))
        .collect();
    for (id, reason) in refused {
        // Its date can't be believed. Its id usually starts with one, which is good enough to
        // find a place in the list.
        let place = releases.iter().position(|r| r.id.release < id.release);
        let release = Release {
            app: names.get(&id.app).cloned().unwrap_or(id.app.to_string()),
            title: "Refused release".into(),
            state: State::Refused { reason },
            pinned: store.is_pinned(&id),
            details: None,
            activity: None,
            problem: None,
            id,
        };
        releases.insert(place.unwrap_or(releases.len()), release);
    }
    Ok(releases)
}

fn release(store: &Store, release: &Verified, target: &Target) -> Release {
    let record = release.record();
    let id = ReleaseRef::from(release);
    let runs_here = record.actions.iter().filter(|a| a.run.contains_key(target));
    let choice = |id: &Id, label: &str| Choice {
        id: id.clone(),
        label: label.to_owned(),
    };
    Release {
        app: record.app.name.clone(),
        title: record.title.clone(),
        state: match store.state(release, target) {
            store::State::Ready => State::Ready,
            store::State::Expired => State::Expired,
            store::State::NotForThisPlatform => State::OtherPlatform,
        },
        pinned: store.is_pinned(&id),
        details: Some(Details {
            version: record.version.clone(),
            notes: record.notes.clone(),
            created: record.created,
            commit: record.commit.clone(),
            key: release.key().id(),
            size: size(record, target),
            actions: runs_here.map(|a| choice(&a.id, &a.label)).collect(),
            variants: record
                .variants
                .iter()
                .map(|v| choice(&v.id, &v.label))
                .collect(),
            targets: record.targets().map(Target::to_string).collect(),
        }),
        activity: None,
        problem: None,
        id,
    }
}

fn size(record: &ReleaseRecord, target: &Target) -> u64 {
    match record.build(target) {
        Some(payload) => payload.size,
        None => record.payloads.iter().map(|p| p.size).sum(),
    }
}

/// All runs, newest first, with the names from the releases that are still there.
pub fn runs(store: &Store, releases: &[Release]) -> Result<Vec<Run>> {
    let known: BTreeMap<_, _> = releases.iter().map(|r| (&r.id, r)).collect();
    let runs = store.runs()?.into_iter().map(|record| {
        let release = known.get(&record.release);
        let details = release.and_then(|r| r.details.as_ref());
        let label = |choices: Option<&Vec<Choice>>, id: &Id| {
            let found = choices.into_iter().flatten().find(|c| c.id == *id);
            found.map_or_else(|| id.to_string(), |c| c.label.clone())
        };
        Run {
            app: release.map_or_else(
                || app_name(releases, &record.release.app),
                |r| r.app.clone(),
            ),
            title: match (release, details) {
                (Some(release), Some(_)) => release.title.clone(),
                _ => record.release.release.to_string(),
            },
            action: label(details.map(|d| &d.actions), &record.action),
            variant: record
                .variant
                .as_ref()
                .map(|id| label(details.map(|d| &d.variants), id)),
            note: record.note.unwrap_or_default(),
            started: record.started,
            ended: record.ended,
            outcome: record.outcome,
            files: record.files,
            files_dropped: record.files_dropped.len(),
            folder: store.run_dir(&record.run),
            here: false,
            stopping: false,
            sending: None,
            release: record.release,
            id: record.run,
        }
    });
    Ok(runs.collect())
}

fn app_name(releases: &[Release], app: &Id) -> String {
    let named = releases.iter().find(|r| r.id.app == *app);
    named.map_or_else(|| app.to_string(), |r| r.app.clone())
}

/// What the store holds and what the policy says about it.
pub fn storage(store: &Store, releases: &[Release], now: Timestamp) -> Result<Vec<Place>> {
    let usage = store.usage()?;
    let policy = Policy::read(store)?;
    let cleaned = store.clean(&policy, now, true)?;
    let decisions: BTreeMap<_, _> = cleaned.releases.iter().map(|d| (&d.release, d)).collect();
    let mut expired = 0;
    let mut items = Vec::new();
    for used in &usage.releases {
        // Cleanup has nothing to say about a release without files.
        let Some(decision) = decisions.get(&used.release) else {
            expired += 1;
            continue;
        };
        let release = releases.iter().find(|r| r.id == used.release);
        items.push(Item {
            app: app_name(releases, &used.release.app),
            title: match release {
                Some(release) => release.title.clone(),
                None => used.release.release.to_string(),
            },
            refused: release.is_some_and(|r| r.details.is_none()),
            bytes: used.bytes,
            pinned: used.pinned,
            in_use: used.in_use,
            keep: decision.keep,
            why: model::why(decision.reason, &policy),
            release: used.release.clone(),
        });
    }
    items.sort_by_key(|item| std::cmp::Reverse((item.bytes, item.release.release.clone())));
    let going = cleaned.releases.iter().filter(|d| !d.keep).count();
    Ok(vec![Place {
        name: "This computer".into(),
        location: store.root().display().to_string(),
        total: usage.total,
        parts: vec![
            ("Unpacked", usage.builds),
            ("Compressed", usage.payloads),
            ("Runs", usage.runs),
            ("Unfinished work", usage.temporary),
        ],
        policy,
        items,
        expired,
        cleanup: Cleanup {
            releases: going,
            frees: cleaned.total_before - cleaned.total_after,
            leftovers: cleaned.unreferenced,
            over_limit: cleaned.over_limit,
        },
    }])
}
