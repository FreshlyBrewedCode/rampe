//! What each command prints, as text for people and as JSON for programs.
//!
//! The JSON is an interface: add fields freely, but don't rename or remove any.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use rampe_core::Error;
use rampe_core::cleanup::{Cleaned, LastCleanup, Settings, Usage, explain_blocked};
use rampe_core::github::Repository;
use rampe_core::keys::PublicKey;
use rampe_core::link::Link;
use rampe_core::linked::Preparation;
use rampe_core::model::{
    Action, Id, Payload, PlainPath, ReleaseCheckout, ReleaseRecord, SourceBuild, Target, Variant,
    arguments, is_deceptive, size_text as size,
};
use rampe_core::publish::Plan;
use rampe_core::release::Release;
use rampe_core::report::Sending;
use rampe_core::repositories::{Added, KnownRepository};
use rampe_core::run::{MadeHere, Outcome, RunListing, RunRecord};
use rampe_core::source::{Listing, Refused};
use rampe_core::store::{FileState, ReleaseRef, State, Store};
use rampe_core::sync::Synced;
use serde::Serialize;
use serde_json::{Value, json};

use crate::building::Built;
use crate::github;
use crate::network::Prepared;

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
        escaped(format!("{:#}\n", self.json))
    }
}

/// Text for a terminal. Reports and errors can come from other computers, and control characters
/// could rewrite what the screen shows.
pub fn printable(text: &str) -> String {
    rampe_core::model::printable(text)
}

/// JSON may have such characters as they are inside of strings, and then a terminal obeys them.
fn escaped(json: String) -> String {
    match json.chars().any(|c| is_deceptive(c) && c != '\n') {
        false => json,
        true => json
            .chars()
            .map(|c| match is_deceptive(c) && c != '\n' {
                // JSON writes those above U+FFFF as two.
                true => (c.encode_utf16(&mut [0; 2]).iter())
                    .map(|unit| format!("\\u{unit:04x}"))
                    .collect(),
                false => c.to_string(),
            })
            .collect(),
    }
}

/// One document in one line.
pub fn json_line(value: &Value) -> String {
    escaped(format!("{value}\n"))
}

/// Text that may have several lines and may be somebody else's, after words of ours. The bar shows
/// that the further lines belong to it. Otherwise they could pass for something that Rampe says.
pub fn continued(text: &str) -> String {
    text.trim_end().replace('\n', "\n  | ")
}

/// The same for a text that stands alone.
fn quoted(text: &str) -> String {
    text.lines().map(|line| format!("| {line}\n")).collect()
}

/// The start of a text, for one row of a list.
fn brief(text: &str) -> String {
    let line = text.lines().next().unwrap_or("");
    let mut short: String = line.chars().take(WIDEST).collect();
    if short.len() < text.trim_end().len() {
        short.push_str(" …");
    }
    short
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

/// A longer cell doesn't push the next column further away for all rows.
const WIDEST: usize = 100;

/// Columns as wide as their longest cell. Further lines of a cell come below it, after a bar.
pub fn table(rows: Vec<Vec<String>>) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let width = |column: usize| {
        let cells = rows.iter().filter_map(|row| row.get(column));
        let widths = cells.flat_map(|cell| cell.lines().map(|line| line.chars().count()));
        widths.max().unwrap_or(0).min(WIDEST)
    };
    let widths: Vec<_> = (0..columns).map(width).collect();
    let mut text = String::new();
    for row in &rows {
        let mut first = String::new();
        let mut further = String::new();
        let mut start = 0;
        for (cell, width) in row.iter().zip(&widths) {
            let mut lines = cell.lines();
            let line = lines.next().unwrap_or("");
            let gap = (width + 2).saturating_sub(line.chars().count()).max(2);
            first.push_str(line);
            // Not `{line:width$}`: that panics for widths over 65535.
            first.push_str(&" ".repeat(gap));
            for line in lines {
                further.push_str(&format!("{}| {line}\n", " ".repeat(start)));
            }
            start += width + 2;
        }
        text.push_str(first.trim_end());
        text.push('\n');
        text.push_str(&further);
    }
    text
}

fn row<const N: usize>(cells: [&str; N]) -> Vec<String> {
    cells.map(str::to_owned).to_vec()
}

pub fn time(at: jiff::Timestamp) -> String {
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
    if let Some(revision) = &plan.revision {
        text.push_str(&format!("  revision  {revision}\n"));
    }
    if let Some(checkout) = &plan.checkout {
        text.push_str(&format!("  branch  {}\n", branch_place(checkout)));
        text.push_str(&compiled(plan));
    }
    for target in &plan.targets {
        let build = plan.build(target);
        let command = build.command.as_ref().map(|c| c.words().join(" "));
        text.push_str(&format!(
            "  {target}  {} → {}\n",
            command.as_deref().unwrap_or("nothing to run"),
            build.output
        ));
    }
    if let Some(source) = &plan.source {
        let (count, bytes) = (source.count(), size(source.bytes()));
        text.push_str(&format!("  source  {count} files, {bytes}\n"));
    }
    if let Some(says) = &plan.source_build {
        text.push_str(&table(source_build(says)));
    }
    let source = plan.source.as_ref().map(|source| {
        json!({"files": source.count(), "bytes": source.bytes(), "unpublished": plan.unpublished})
    });
    let json = json!({
        "source_payload": source, "source_build": plan.source_build,
        "dry_run": true, "app": app, "version": plan.version, "title": plan.title,
        "notes": plan.notes, "commit": plan.commit, "revision": plan.revision, "builds": builds,
        "checkout": plan.checkout, "checkout_files": plan.compiled,
    });
    Output::new(json, text)
}

fn branch_place(checkout: &ReleaseCheckout) -> String {
    match &checkout.repository {
        Some(repository) => format!("{} of {repository}", checkout.branch),
        None => checkout.branch.to_string(),
    }
}

/// Where the files come from that somebody needs who opens the branch, and why something is built.
fn compiled(plan: &Plan) -> String {
    let mut text = String::new();
    for file in &plan.compiled {
        let place = match (&file.release, &file.why) {
            (Some(release), _) => format!("is in {release}"),
            (None, Some(why)) => why.clone(),
            (None, None) => continue,
        };
        text.push_str(&format!("  {} for {}: {place}\n", file.file, file.target));
    }
    if plan.builds_nothing() {
        text.push_str("  nothing has to be built\n");
    }
    text
}

/// For somebody who may think that the release says it.
pub fn unpublished(plan: &Plan) -> Option<String> {
    let missing = plan.unpublished.iter().map(|n| format!("`{n}`"));
    let missing: Vec<_> = missing.collect();
    (!missing.is_empty()).then(|| {
        format!(
            "the release carries the source, but not what [source] says with {}, because no action in [source.run] runs on the platforms that this is published for. No launcher can build it",
            missing.join(", ")
        )
    })
}

/// What a release says about its source, for people. `left_out` can be long, and `--json` has all.
fn source_build(says: &SourceBuild) -> Vec<Vec<String>> {
    const MOST: usize = 10;
    let path = |path: &PlainPath| arguments(&[path.to_string()]);
    let mut rows = Vec::new();
    let mut add = |name: &str, text: String| rows.push(row(["  ", name, &text]));
    if let Some(dir) = &says.dir {
        add("directory", path(dir));
    }
    if !says.left_out.is_empty() {
        let first = says.left_out.iter().take(MOST).map(path);
        let more = match says.left_out.len().saturating_sub(MOST) {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        let first: Vec<_> = first.collect();
        add("left out", format!("{}{more}", first.join(", ")));
    }
    if !says.run.is_empty() {
        let targets = says.targets.as_ref();
        let targets = targets.map(|t| t.iter().map(Target::as_str).collect::<Vec<_>>());
        let targets = targets.map_or_else(|| "every platform".to_owned(), |t| t.join(", "));
        add("built on", targets);
    }
    if let Some(needs) = &says.needs {
        // In quotes, because these are the publisher's words.
        add("needs", Value::from(needs.as_str()).to_string());
    }
    if let Some(command) = &says.build {
        add("build", arguments(command.words()));
    }
    for (action, command) in &says.run {
        add(&format!("run {action}"), arguments(command.words()));
    }
    rows
}

/// The source that a release carries, in the words of the JSON. `source` is taken by where the
/// release is from.
fn source_payload(store: &Store, release: &Release) -> Value {
    let payload = release.record().source().map(|p| {
        json!({"size": p.size, "unpacked_size": p.unpacked_size, "here": store.has_file(&p.sha256)})
    });
    payload.unwrap_or_default()
}

pub fn release_json(store: &Store, release: &Release) -> Value {
    with(
        release.record(),
        json!({
            "source": release.source(),
            "repository": release.repository(),
            "key": release.key().id(),
            "state": store.state(release, &Target::current()),
            "pinned": store.is_pinned(&release.into()),
            "source_payload": source_payload(store, release),
            "source_build": release.record().source_build,
        }),
    )
}

fn state(store: &Store, release: &Release) -> String {
    let state = match store.state(release, &Target::current()) {
        State::Ready => "ready",
        State::Available => "available",
        State::Expired => "expired",
        State::BuildingNotAllowed => "building not allowed",
        State::NeedsBuilding => "needs building",
        State::BuiltHere => "built here",
        State::NotForThisPlatform => "other platform",
        State::OnlyBranch => "opens as a branch",
    };
    let pinned = store.is_pinned(&release.into());
    format!("{state}{}", if pinned { ", pinned" } else { "" })
}

pub fn published(store: &Store, plan: &Plan, release: &Release) -> Output {
    let record = release.record();
    let name = ReleaseRef::from(release);
    let short = format!("{}/{}", name.app, name.release);
    let bytes = record.payloads.iter().map(|p| p.size).sum();
    let source = match record.source() {
        Some(source) => format!(", {} of it source", size(source.size)),
        None => String::new(),
    };
    let what = match record.is_only_branch() {
        true => "nothing was built".to_owned(),
        false => format!("{}{source}", size(bytes)),
    };
    let mut text = format!("published {short} \"{}\", {what}\n", record.title);
    text.push_str(&compiled(plan));
    if !record.is_only_branch() {
        let (app, id) = (&name.app, &name.release);
        text.push_str(&format!("run it with: rampe run {app} {id}\n"));
    }
    if let Some(checkout) = &record.checkout {
        let label = plan.manifest.checkout.as_ref().map(|c| c.label.as_str());
        text.push_str(&opening(&short, checkout, label));
    }
    let output = Output::new(release_json(store, release), text);
    match record.checkout {
        Some(_) => output.and("checkout_files", &plan.compiled),
        None => output,
    }
}

/// What somebody does with a release that names a branch, and what the one who published it does
/// meanwhile.
fn opening(release: &str, checkout: &ReleaseCheckout, label: Option<&str>) -> String {
    let branch = &checkout.branch;
    let button = label.map_or(String::new(), |label| {
        format!("the button \"{label}\" on its page, or: ")
    });
    format!(
        "open it with {button}rampe project open --release {release}\nchanges come back on `rampe/{branch}/…`, `git fetch` gets them. Go on in `{branch}` meanwhile: another branch is another folder for them\n"
    )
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
    format!("refused {name}: {}\n", continued(&refused.reason))
}

/// One new release in the output of `sync` and `watch`.
pub fn release_line(store: &Store, release: &Release) -> String {
    let name = ReleaseRef::from(release);
    let title = &release.record().title;
    format!("{name} \"{title}\", {}\n", state(store, release))
}

/// What `sync` found per source, or why it found nothing.
pub fn synced(store: &Store, results: &[(Added, Result<Synced, Error>)]) -> Output {
    let mut text = String::new();
    let mut json = Vec::new();
    for (source, result) in results {
        let name = source.name();
        let (new, refused, error) = match result {
            Ok(synced) => (&synced.new[..], &synced.refused[..], None),
            Err(e) => (&[][..], &[][..], Some(e)),
        };
        let unfinished = result.as_ref().ok().and_then(|s| s.unfinished.as_ref());
        let has_none = refused.is_empty()
            && unfinished.is_none()
            && store.apps_of(name).is_ok_and(|apps| apps.is_empty());
        text.push_str(&match (error, new.len()) {
            (Some(e), _) => format!("`{name}` failed: {}\n", continued(&e.message)),
            (None, 0) => match source.repository() {
                Some(repository) if has_none => {
                    format!("nothing from `{name}`, {repository} has no Rampe release yet\n")
                }
                _ => format!("nothing new from `{name}`\n"),
            },
            (None, count) => format!("{count} new from `{name}`\n"),
        });
        text.extend(new.iter().map(|r| format!("  {}", release_line(store, r))));
        text.extend(refused.iter().map(|r| format!("  {}", refused_line(r))));
        text.extend(unfinished.map(|why| format!("  {why}\n")));
        let new: Vec<_> = new.iter().map(|r| release_json(store, r)).collect();
        let error = error.map(|e| json!({"kind": e.kind.name(), "message": e.message}));
        let unfinished = unfinished.map(|why| with(why, json!({"message": why.to_string()})));
        json.push(json!({
            "source": name, "new": new, "refused": refused, "error": error,
            "unfinished": unfinished,
        }));
    }
    Output::new(json!({"sources": json}), text)
}

pub fn source_json(store: &Store, source: &Added) -> Result<Value, Error> {
    let same = json!({
        "prepare": prepared(store, source)?,
        "prepare_new_apps": source.preparing().new_apps,
        "build": store.allows_building(source.name()),
    });
    let source = match source {
        Added::Server(linked) => linked,
        Added::GitHub(linked) => return Ok(with(&github::source_json(store, linked), same)),
    };
    let key = |k: &PublicKey| json!({"key": k.to_string(), "id": k.id()});
    let keys: Vec<_> = source.keys.iter().map(key).collect();
    let json = json!({
        "name": source.name,
        "kind": "build-server",
        "url": source.url,
        "repository": null,
        "keys": keys,
        "reports": source.reports,
    });
    Ok(with(&json, same))
}

/// What is prepared of each app that is known, whether somebody chose that or not.
fn prepared(store: &Store, source: &Added) -> Result<BTreeMap<Id, Preparation>, Error> {
    let mut apps = store.apps_of(source.name())?;
    apps.extend(source.preparing().apps.keys().cloned());
    let what = |app: Id| (app.clone(), source.preparing().of(&app));
    Ok(apps.into_iter().map(what).collect())
}

fn building_use(store: &Store, name: &Id) -> &'static str {
    match store.allows_building(name) {
        true => "  its releases may be built from source on this computer\n",
        false => "  its releases are not built on this computer\n",
    }
}

/// How a source is used, in lines below its name.
fn source_use(store: &Store, source: &Added) -> Result<String, Error> {
    let mut text = match source {
        Added::Server(linked) if linked.reports => "  reports and notes go there\n".to_owned(),
        Added::Server(_) => "  gets no reports and no notes\n".to_owned(),
        Added::GitHub(linked) => format!(
            "  {}\n  runs of its releases stay on this computer, nobody takes reports there\n",
            github::token_use(store, linked)
        ),
    };
    for (app, what) in prepared(store, source)? {
        text.push_str(&format!("  prepares {what} of {app}\n"));
    }
    let new_apps = source.preparing().new_apps;
    text.push_str(&format!(
        "  prepares {new_apps} of apps that appear later\n"
    ));
    text.push_str(building_use(store, source.name()));
    Ok(text)
}

pub fn sources(
    store: &Store,
    sources: &[Added],
    unusable: &[KnownRepository],
) -> Result<Output, Error> {
    let mut rows = vec![row(["NAME", "ADDRESS", "KEY", "REPORTS", "BUILDS HERE"])];
    for source in sources {
        let keys: Vec<_> = source.keys().iter().map(PublicKey::id).collect();
        let reports = matches!(source, Added::Server(linked) if linked.reports);
        let word = |yes: bool| if yes { "yes" } else { "no" };
        rows.push(row([
            source.name().as_str(),
            &place(source),
            &keys.join(", "),
            word(reports),
            word(store.allows_building(source.name())),
        ]));
    }
    let mut prepares = String::new();
    for source in sources {
        if let Added::GitHub(linked) = source
            && store.token_state(linked).is_some()
        {
            let token = github::token_use(store, linked);
            prepares.push_str(&format!("{} {token}\n", linked.name));
        }
        for (app, what) in prepared(store, source)? {
            if what != Preparation::Nothing {
                prepares.push_str(&format!("prepares {what} of {}/{app}\n", source.name()));
            }
        }
    }
    let text = match sources.is_empty() {
        true => "no sources yet. On the build machine, `rampe server invite` prints a link for `rampe source add`\n".to_owned(),
        false => table(rows) + &prepares,
    };
    github::warn(unusable);
    let json = sources.iter().map(|source| source_json(store, source));
    let json: Vec<_> = json.collect::<Result<_, _>>()?;
    let unusable = github::unusable_json(unusable);
    Ok(Output::new(
        json!({"sources": json, "unusable": unusable}),
        text,
    ))
}

/// Where a source is.
fn place(source: &Added) -> String {
    match source {
        Added::Server(linked) => linked.url.to_string(),
        Added::GitHub(linked) => github::place(linked),
    }
}

pub fn source(store: &Store, source: &Added) -> Result<Output, Error> {
    let text = source_details(source) + &source_use(store, source)?;
    Ok(Output::new(source_json(store, source)?, text))
}

/// What was published on this computer, which is no source that somebody added. `done` is what was
/// done about it.
pub fn local(store: &Store, done: Option<&str>) -> Result<Output, Error> {
    let name: Id = Store::LOCAL.parse()?;
    let key = store.public_key()?;
    let source = json!({
        "name": name,
        "kind": "local",
        "url": null,
        "repository": null,
        "keys": [{"key": key.to_string(), "id": key.id()}],
        "reports": false,
        "prepare": {},
        "prepare_new_apps": Preparation::Nothing,
        "build": store.allows_building(&name),
    });
    let first = match done {
        Some("changed") => format!("changed `{name}`\n"),
        Some(_) => format!("`{name}` was like that already\n"),
        None => format!("  {name}, published here with the key {}\n", key.id()),
    };
    let json = match done {
        Some(done) => json!({"source": source, "done": done}),
        None => source,
    };
    Ok(Output::new(json, first + building_use(store, &name)))
}

/// What is said about removing a source whose file can't be read.
pub fn source_gone(name: &Id) -> Output {
    let text = format!("removed the source `{name}`, which couldn't be read\n");
    Output::new(json!({"source": {"name": name}, "done": "removed"}), text)
}

/// What somebody is about to trust.
pub fn source_details(source: &Added) -> String {
    let keys: Vec<_> = source.keys().iter().map(PublicKey::id).collect();
    table(vec![
        row(["  name", source.name().as_str()]),
        row(["  address", &place(source)]),
        row(["  fingerprint", &keys.join(", ")]),
    ])
}

pub fn source_done(store: &Store, source: &Added, what: &str) -> Result<Output, Error> {
    let json = json!({"source": source_json(store, source)?, "done": what});
    let name = source.name();
    let text = match what {
        "renamed" => {
            format!("the source is called `{name}` now, and so are its releases and runs\n")
        }
        "changed" => format!(
            "changed the source `{name}`\n{}",
            source_use(store, source)?
        ),
        "unchanged" => format!(
            "the source `{name}` was like that already\n{}",
            source_use(store, source)?
        ),
        _ => format!("{what} the source `{name}`\n"),
    };
    Ok(Output::new(json, text))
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

/// Adds to the output of `sync` what was downloaded ahead of time, and what wasn't.
pub fn prepared_ahead(store: &Store, prepared: &Prepared, output: &mut Output) {
    let Prepared {
        done,
        failed,
        left,
        no_room,
        disk_full,
    } = prepared;
    let mut not = Vec::new();
    for (name, e) in failed {
        output.text += &format!("{name} couldn't be prepared: {}\n", continued(&e.message));
        let error = json!({"kind": e.kind.name(), "message": e.message});
        not.push(not_prepared(name, error));
    }
    let mut whys: Vec<(&str, usize)> = Vec::new();
    for (name, e) in left {
        let why = format!("not tried after that: {}", e.message);
        not.push(not_prepared(
            name,
            json!({"kind": e.kind.name(), "message": why}),
        ));
        match whys
            .iter_mut()
            .find(|(source, _)| *source == name.source.as_str())
        {
            Some((_, count)) => *count += 1,
            None => whys.push((name.source.as_str(), 1)),
        }
    }
    for (source, count) in whys {
        let releases = match count {
            1 => "1 more release",
            _ => &format!("{count} more releases"),
        };
        output.text += &format!("{releases} from {source} left for another time\n");
    }
    let full = "the size limit of the store leaves no room for it, see `rampe storage policy`";
    let disk = "there is too little free space on the disk";
    let no_room = no_room.iter().map(|release| (release, full));
    let disk_full = disk_full.iter().map(|release| (release, disk));
    for (release, why) in no_room.chain(disk_full) {
        let name = ReleaseRef::from(release);
        output.text += &format!("{name} wasn't prepared: {why}\n");
        not.push(not_prepared(
            &name,
            json!({"kind": "unavailable", "message": why}),
        ));
    }
    for release in done {
        output.text += &format!("prepared {}", release_line(store, release));
    }
    if (done.len(), not.len()) == (0, 0) {
        output.text += "nothing to prepare\n";
    }
    let done: Vec<_> = done.iter().map(|r| release_json(store, r)).collect();
    output.json["prepared"] = done.into();
    output.json["not_prepared"] = not.into();
}

fn not_prepared(name: &ReleaseRef, error: Value) -> Value {
    json!({"source": name.source, "app": name.app, "release": name.release, "error": error})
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

/// After getting the source of a release.
pub fn fetched_source(store: &Store, release: &Release, new: bool) -> Output {
    let name = ReleaseRef::from(release);
    let text = match new {
        true => format!(
            "the source of {name} is here, put it into a new directory with: rampe releases unpack {name} DIR\n"
        ),
        false => format!("the source of {name} was here already\n"),
    };
    Output::new(release_json(store, release), text)
}

/// What a build here and what comes of it start, before any of it does. The words are those of the
/// release and may have any character.
pub fn commands(name: &ReleaseRef, says: &SourceBuild, action: Option<&Id>) -> String {
    let mut rows = Vec::new();
    if let Some(needs) = &says.needs {
        rows.push(row([
            "  ",
            "needs",
            &Value::from(needs.as_str()).to_string(),
        ]));
    }
    let build = says.build.as_ref();
    let build = build.map_or("nothing to do".to_owned(), |c| arguments(c.words()));
    rows.push(row(["  ", "build", &build]));
    for (id, command) in &says.run {
        if action.is_none_or(|action| action == id) {
            rows.push(row([
                "  ",
                &format!("run {id}"),
                &arguments(command.words()),
            ]));
        }
    }
    format!(
        "building {name} on this computer, with its commands:\n{}",
        table(rows)
    )
}

/// After a build on this computer.
pub fn built(store: &Store, release: &Release, built: &Built) -> Output {
    let name = ReleaseRef::from(release);
    let (done, text) = match built.new {
        true => ("built", format!("built {name} on this computer")),
        false => ("unchanged", format!("{name} was built here already")),
    };
    let text = format!(
        "{text}, run it with: rampe run {} {}\n",
        name.app, name.release
    );
    let json = with(
        &release_json(store, release),
        json!({"done": done, "run": built.run}),
    );
    Output::new(json, text)
}

pub fn unpacked(release: &Release, dir: &Path) -> Output {
    let name = ReleaseRef::from(release);
    // JSON has only Unicode text, and the name of a directory can be anything.
    let dir = dir.display().to_string();
    let json = with(&name, json!({"done": "unpacked", "dir": dir}));
    Output::new(json, format!("the source of {name} is in {dir}\n"))
}

pub fn release(store: &Store, release: &Release) -> Output {
    let record = release.record();
    let name = ReleaseRef::from(release);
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
    let mut rows = vec![
        row(["app", &format!("{} ({})", record.app.name, record.app.id)]),
        row(["release", record.release.as_str()]),
        row(["version", &record.version]),
        row(["state", &state(store, release)]),
        row(["created", &time(record.created)]),
    ];
    let checkout = record.checkout.as_ref();
    rows.extend(checkout.map(|c| row(["branch", &branch_place(c)])));
    rows.extend(record.revision.as_ref().map(|r| row(["revision", r])));
    let repository = release.repository().map(Repository::as_str);
    rows.extend(repository.map(|r| row(["on GitHub", r])));
    rows.extend(record.source().map(|source| {
        let place = match store.has_file(&source.sha256) {
            true => format!("is here, `rampe releases unpack {name} DIR`"),
            false if store.source_is_gone(release, &Target::current()) => "is gone".to_owned(),
            false => format!("not here, `rampe fetch {name} --source`"),
        };
        let (packed, unpacked) = (size(source.size), size(source.unpacked_size));
        row(["source", &format!("{packed}, unpacked {unpacked}, {place}")])
    }));
    rows.extend([
        row(["commit", commit.as_deref().unwrap_or("unknown")]),
        row(["signed by", &key]),
    ]);
    text.push_str(&table(rows));
    let target = Target::current();
    if record.build(&target).is_none()
        && let Some(line) = store.about_source(release, &target)
    {
        text.push_str(&format!("\n{line}\n"));
        let needs = store.about_needs(release, &target);
        text.push_str(&needs.map_or_else(String::new, |line| format!("{line}\n")));
    }
    if !record.notes.is_empty() {
        text.push_str(&format!("\n{}", quoted(record.notes.trim_end())));
    }
    let list = |title: &str, rows: Vec<Vec<String>>| match rows.is_empty() {
        true => String::new(),
        false => format!("\n{title}\n{}", table(rows)),
    };
    let targets = |action: &Action| -> String {
        let targets: Vec<_> = action.run.keys().map(Target::as_str).collect();
        targets.join(", ")
    };
    let actions = record.actions.iter();
    let actions = actions.map(|a| row(["  ", a.id.as_str(), &a.label, &targets(a), &how(a)]));
    text.push_str(&list("actions", actions.collect()));
    let variants = record.variants.iter();
    let variants = variants.map(|v| row(["  ", v.id.as_str(), &v.label, &purpose(v)]));
    text.push_str(&list("variants", variants.collect()));
    let builds = record.payloads.iter();
    let builds = builds.map(|p| row(["  ", &target_name(p), &size(p.size), p.sha256.as_str()]));
    text.push_str(&list("payloads", builds.collect()));
    let says = record.source_build.as_ref();
    text.push_str(&list("source", says.map(source_build).unwrap_or_default()));
    Output::new(release_json(store, release), text)
}

/// What is special about starting an action.
fn how(action: &Action) -> String {
    let mut how = Vec::new();
    match (&action.default_variant, action.requires_variant) {
        (Some(variant), _) => how.push(format!("as {variant} by default")),
        (None, true) => how.push("needs a variant".to_owned()),
        (None, false) => {}
    }
    if action.hidden {
        how.push("hidden".to_owned());
    }
    how.join(", ")
}

fn purpose(variant: &Variant) -> String {
    let ids = |ids: &Vec<Id>| ids.iter().map(Id::as_str).collect::<Vec<_>>().join(", ");
    let of = variant.actions.as_ref().map(ids);
    of.map_or_else(String::new, |of| format!("only for {of}"))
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
            .map(|(p, state)| {
                with(
                    state,
                    json!({"kind": p.kind, "target": p.target, "sha256": p.sha256}),
                )
            })
            .collect();
        let expired = result.files.iter().any(|(_, s)| *s == FileState::Expired);
        text.push_str(&match (&result.reason, expired) {
            (Some(reason), _) => format!("REFUSED  {}\n", continued(reason)),
            (None, true) => format!("ok       {}, some files are not here\n", result.release),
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
    let state = |sending: &Sending| match (sending, run.why_it_stays()) {
        (Sending::Off, Some(why)) => with(sending, json!({"reason": why})),
        _ => to_json(sending),
    };
    with(
        run,
        json!({
            // Also when there are none, and the record leaves them out.
            "args": run.args,
            "report": state(&run.report),
            "note_report": state(&run.note_report),
            "log": dir.join("output.log"),
            "files_dir": dir.join("files"),
        }),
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

fn sending(run: &RunRecord, what: &Sending) -> String {
    let source = &run.release.source;
    match what {
        Sending::Off => match &run.repository {
            None => "stays here".to_owned(),
            Some(repository) => {
                format!("stays here, nobody takes reports for {repository} on GitHub")
            }
        },
        Sending::Unsent => format!("not sent to `{source}` yet"),
        Sending::Sent { at } => format!("sent to `{source}` {}", time(*at)),
        Sending::Failed { reason, retry, .. } => {
            let next = match retry {
                true => "It is tried again with the next run or sync".to_owned(),
                false => format!(
                    "It is not tried again by itself, only with `rampe runs send {}`",
                    run.run
                ),
            };
            format!("could not be sent to `{source}`: {reason}. {next}")
        }
        Sending::ServerTooOld { reason, .. } => format!(
            "could not be sent to `{source}`: {reason}. It is tried again with the next sync"
        ),
    }
}

/// Where the note is, if there is or was one.
fn note_state(run: &RunRecord) -> Option<String> {
    if let Some(received) = &run.received {
        let note = received.note.as_ref()?;
        let login = note.login.as_deref().unwrap_or("elsewhere");
        let what = match run.note {
            Some(_) => "arrived",
            None => "removed",
        };
        return Some(format!("{what} from {login} {}", time(note.at)));
    }
    let nothing = run.note.is_none() && run.note_report == Sending::Off;
    let with_report = run.note_report == Sending::Unsent
        && matches!(run.report, Sending::Unsent | Sending::Failed { .. });
    match (nothing, with_report) {
        (true, _) => None,
        (_, true) => Some("goes with the report".to_owned()),
        _ => Some(sending(run, &run.note_report)),
    }
}

/// What came of sending: one line for the report, and one for the note if that has a state of its
/// own.
pub fn sending_lines(run: &RunRecord) -> String {
    let line = |what: &str, state| {
        let state = continued(&sending(run, state));
        format!("{what} of {} {state}\n", run.run)
    };
    let mut lines = line("report", &run.report);
    if matches!(run.report, Sending::Sent { .. }) && run.note_report != Sending::Off {
        lines.push_str(&line("note", &run.note_report));
    }
    lines
}

/// The same for all that were tried for one source. Many old notes can wait for one update.
pub fn all_sending_lines(runs: &[RunRecord]) -> String {
    let too_old = |run: &&RunRecord| matches!(run.note_report, Sending::ServerTooOld { .. });
    let (old, others): (Vec<_>, Vec<_>) = runs.iter().partition(too_old);
    let mut lines: String = others.into_iter().map(sending_lines).collect();
    match &old[..] {
        [] => {}
        [one] => lines.push_str(&sending_lines(one)),
        [first, ..] => {
            let state = continued(&sending(first, &first.note_report));
            lines.push_str(&format!(
                "{} notes, one of them of {} {state}\n",
                old.len(),
                first.run
            ));
        }
    }
    lines
}

pub fn sent(store: &Store, runs: &[RunRecord]) -> Output {
    let text = match runs.is_empty() {
        true => "nothing is waiting to be sent\n".to_owned(),
        false => runs.iter().map(sending_lines).collect(),
    };
    let json: Vec<_> = runs.iter().map(|r| run_json(store, r)).collect();
    Output::new(json!({"runs": json}), text)
}

pub fn runs(store: &Store, listing: &RunListing) -> Output {
    let runs = &listing.runs;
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
            &brief(&outcome(run)),
            &brief(run.note.as_deref().unwrap_or("")),
        ]));
    }
    let text = match runs.is_empty() {
        true => "no runs yet, start one with `rampe run APP`\n".to_owned(),
        false => table(rows),
    };
    let json: Vec<_> = runs.iter().map(|r| run_json(store, r)).collect();
    let unreadable = &listing.unreadable;
    Output::new(json!({"runs": json, "unreadable": unreadable}), text)
}

pub fn run(store: &Store, run: &RunRecord) -> Output {
    let text = format!(
        "{} {}\nsee it with: rampe runs show {}\n",
        run.release,
        continued(&outcome(run)),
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
    ];
    rows.extend(run.made_here.map(|made| {
        let place = match run.received {
            Some(_) => "the computer that it is from",
            None => "this computer",
        };
        let what = match made {
            MadeHere::Build => format!("this was the build, on {place}"),
            MadeHere::Run => format!("from source, on {place}"),
        };
        row(["built", &what])
    }));
    if !run.args.is_empty() {
        rows.push(row(["arguments", &arguments(&run.args)]));
    }
    rows.extend([
        row(["started", &time(run.started)]),
        row(["outcome", &outcome(run)]),
        match &run.received {
            Some(received) => row([
                "received",
                &format!("from {} {}", origin(run), time(received.at)),
            ]),
            None => row(["report", &sending(run, &run.report)]),
        },
        row(["note", run.note.as_deref().unwrap_or("-")]),
        row(["output", &log.display().to_string()]),
    ]);
    if let Some(state) = note_state(run) {
        // Above the note, which can have any number of lines.
        rows.insert(rows.len() - 2, row(["note state", &state]));
    }
    for file in &run.files {
        let path = dir.join("files").join(&file.path);
        let shown = format!("{} ({})", path.display(), size(file.bytes));
        rows.push(row(["file", &shown]));
    }
    for file in &run.files_dropped {
        let shown = format!(
            "{} ({}), over the limit, no plain file, or a name that a report can't have",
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
    quoted(&last.join("\n"))
}

/// What goes in a cleanup, and when there is one.
fn policy_text(settings: &Settings, last: Option<&LastCleanup>) -> String {
    let policy = &settings.policy;
    let mut text = format!(
        "policy: keep the newest {} per app and everything younger than {} days, at most {} without runs. At most {} reports with {}\n",
        policy.keep_newest,
        policy.keep_days,
        size(policy.max_total_mb.saturating_mul(1_000_000)),
        policy.max_reports,
        size(policy.max_reports_mb.saturating_mul(1_000_000))
    );
    text.push_str(match settings.automatic {
        true => "cleans up by itself\n",
        false => "cleans up only when asked\n",
    });
    if let Some(last) = last {
        let who = if last.automatic { ", by itself" } else { "" };
        let what = match (last.expired, last.freed) {
            (0, 0) => "nothing to remove".to_owned(),
            (expired, freed) => format!("freed {}, releases expired: {expired}", size(freed)),
        };
        text.push_str(&format!("last cleanup {}{who}: {what}\n", time(last.at)));
    }
    text
}

/// How a store cleans up.
pub struct Known {
    pub place: String,
    pub settings: Settings,
    pub last: Option<LastCleanup>,
    /// For a build server: whether it lets this computer change it, if it says so.
    pub remote: Option<Option<bool>>,
    /// After a change.
    pub planned: Option<Cleaned>,
}

pub fn policy(known: &Known, changed: bool) -> Output {
    let mut json = with(&known.settings, json!({"last_cleanup": known.last}));
    let mut text = format!(
        "{}\n{}",
        known.place,
        policy_text(&known.settings, known.last.as_ref())
    );
    if let Some(remote) = known.remote {
        text.push_str(match remote {
            Some(true) => "launchers can change this\n",
            Some(false) => {
                "launchers can't change this. `remote_policy = true` in `server.toml` there allows it\n"
            }
            None => "its Rampe is too old for changing this from here\n",
        });
        json = with(&json, json!({"remote_policy": remote}));
    }
    if let Some(planned) = &known.planned {
        let planned = cleaned(planned);
        text.push_str(match changed {
            true => "\nchanged. Nothing was removed yet, a cleanup now would do this:\n",
            false => "\nit was like that already. A cleanup now would do this:\n",
        });
        text.push_str(&planned.text);
        json = with(&json, json!({"changed": changed, "planned": planned.json}));
    }
    Output::new(json, text)
}

pub fn usage(place: &str, more: Value, usage: &Usage) -> Output {
    let mut text = format!(
        "{} in {}\n  payloads {}, unpacked {}, built here {}, runs {}, temporary {}\n  downloads {}\n  reports from other computers {}\n",
        size(usage.total),
        place,
        size(usage.payloads),
        size(usage.builds),
        size(usage.made_here),
        size(usage.runs.saturating_sub(usage.reports)),
        size(usage.temporary),
        size(usage.downloads),
        size(usage.reports)
    );
    text.push_str(&policy_text(&usage.settings(), usage.last_cleanup.as_ref()));
    text.push_str(&blocked(&usage.blocked_by));
    if let Some(over) = &usage.over {
        text.push_str(&format!("warning: {}\n", over.explain()));
    }
    let mut releases = usage.releases.clone();
    releases.sort_by_key(|r| std::cmp::Reverse(r.bytes));
    let rows: Vec<_> = releases
        .iter()
        .map(|r| {
            let mut marks = Vec::new();
            marks.extend(r.pinned.then_some("pinned"));
            marks.extend(r.in_use.then_some("in use"));
            marks.extend(match (r.only_branch, r.bytes) {
                (true, _) => Some("only a branch"),
                (false, 0) => Some("expired"),
                _ => None,
            });
            row([&r.release.to_string(), &size(r.bytes), &marks.join(", ")])
        })
        .collect();
    text.push_str(&table(rows));
    Output::new(with(usage, more), text)
}

fn blocked(by: &[ReleaseRef]) -> String {
    let why = explain_blocked(by).map(|why| format!("warning: {why}\n"));
    why.unwrap_or_default()
}

pub fn cleaned(cleaned: &Cleaned) -> Output {
    let mut json = to_json(cleaned);
    if let Some(Value::Array(releases)) = json.get_mut("releases") {
        for (json, decision) in releases.iter_mut().zip(&cleaned.releases) {
            *json = with(json, json!({"explanation": decision.explain()}));
        }
    }
    let rows = cleaned.releases.iter().map(|decision| {
        let what = match (decision.keep, decision.frees) {
            (true, _) => "keep".to_owned(),
            (false, 0) => "expire, with the files of another".to_owned(),
            (false, bytes) => format!("expire, frees {}", size(bytes)),
        };
        let release = decision.release.to_string();
        row([&release, &what, decision.explain()])
    });
    let mut text = table(rows.collect());
    if cleaned.unreferenced > 0 {
        let bytes = size(cleaned.unreferenced);
        text.push_str(&format!("{bytes} belong to no release and go too\n"));
    }
    text.push_str(&blocked(&cleaned.blocked_by));
    let before = size(cleaned.total_before);
    let after = size(cleaned.total_after);
    text.push_str(
        &match (cleaned.total_after < cleaned.total_before, cleaned.dry_run) {
            (false, _) => format!("nothing to remove, the store has {before}\n"),
            (true, true) => format!("would shrink the store from {before} to {after}\n"),
            (true, false) => format!("shrank the store from {before} to {after}\n"),
        },
    );
    match &cleaned.over {
        Some(over) if cleaned.dry_run => {
            text.push_str(&format!("after that {}\n", over.explain()));
        }
        Some(over) => text.push_str(&format!("now {}\n", over.explain())),
        // A server from before that.
        None if cleaned.over_limit => text.push_str("still over the size limit\n"),
        None => {}
    }
    Output::new(json, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_take_any_text() {
        let long = "x".repeat(70_000);
        let text = table(vec![
            row(["a", &long, "end"]),
            row(["bcd", "one\ntwo\n\nfour", "end"]),
        ]);
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines[0], format!("a    {long}  end"));
        assert_eq!(lines[1], format!("bcd  one{}end", " ".repeat(WIDEST - 1)));
        assert_eq!(lines[2..], ["     | two", "     | ", "     | four"]);
    }

    #[test]
    fn only_harmless_characters_are_printed() {
        let text = "a\u{1b}[31m\r\u{7f}\u{9b}\u{2028}\u{202e}\u{2066}\tö\n";
        let printed = printable(text);
        assert_eq!(printed.matches('\u{fffd}').count(), 7, "{printed:?}");
        assert!(printed.ends_with("\tö\n"));
        let unseen = "\u{200f}\u{61c}\u{200b}\u{feff}\u{ad}\u{e0041}\u{3164}";
        let printed = printable(unseen);
        assert!(printed.chars().all(|c| c == '\u{fffd}'), "{printed:?}");
        // What people write: Persian with a joiner, Hindi, Hebrew, Japanese with a variation
        // selector, a family, a heart and a flag.
        let written = "می\u{200c}خواهم क्षत्रिय שלום 葛\u{e0100}城 👩\u{200d}👧 ❤\u{fe0f} 🇩🇪";
        assert_eq!(printable(written), written);
        let text = &format!("{text}{unseen}{written}");
        let line = json_line(&json!({"note": text}));
        assert!(line.chars().all(|c| c == '\n' || !is_deceptive(c)));
        assert_eq!(line.lines().count(), 1);
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["note"], *text);
    }
}
