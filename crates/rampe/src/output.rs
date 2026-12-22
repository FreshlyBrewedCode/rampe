//! What each command prints, as text for people and as JSON for programs.
//!
//! The JSON is an interface: add fields freely, but don't rename or remove any.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use rampe_core::Error;
use rampe_core::cleanup::{Cleaned, Usage};
use rampe_core::keys::PublicKey;
use rampe_core::link::Link;
use rampe_core::linked::Linked;
use rampe_core::model::{Payload, ReleaseRecord, Target, size_text as size};
use rampe_core::publish::Plan;
use rampe_core::release::Release;
use rampe_core::report::Sending;
use rampe_core::run::{Outcome, RunRecord};
use rampe_core::source::{Listing, Refused};
use rampe_core::store::{FileState, ReleaseRef, State, Store};
use rampe_core::sync::Synced;
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug)]
pub struct Output {
    json: Value,
    pub text: String,
}

impl Output {
    pub fn new(json: Value, text: String) -> Self {
        Output { json, text }
    }

    /// With one more field.
    pub fn and(mut self, name: &str, value: &impl Serialize) -> Self {
        self.json = with(&self.json, json!({name: value}));
        self
    }

    pub fn json(&self) -> String {
        format!("{:#}\n", self.json)
    }
}

/// Text for a terminal. Reports and errors can come from other computers, and control characters
/// could rewrite what the screen shows.
pub fn printable(text: &str) -> String {
    let visible = |c: char| match c {
        '\n' | '\t' => c,
        c if c.is_control() => char::REPLACEMENT_CHARACTER,
        c => c,
    };
    text.chars().map(visible).collect()
}

fn to_json(value: &impl Serialize) -> Value {
    serde_json::to_value(value).unwrap_or_default()
}

/// `value` with more fields.
fn with(value: &impl Serialize, more: Value) -> Value {
    let mut value = to_json(value);
    if let (Value::Object(fields), Value::Object(more)) = (&mut value, more) {
        fields.extend(more);
    }
    value
}

/// Columns as wide as their longest cell.
fn table(rows: Vec<Vec<String>>) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let width = |column: usize| {
        let cells = rows.iter().filter_map(|row| row.get(column));
        cells.map(|cell| cell.chars().count()).max().unwrap_or(0)
    };
    let widths: Vec<_> = (0..columns).map(width).collect();
    let mut text = String::new();
    for row in &rows {
        let cells = row.iter().zip(&widths);
        let line: String = cells
            .map(|(cell, width)| format!("{cell:width$}  "))
            .collect();
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text
}

fn row<const N: usize>(cells: [&str; N]) -> Vec<String> {
    cells.map(str::to_owned).to_vec()
}

fn time(at: jiff::Timestamp) -> String {
    at.strftime("%Y-%m-%d %H:%M UTC").to_string()
}

pub fn key(key: &PublicKey) -> Output {
    let json = json!({"key": key.to_string(), "id": key.id()});
    let text = format!("public key   {key}\nfingerprint  {}\n", key.id());
    Output::new(json, text)
}

pub fn done(release: &ReleaseRef, what: &str, on_server: bool) -> Output {
    let json = with(release, json!({"done": what, "on_server": on_server}));
    let place = match on_server {
        true => format!(" on `{}`", release.source),
        false => String::new(),
    };
    Output::new(json, format!("{what} {release}{place}\n"))
}

pub fn plan(plan: &Plan) -> Output {
    let builds: Vec<_> = plan
        .targets
        .iter()
        .map(|target| {
            let build = plan.build(target);
            json!({"target": target, "command": build.command, "output": build.output})
        })
        .collect();
    let app = &plan.manifest.app;
    let mut text = format!(
        "would publish {} ({}) {}\n  title  {}\n",
        app.name, app.id, plan.version, plan.title
    );
    for target in &plan.targets {
        let build = plan.build(target);
        let command = build.command.as_ref().map(|c| c.words().join(" "));
        text.push_str(&format!(
            "  {target}  {} → {}\n",
            command.as_deref().unwrap_or("nothing to run"),
            build.output
        ));
    }
    let json = json!({
        "dry_run": true, "app": app, "version": plan.version, "title": plan.title,
        "notes": plan.notes, "commit": plan.commit, "builds": builds,
    });
    Output::new(json, text)
}

pub fn release_json(store: &Store, release: &Release) -> Value {
    with(
        release.record(),
        json!({
            "source": release.source(),
            "key": release.key().id(),
            "state": store.state(release, &Target::current()),
            "pinned": store.is_pinned(&release.into()),
        }),
    )
}

fn state(store: &Store, release: &Release) -> String {
    let state = match store.state(release, &Target::current()) {
        State::Ready => "ready",
        State::Available => "available",
        State::Expired => "expired",
        State::NotForThisPlatform => "other platform",
    };
    let pinned = store.is_pinned(&release.into());
    format!("{state}{}", if pinned { ", pinned" } else { "" })
}

pub fn published(store: &Store, release: &Release) -> Output {
    let record = release.record();
    let bytes = record.payloads.iter().map(|p| p.size).sum();
    let text = format!(
        "published {}/{} \"{}\", {}\nrun it with: rampe run {} {}\n",
        record.app.id,
        record.release,
        record.title,
        size(bytes),
        record.app.id,
        record.release
    );
    Output::new(release_json(store, release), text)
}

pub fn releases(store: &Store, listing: &Listing) -> Output {
    let releases: Vec<_> = listing
        .releases
        .iter()
        .map(|r| release_json(store, r))
        .collect();
    let mut rows = vec![row([
        "APP", "RELEASE", "SOURCE", "VERSION", "STATE", "TITLE",
    ])];
    for release in &listing.releases {
        let ReleaseRecord {
            app,
            release: id,
            version,
            title,
            ..
        } = release.record();
        let state = state(store, release);
        let source = release.source().as_str();
        rows.push(row([
            app.id.as_str(),
            id.as_str(),
            source,
            version,
            &state,
            title,
        ]));
    }
    let mut text = match (releases.is_empty(), listing.refused.is_empty()) {
        (true, true) => "no releases yet, publish one with `rampe publish` or get some with `rampe source add` and `rampe sync`\n".to_owned(),
        (true, false) => String::new(),
        _ => table(rows),
    };
    text.extend(listing.refused.iter().map(refused_line));
    Output::new(
        json!({"releases": releases, "refused": listing.refused}),
        text,
    )
}

pub fn refused_line(refused: &Refused) -> String {
    let name = ReleaseRef {
        source: refused.source.clone(),
        app: refused.app.clone(),
        release: refused.release.clone(),
    };
    format!("refused {name}: {}\n", refused.reason)
}

/// One new release in the output of `sync` and `watch`.
pub fn release_line(store: &Store, release: &Release) -> String {
    let name = ReleaseRef::from(release);
    let title = &release.record().title;
    format!("{name} \"{title}\", {}\n", state(store, release))
}

/// What `sync` found per source, or why it found nothing.
pub fn synced(store: &Store, results: &[(Linked, Result<Synced, Error>)]) -> Output {
    let mut text = String::new();
    let mut json = Vec::new();
    for (source, result) in results {
        let name = &source.name;
        let (new, refused, error) = match result {
            Ok(synced) => (&synced.new[..], &synced.refused[..], None),
            Err(e) => (&[][..], &[][..], Some(e)),
        };
        text.push_str(&match (error, new.len()) {
            (Some(e), _) => format!("`{name}` failed: {e}\n"),
            (None, 0) => format!("nothing new from `{name}`\n"),
            (None, count) => format!("{count} new from `{name}`\n"),
        });
        text.extend(new.iter().map(|r| format!("  {}", release_line(store, r))));
        text.extend(refused.iter().map(|r| format!("  {}", refused_line(r))));
        let new: Vec<_> = new.iter().map(|r| release_json(store, r)).collect();
        let error = error.map(|e| json!({"kind": e.kind.name(), "message": e.message}));
        json.push(json!({"source": name, "new": new, "refused": refused, "error": error}));
    }
    Output::new(json!({"sources": json}), text)
}

fn source_json(source: &Linked) -> Value {
    let key = |k: &PublicKey| json!({"key": k.to_string(), "id": k.id()});
    let keys: Vec<_> = source.keys.iter().map(key).collect();
    json!({"name": source.name, "url": source.url, "keys": keys, "reports": source.reports})
}

pub fn sources(sources: &[Linked]) -> Output {
    let mut rows = vec![row(["NAME", "ADDRESS", "KEY"])];
    for source in sources {
        let keys: Vec<_> = source.keys.iter().map(PublicKey::id).collect();
        rows.push(row([
            source.name.as_str(),
            source.url.as_str(),
            &keys.join(", "),
        ]));
    }
    let text = match sources.is_empty() {
        true => "no sources yet. On the build machine, `rampe server invite` prints a link for `rampe source add`\n".to_owned(),
        false => table(rows),
    };
    let json: Vec<_> = sources.iter().map(source_json).collect();
    Output::new(json!({"sources": json}), text)
}

/// What somebody is about to trust.
pub fn source_details(source: &Linked) -> String {
    let keys: Vec<_> = source.keys.iter().map(PublicKey::id).collect();
    table(vec![
        row(["  name", source.name.as_str()]),
        row(["  address", source.url.as_str()]),
        row(["  fingerprint", &keys.join(", ")]),
    ])
}

pub fn source_done(source: &Linked, what: &str) -> Output {
    let json = json!({"source": source_json(source), "done": what});
    Output::new(json, format!("{what} the source `{}`\n", source.name))
}

pub fn invite(link: &Link, key: &PublicKey) -> Output {
    let text = format!(
        "{link}\n\nOn the other computer: rampe source add '{link}'\nIt should show the fingerprint {}\n",
        key.id()
    );
    let link = link.to_string();
    Output::new(
        json!({"link": link, "key": key.to_string(), "id": key.id()}),
        text,
    )
}

pub fn fetched(store: &Store, release: &Release, new: bool) -> Output {
    let name = ReleaseRef::from(release);
    let text = match new {
        true => format!(
            "{name} is ready, run it with: rampe run {} {}\n",
            name.app, name.release
        ),
        false => format!("{name} was here already\n"),
    };
    Output::new(release_json(store, release), text)
}

pub fn release(store: &Store, release: &Release) -> Output {
    let record = release.record();
    let mut text = format!("{}\n\n", record.title);
    let commit = record.commit.as_ref().map(|c| {
        let changes = if c.dirty {
            ", with uncommitted changes"
        } else {
            ""
        };
        format!("{}{changes}", c.id)
    });
    let key = format!("{}, trusted for `{}`", release.key().id(), release.source());
    text.push_str(&table(vec![
        row(["app", &format!("{} ({})", record.app.name, record.app.id)]),
        row(["release", record.release.as_str()]),
        row(["version", &record.version]),
        row(["state", &state(store, release)]),
        row(["created", &time(record.created)]),
        row(["commit", commit.as_deref().unwrap_or("unknown")]),
        row(["signed by", &key]),
    ]));
    if !record.notes.is_empty() {
        text.push_str(&format!("\n{}\n", record.notes.trim_end()));
    }
    let list = |title: &str, rows: Vec<Vec<String>>| match rows.is_empty() {
        true => String::new(),
        false => format!("\n{title}\n{}", table(rows)),
    };
    let targets = |action: &rampe_core::model::Action| -> String {
        let targets: Vec<_> = action.run.keys().map(Target::as_str).collect();
        targets.join(", ")
    };
    let actions = record.actions.iter();
    let actions = actions.map(|a| row(["  ", a.id.as_str(), &a.label, &targets(a)]));
    text.push_str(&list("actions", actions.collect()));
    let variants = record.variants.iter();
    let variants = variants.map(|v| row(["  ", v.id.as_str(), &v.label]));
    text.push_str(&list("variants", variants.collect()));
    let builds = record.payloads.iter();
    let builds = builds.map(|p| row(["  ", &target_name(p), &size(p.size), p.sha256.as_str()]));
    text.push_str(&list("payloads", builds.collect()));
    Output::new(release_json(store, release), text)
}

fn target_name(payload: &Payload) -> String {
    match &payload.target {
        Some(target) => target.to_string(),
        None => "source".to_owned(),
    }
}

pub struct Verified {
    pub release: ReleaseRef,
    /// Why it must not run, if so.
    pub reason: Option<String>,
    pub files: Vec<(Payload, FileState)>,
}

pub fn verified(results: &[Verified]) -> Output {
    let mut text = String::new();
    let mut json = Vec::new();
    for result in results {
        let files: Vec<_> = result
            .files
            .iter()
            .map(|(p, state)| with(state, json!({"target": p.target, "sha256": p.sha256})))
            .collect();
        let expired = result.files.iter().any(|(_, s)| *s == FileState::Expired);
        text.push_str(&match (&result.reason, expired) {
            (Some(reason), _) => format!("REFUSED  {reason}\n"),
            (None, true) => format!("ok       {}, some files expired\n", result.release),
            (None, false) => format!("ok       {}\n", result.release),
        });
        let more = json!({"ok": result.reason.is_none(), "reason": result.reason, "files": files});
        json.push(with(&result.release, more));
    }
    if results.is_empty() {
        text.push_str("no releases yet\n");
    }
    Output::new(json!({"releases": json}), text)
}

fn run_json(store: &Store, run: &RunRecord) -> Value {
    let dir = store.run_dir(&run.run);
    with(
        run,
        json!({"log": dir.join("output.log"), "files_dir": dir.join("files")}),
    )
}

fn outcome(run: &RunRecord) -> String {
    let time = run.ended.map(|ended| {
        let seconds = ended.duration_since(run.started).as_secs_f64();
        format!(" after {seconds:.1} s")
    });
    let what = match &run.outcome {
        Outcome::Running => "running".to_owned(),
        Outcome::Exited { code } => format!("exited with {code}"),
        Outcome::Killed { signal } => format!("ended by signal {signal}"),
        Outcome::Failed { error } => error.clone(),
        Outcome::Lost => "lost, its launcher was killed".to_owned(),
    };
    what + &time.unwrap_or_default()
}

/// Whose computer it ran on.
fn origin(run: &RunRecord) -> String {
    match &run.received {
        None => "here".to_owned(),
        Some(received) => received.login.clone().unwrap_or("elsewhere".to_owned()),
    }
}

fn sending(run: &RunRecord) -> String {
    let source = &run.release.source;
    match &run.report {
        Sending::Off => "stays here".to_owned(),
        Sending::Unsent => format!("not sent to `{source}` yet"),
        Sending::Sent { at } => format!("sent to `{source}` {}", time(*at)),
        Sending::Failed { reason, retry, .. } => {
            let next = match retry {
                true => "It is tried again with the next run or sync",
                false => "It is not tried again by itself",
            };
            format!("could not be sent to `{source}`: {reason}. {next}")
        }
    }
}

pub fn sending_line(run: &RunRecord) -> String {
    format!("report of {} {}\n", run.run, sending(run))
}

pub fn sent(store: &Store, runs: &[RunRecord]) -> Output {
    let text = match runs.is_empty() {
        true => "nothing is waiting to be sent\n".to_owned(),
        false => runs.iter().map(sending_line).collect(),
    };
    let json: Vec<_> = runs.iter().map(|r| run_json(store, r)).collect();
    Output::new(json!({"runs": json}), text)
}

pub fn runs(store: &Store, runs: &[RunRecord]) -> Output {
    let mut rows = vec![row([
        "RUN", "RELEASE", "ACTION", "VARIANT", "FROM", "OUTCOME", "NOTE",
    ])];
    for run in runs {
        rows.push(row([
            run.run.as_str(),
            &run.release.to_string(),
            run.action.as_str(),
            run.variant.as_ref().map_or("-", |v| v.as_str()),
            &origin(run),
            &outcome(run),
            run.note
                .as_deref()
                .unwrap_or("")
                .lines()
                .next()
                .unwrap_or(""),
        ]));
    }
    let text = match runs.is_empty() {
        true => "no runs yet, start one with `rampe run APP`\n".to_owned(),
        false => table(rows),
    };
    let json: Vec<_> = runs.iter().map(|r| run_json(store, r)).collect();
    Output::new(json!({"runs": json}), text)
}

pub fn run(store: &Store, run: &RunRecord) -> Output {
    let text = format!(
        "{} {}\nsee it with: rampe runs show {}\n",
        run.release,
        outcome(run),
        run.run
    );
    Output::new(run_json(store, run), text)
}

pub fn run_details(store: &Store, run: &RunRecord) -> Output {
    let dir = store.run_dir(&run.run);
    let log = dir.join("output.log");
    let mut rows = vec![
        row(["run", run.run.as_str()]),
        row(["release", &run.release.to_string()]),
        row(["action", run.action.as_str()]),
        row(["variant", run.variant.as_ref().map_or("-", |v| v.as_str())]),
        row(["started", &time(run.started)]),
        row(["outcome", &outcome(run)]),
        match &run.received {
            Some(received) => row([
                "received",
                &format!("from {} {}", origin(run), time(received.at)),
            ]),
            None => row(["report", &sending(run)]),
        },
        row(["note", run.note.as_deref().unwrap_or("-")]),
        row(["output", &log.display().to_string()]),
    ];
    for file in &run.files {
        let path = dir.join("files").join(&file.path);
        let shown = format!("{} ({})", path.display(), size(file.bytes));
        rows.push(row(["file", &shown]));
    }
    for file in &run.files_dropped {
        let shown = format!(
            "{} ({}), over the limit or no plain file",
            file.path,
            size(file.bytes)
        );
        rows.push(row(["not kept", &shown]));
    }
    let text = format!("{}\n{}", table(rows), last_lines(&log));
    Output::new(run_json(store, run), text)
}

/// The end of a log, at most 40 lines.
fn last_lines(log: &Path) -> String {
    let mut bytes = Vec::new();
    if let Ok(mut file) = File::open(log) {
        let length = file.metadata().map_or(0, |m| m.len());
        let start = SeekFrom::Start(length.saturating_sub(16 * 1024));
        let _ = file.seek(start).and_then(|_| file.read_to_end(&mut bytes));
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<_> = text.lines().collect();
    let last = &lines[lines.len().saturating_sub(40)..];
    last.iter().map(|line| format!("{line}\n")).collect()
}

pub fn usage(place: &str, more: Value, usage: &Usage) -> Output {
    let policy = &usage.policy;
    let mut text = format!(
        "{} in {}\n  payloads {}, unpacked {}, runs {}, temporary {}\n  downloads {}\n",
        size(usage.total),
        place,
        size(usage.payloads),
        size(usage.builds),
        size(usage.runs),
        size(usage.temporary),
        size(usage.downloads)
    );
    text.push_str(&format!(
        "policy: keep the newest {} per app and everything younger than {} days, at most {}\n",
        policy.keep_newest,
        policy.keep_days,
        size(policy.max_total_mb.saturating_mul(1_000_000))
    ));
    let mut releases = usage.releases.clone();
    releases.sort_by_key(|r| std::cmp::Reverse(r.bytes));
    let rows: Vec<_> = releases
        .iter()
        .map(|r| {
            let mut marks = Vec::new();
            marks.extend(r.pinned.then_some("pinned"));
            marks.extend(r.in_use.then_some("in use"));
            marks.extend((r.bytes == 0).then_some("expired"));
            row([&r.release.to_string(), &size(r.bytes), &marks.join(", ")])
        })
        .collect();
    text.push_str(&table(rows));
    Output::new(with(usage, more), text)
}

pub fn cleaned(cleaned: &Cleaned) -> Output {
    let mut json = to_json(cleaned);
    if let Some(Value::Array(releases)) = json.get_mut("releases") {
        for (json, decision) in releases.iter_mut().zip(&cleaned.releases) {
            *json = with(json, json!({"explanation": decision.reason.explain()}));
        }
    }
    let rows = cleaned.releases.iter().map(|decision| {
        let what = match (decision.keep, decision.frees) {
            (true, _) => "keep".to_owned(),
            (false, 0) => "expire, its files are shared".to_owned(),
            (false, bytes) => format!("expire, frees {}", size(bytes)),
        };
        let release = decision.release.to_string();
        row([&release, &what, decision.reason.explain()])
    });
    let mut text = table(rows.collect());
    if cleaned.unreferenced > 0 {
        let bytes = size(cleaned.unreferenced);
        text.push_str(&format!("{bytes} belong to no release and go too\n"));
    }
    let before = size(cleaned.total_before);
    let after = size(cleaned.total_after);
    text.push_str(
        &match (cleaned.total_after < cleaned.total_before, cleaned.dry_run) {
            (false, _) => format!("nothing to remove, the store has {before}\n"),
            (true, true) => format!("would shrink the store from {before} to {after}\n"),
            (true, false) => format!("shrank the store from {before} to {after}\n"),
        },
    );
    if cleaned.over_limit {
        text.push_str("still over the size limit: the rest is pinned, in use, the newest of its app, runs or downloads\n");
    }
    Output::new(json, text)
}
