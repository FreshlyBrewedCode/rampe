//! The one place where the view model is made from `rampe-core`. No GPUI in here either.

use std::collections::BTreeMap;

use jiff::Timestamp;
use rampe_core::Result;
use rampe_core::cleanup::{Cleaned, Reason, Usage};
use rampe_core::linked::Linked;
use rampe_core::model::{
    BuildCommand, Id, ReleaseRecord, SourceBuild, Target, arguments, printable,
};
use rampe_core::release::Release as Verified;
use rampe_core::report::Sending;
use rampe_core::repositories::{Added, KnownRepository};
use rampe_core::run::{MadeHere, Outcome};
use rampe_core::source::{Listing, Refused};
use rampe_core::store::{self, ReleaseRef, Store};
use rampe_core::token::Advice;

use crate::model::{
    self, Action, Building, BuiltOn, Checkout, Choice, Cleanup, Details, Item, Kept, Release, Run,
    Source, SourceKind, State, Where,
};
use crate::repository::{Repository, Standing};
use crate::settings::Changing;

/// All releases, newest first, with the refused ones among them. `offered` are those that build
/// servers have and that were refused before anything of them was kept.
pub fn releases(store: &Store, offered: Vec<Refused>) -> Result<Vec<Release>> {
    let target = Target::current();
    let Listing {
        releases: verified,
        refused,
    } = Listing::merged(&store.all_trusted()?)?;
    let names: BTreeMap<_, _> = verified
        .iter()
        .rev()
        .map(|r| {
            let app = &r.record().app;
            ((r.source().clone(), app.id.clone()), app.name.clone())
        })
        .collect();
    let mut releases: Vec<_> = verified
        .iter()
        .map(|r| release(store, r, &target))
        .collect();
    let stored = refused.into_iter().map(|r| (true, r));
    for (stored, refused) in stored.chain(offered.into_iter().map(|r| (false, r))) {
        let id = ReleaseRef {
            source: refused.source,
            app: refused.app,
            release: refused.release,
        };
        if releases.iter().any(|r| r.id == id) {
            continue;
        }
        // Its date can't be believed. Its id usually starts with one, which is good enough to
        // find a place in the list.
        let place = releases.iter().position(|r| r.id.release < id.release);
        let name = names.get(&(id.source.clone(), id.app.clone()));
        let release = Release {
            app: name.cloned().unwrap_or(id.app.to_string()),
            title: "Refused release".into(),
            state: State::Refused {
                reason: model::plain(&refused.reason),
            },
            pinned: store.is_pinned(&id),
            details: None,
            activity: None,
            ahead: None,
            problem: None,
            opened: false,
            stored,
            id,
        };
        releases.insert(place.unwrap_or(releases.len()), release);
    }
    Ok(releases)
}

/// Where releases come from, and whether they may be built here. `releases` are all that there are.
pub fn sources(store: &Store, releases: &[Release]) -> Result<Vec<Source>> {
    let source = |name: Id, kind| Source {
        building: store.allows_building(&name),
        question: store.building_question(&name).ok(),
        name,
        kind,
    };
    let added = store.all_added()?.into_iter().map(|added| {
        let kind = match &added {
            Added::Server(_) => SourceKind::Server,
            Added::GitHub(linked) => SourceKind::Repository(linked.repository.to_string()),
        };
        source(added.name().clone(), kind)
    });
    let mut sources: Vec<_> = added.collect();
    if let Ok(local) = Store::LOCAL.parse() {
        let local = source(local, SourceKind::Here);
        if local.building || releases.iter().any(|r| r.server().is_none()) {
            sources.push(local);
        }
    }
    Ok(sources)
}

/// A repository as the store has it. `standing` is what came of asking it, and `taken` whether a
/// build server has its name.
pub fn repository(
    store: &Store,
    known: KnownRepository,
    standing: Option<Standing>,
    taken: bool,
) -> Repository {
    let standing = match (taken, &known.linked) {
        (true, _) => Standing::NameTaken,
        (false, Some(_)) => standing.unwrap_or(Standing::Asking),
        (false, None) => {
            let reason = known.problem.unwrap_or_default();
            Standing::Unreadable(model::plain(&model::sentence(&reason)))
        }
    };
    let linked = known.linked.as_ref();
    Repository {
        token: linked.and_then(|linked| store.token_state(linked)),
        advice: linked.map(|linked| Advice::new(store, linked)),
        name: known.name,
        linked: known.linked,
        standing,
        looking: false,
        answered: None,
    }
}

/// The commands for building it here, each argument by itself.
fn building(store: &Store, record: &ReleaseRecord, says: &SourceBuild) -> Building {
    let shown = |command: &BuildCommand| -> Vec<String> {
        let each = command.words().iter();
        each.map(|a| arguments(std::slice::from_ref(a))).collect()
    };
    let people = record.actions.iter().filter(|a| !a.hidden);
    let starts = people.filter_map(|a| {
        let command = says.run.get(&a.id)?;
        Some((a.label.clone(), shown(command)))
    });
    Building {
        command: says.build.as_ref().map(shown),
        starts: starts.collect(),
        source_here: record.source().is_some_and(|p| store.has_file(&p.sha256)),
    }
}

fn release(store: &Store, release: &Verified, target: &Target) -> Release {
    let record = release.record();
    let id = ReleaseRef::from(release);
    let for_people = |a: &&rampe_core::model::Action| !a.hidden && record.starts_on(a, target);
    // All of them, or those for one action.
    let variants = |action: Option<&Id>| {
        let variants = record.variants.iter();
        let variants = variants.filter(|v| action.is_none_or(|a| v.applies_to(a)));
        let choice = |v: &rampe_core::model::Variant| Choice {
            id: v.id.clone(),
            label: v.label.clone(),
        };
        variants.map(choice).collect::<Vec<_>>()
    };
    let action = |a: &rampe_core::model::Action| Action {
        id: a.id.clone(),
        label: a.label.clone(),
        variants: variants(Some(&a.id)),
        default_variant: a.default_variant.clone(),
        requires_variant: a.requires_variant,
    };
    let says = record.source_build.as_ref();
    let built_on = |s: &rampe_core::model::SourceBuild| match &s.targets {
        Some(targets) => BuiltOn::Only(targets.iter().map(Target::to_string).collect()),
        None => BuiltOn::Everything,
    };
    Release {
        app: record.app.name.clone(),
        title: record.title.clone(),
        state: match store.state(release, target) {
            store::State::Ready => State::Ready,
            store::State::Available => State::Available,
            store::State::Expired => State::Expired,
            store::State::BuildingNotAllowed => State::BuildingNotAllowed,
            store::State::NeedsBuilding => State::NeedsBuilding,
            store::State::BuiltHere => State::BuiltHere,
            store::State::NotForThisPlatform => State::OtherPlatform,
            store::State::OnlyBranch => State::OnlyBranch,
        },
        pinned: store.is_pinned(&id),
        details: Some(Details {
            version: record.version.clone(),
            notes: record.notes.clone(),
            created: record.created,
            commit: record.commit.clone(),
            checkout: record.checkout.as_ref().map(|checkout| Checkout {
                branch: checkout.branch.to_string(),
                repository: checkout.repository.clone(),
            }),
            revision: record.revision.clone(),
            key: release.key().id(),
            size: size(record, target),
            actions: record
                .actions
                .iter()
                .filter(for_people)
                .map(action)
                .collect(),
            variants: variants(None),
            targets: record.targets().map(Target::to_string).collect(),
            source: record.source().map(|p| p.size),
            source_is_gone: store.source_is_gone(release, target),
            built_on: says.filter(|s| !s.run.is_empty()).map(built_on),
            needs: says.and_then(|s| s.needs.clone()),
            building: record
                .buildable(target)
                .map(|says| building(store, record, says)),
        }),
        activity: None,
        ahead: (store.is_prepared(&id) && store.is_unpacked(release, target))
            .then_some(model::Ahead::Done),
        problem: None,
        opened: store.is_opened(&id),
        stored: true,
        id,
    }
}

fn size(record: &ReleaseRecord, target: &Target) -> u64 {
    let build = record.build(target);
    match build.or(record.buildable(target).and(record.source())) {
        Some(payload) => payload.size,
        None => record.builds().map(|p| p.size).sum(),
    }
}

fn sending(state: &Sending) -> Option<model::Sending> {
    match state {
        Sending::Off => None,
        Sending::Unsent => Some(model::Sending::Unsent),
        Sending::Sent { .. } => Some(model::Sending::Sent),
        Sending::Failed { reason, retry, .. } => Some(model::Sending::Failed {
            reason: model::plain(reason),
            again: *retry,
        }),
        Sending::ServerTooOld { reason, .. } => Some(model::Sending::ServerTooOld {
            reason: model::plain(reason),
        }),
    }
}

/// All runs, newest first, with the names from the releases that are still there.
pub fn runs(store: &Store, releases: &[Release]) -> Result<Vec<Run>> {
    let known: BTreeMap<_, _> = releases.iter().map(|r| (&r.id, r)).collect();
    let runs = store.runs()?.into_iter().map(|mut record| {
        // What another computer wrote is made harmless. What was written here goes into an editor
        // and back, so it stays as it is.
        if record.received.is_some() {
            record.note = record.note.as_deref().map(printable);
            if let Outcome::Failed { error } = &mut record.outcome {
                *error = printable(error);
            }
        }
        let release = known.get(&record.release);
        let details = release.and_then(|r| r.details.as_ref());
        let action = details.and_then(|d| d.actions.iter().find(|a| a.id == record.action));
        let variant = |id: &Id| {
            let found = details.and_then(|d| d.variants.iter().find(|v| v.id == *id));
            found.map_or_else(|| id.to_string(), |v| v.label.clone())
        };
        Run {
            reports: store.wants_reports(&record),
            app: app_name(releases, &record.release),
            title: match (release, details) {
                (Some(release), Some(_)) => release.title.clone(),
                _ => record.release.release.to_string(),
            },
            // A release can have an action with the id `build` too.
            action: match (record.made_here, action) {
                (Some(MadeHere::Build), _) => "Build from source".to_owned(),
                (_, Some(action)) => action.label.clone(),
                (_, None) => record.action.to_string(),
            },
            made_here: record.made_here,
            variant: record.variant.as_ref().map(variant),
            note: record.note.unwrap_or_default(),
            started: record.started,
            ended: record.ended,
            outcome: record.outcome,
            files: record.files,
            files_dropped: record.files_dropped.len(),
            folder: store.run_dir(&record.run),
            here: false,
            stopping: false,
            stopped: false,
            sending: sending(&record.report),
            note_sending: sending(&record.note_report),
            note_arrived: record
                .received
                .as_ref()
                .and_then(|r| Some(r.note.as_ref()?.at)),
            from: record
                .received
                .map(|r| r.login.unwrap_or_else(|| "another computer".into())),
            release: record.release,
            id: record.run,
        }
    });
    Ok(runs.collect())
}

fn app_name(releases: &[Release], id: &ReleaseRef) -> String {
    let mut named = releases.iter();
    let named = named.find(|r| r.id.source == id.source && r.id.app == id.app);
    named.map_or_else(|| id.app.to_string(), |r| r.app.clone())
}

/// What the store holds and what its policy would do now.
pub fn measure(store: &Store, now: Timestamp) -> Result<(Usage, Cleaned)> {
    let usage = store.usage()?;
    let cleaned = store.clean_by_policy(now, true)?;
    Ok((usage, cleaned))
}

/// The same for a build server, which answers whatever it likes.
pub fn measure_server(linked: &Linked) -> Result<(Usage, Cleaned)> {
    let server = linked.server();
    Ok((server.usage()?, server.clean(true)?))
}

/// What was measured, in words and with the titles that are known here.
pub fn kept(at: &Where, usage: &Usage, cleaned: &Cleaned, releases: &[Release]) -> Kept {
    let policy = &usage.policy;
    let decisions: BTreeMap<_, _> = cleaned.releases.iter().map(|d| (&d.release, d)).collect();
    let mut expired = 0;
    let mut items = Vec::new();
    let mut unreadable = Vec::new();
    for used in &usage.releases {
        // Cleanup has nothing to say about a release without files.
        let Some(decision) = decisions.get(&used.release) else {
            expired += 1;
            continue;
        };
        let mut id = used.release.clone();
        let published_there = model::server_of(&id).is_none();
        if let (Where::Server(name), true) = (at, published_there) {
            id.source = name.clone();
        }
        // What a server has from yet another one can't be looked up here.
        let known = *at == Where::Here || published_there;
        let release = releases.iter().find(|r| known && r.id == id);
        items.push(Item {
            app: app_name(releases, &id),
            title: match release {
                Some(release) => release.title.clone(),
                None => id.release.to_string(),
            },
            refused: release.is_some_and(|r| r.details.is_none()),
            bytes: used.bytes,
            pinned: used.pinned,
            in_use: used.in_use,
            changeable: known,
            keep: decision.keep,
            why: model::why(decision, policy),
            release: id.clone(),
        });
        if decision.reason == Reason::Unreadable {
            unreadable.push(id);
        }
    }
    // One whose record can't be read has no size, and is the first that needs somebody.
    let blocks = |item: &Item| unreadable.contains(&item.release);
    items.sort_by_key(|item| {
        std::cmp::Reverse((blocks(item), item.bytes, item.release.release.clone()))
    });
    Kept {
        total: usage.total,
        parts: vec![
            ("Unpacked", usage.builds + usage.made_here),
            ("Compressed", usage.payloads),
            ("Runs", usage.runs),
            ("Unfinished work", usage.temporary),
        ],
        settings: usage.settings(),
        changing: match (at, usage.remote_policy) {
            (Where::Here, _) | (_, Some(true)) => Changing::Allowed,
            (_, Some(false)) => Changing::NotAllowed,
            (_, None) => Changing::TooOld,
        },
        last_cleanup: usage.last_cleanup.clone(),
        items,
        expired,
        cleanup: Cleanup {
            releases: cleaned.releases.iter().filter(|d| !d.keep).count(),
            frees: cleaned.total_before.saturating_sub(cleaned.total_after),
            leftovers: cleaned.unreferenced,
            over_limit: cleaned.over_limit,
            over: cleaned.over,
            blocked_by: cleaned.blocked_by.clone(),
        },
    }
}
