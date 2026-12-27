//! Commands about other computers: serving a store, and using the ones that others serve.

use std::collections::BTreeSet;
use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::ops::ControlFlow;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use jiff::Timestamp;
use rampe_core::ahead::{Care, Margin, Space};
use rampe_core::github::Repository;
use rampe_core::keys::PublicKey;
use rampe_core::link::{Link, ServerUrl};
use rampe_core::linked::{Linked, Preparation, SourceChange};
use rampe_core::model::{Id, Target, size_text};
use rampe_core::release::Release;
use rampe_core::report::{Effort, Sending};
use rampe_core::repositories::{Added, LinkedRepository};
use rampe_core::run::RunRecord;
use rampe_core::server::{BuildServer, PolicyRequest};
use rampe_core::source::Listing;
use rampe_core::store::{ReleaseRef, State, Store};
use rampe_core::sync::{Follow, Synced};
use rampe_core::{Error, Kind, Result, sync};
use rampe_server::{Access, Config, ConfigFile};

use crate::downloads;
use crate::exit_code;
use crate::github::{self, build_server};
use crate::output::{self, Output};
use crate::token;
use crate::{PolicyChange, Switch};

const DEFAULT_LISTEN: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 7960);

/// `watch` says no more about refused releases after this many.
const MOST_REFUSED: usize = 10_000;

#[derive(Subcommand)]
pub enum Source {
    /// Trust a build server, or the signed releases in a GitHub repository. Shows its address and
    /// key and asks first.
    Add(Box<Add>),
    /// List them with their addresses and key fingerprints.
    List,
    /// Show one: where it is, its key and how it is used.
    Show { name: Id },
    /// Give one another name on this computer. Its releases and runs go with it.
    Rename { name: Id, new_name: Id },
    /// Change how one is used: what the window downloads by itself, whether its releases may be
    /// built here, and for a build server what goes back to it.
    Set(Box<Set>),
    /// Give a private GitHub repository the token that reads it. Asks for it without showing it, or
    /// reads it from standard input. It should be a fine-grained one for this repository with
    /// Contents: read-only. Nobody is asked whether it works, `rampe sync` shows that.
    Token(token::Token),
    /// Forget one with its key, its token and releases. Runs stay.
    Remove { name: Id },
}

#[derive(Args)]
pub struct Set {
    name: Id,
    /// Whether reports of runs and notes go there.
    #[arg(long)]
    reports: Option<Switch>,
    /// What to download of an app before somebody asks: nothing, newest or all. Can be repeated.
    #[arg(long, value_name = "APP=WHAT", value_parser = app_preparation)]
    prepare: Vec<(Id, Preparation)>,
    /// The same for apps that appear there later. Those that are known go on as they are.
    #[arg(long, value_name = "WHAT")]
    prepare_new_apps: Option<Preparation>,
    /// Whether its releases that have no build for this platform may be built from their source
    /// here, and started after that. Says what that means and asks. NAME can also be `local`.
    #[arg(long)]
    build: Option<Switch>,
    /// Don't ask.
    #[arg(long)]
    yes: bool,
}

fn app_preparation(text: &str) -> Result<(Id, Preparation)> {
    let (app, what) = text
        .split_once('=')
        .ok_or_else(|| Error::invalid("expected APP=nothing, APP=newest or APP=all"))?;
    Ok((app.parse()?, what.parse()?))
}

#[derive(Args)]
pub struct Add {
    /// What `rampe server invite` or `rampe key invite` printed there.
    #[arg(required_unless_present = "key")]
    link: Option<String>,
    /// Instead of a link: a build server.
    #[arg(long, group = "place", requires = "key", conflicts_with = "link")]
    url: Option<ServerUrl>,
    /// Instead of a link: a repository on GitHub. A private one also needs `rampe source token`.
    #[arg(long, group = "place", requires = "key", conflicts_with = "link")]
    #[arg(value_name = "OWNER/REPO")]
    repository: Option<Repository>,
    /// Instead of a link: `ed25519:` and 64 hex digits.
    #[arg(long, requires = "place", conflicts_with = "link")]
    key: Option<PublicKey>,
    /// What to call it on this computer. Default: what the link says, or the name of the host or
    /// repository.
    #[arg(long)]
    name: Option<Id>,
    /// Never send reports of runs there. They never go to GitHub.
    #[arg(long)]
    no_reports: bool,
    /// Don't ask.
    #[arg(long)]
    yes: bool,
}

#[derive(Args)]
pub struct Serve {
    /// Where to listen. Only this computer's own addresses are accepted [default: 127.0.0.1:7960]
    #[arg(long, value_name = "ADDRESS:PORT")]
    listen: Option<SocketAddr>,
    /// Answer requests of this Tailscale login. Can be repeated. Default: `allow_logins` in
    /// `server.toml` in the store.
    #[arg(long, value_name = "LOGIN")]
    allow_login: Vec<String>,
    /// How other computers reach this server, such as https://build.example.com:8449. Requests
    /// for any other name are refused. Default: `public_url` in `server.toml` in the store.
    #[arg(long, value_name = "URL")]
    public_url: Option<ServerUrl>,
    /// For development only: answer everybody who can reach the port.
    #[arg(long, conflicts_with = "allow_login")]
    unauthenticated_for_development: bool,
}

#[derive(Subcommand)]
pub enum Server {
    /// Print the link that makes a launcher trust this machine's releases.
    Invite {
        /// How the other computers reach this server, such as https://build.example.com:8449.
        /// Default: `public_url` in `server.toml` in the store.
        #[arg(long)]
        url: Option<ServerUrl>,
        /// What to suggest as its name. Default: the host name.
        #[arg(long)]
        name: Option<Id>,
    },
    #[command(flatten)]
    Downloads(downloads::Downloads),
}

pub fn serve(store: Store, args: Serve, json: bool) -> Result<(Output, u8)> {
    let file = ConfigFile::read(&store)?;
    let access = match (args.unauthenticated_for_development, args.allow_login) {
        (true, _) => {
            eprintln!("warning: answering everybody who can reach this port, for development only");
            Access::Unauthenticated
        }
        (false, logins) if logins.is_empty() => Access::logins(file.allow_logins)?,
        (false, logins) => Access::logins(logins)?,
    };
    let listen = args.listen.or(file.listen).unwrap_or(DEFAULT_LISTEN);
    let root = store.root().to_owned();
    let server = rampe_server::Server::bind(store, Config { listen, access })?;
    let mut server = server.with_remote_policy(file.remote_policy);
    match args.public_url.or(file.public_url) {
        Some(url) => server = server.known_as(&url),
        None => eprintln!(
            "warning: only programs on this computer get an answer, because nothing says how others reach it. Use --public-url, or `public_url` in `server.toml`"
        ),
    }
    let url = format!("http://{}", server.address()?);
    let text = match json {
        true => output::json_line(&serde_json::json!({"listening": url})),
        false => format!("serving {} on {url}\n", root.display()),
    };
    print(&text)?;
    match server.run()? {}
}

pub fn server(store: &Store, command: Server) -> Result<Output> {
    let (url, name) = match command {
        Server::Invite { url, name } => (url, name),
        Server::Downloads(command) => return downloads::run(store, command),
    };
    let key = store.public_key()?;
    let url = public_url(store, url)?;
    let name = name_for(&url, name)?;
    let link = Link::Source {
        url,
        key: key.clone(),
        name,
    };
    Ok(output::invite(&link, &key))
}

/// The address for an invitation. It must be one that the server answers to, so the one in
/// `server.toml` counts for both.
fn public_url(store: &Store, given: Option<ServerUrl>) -> Result<ServerUrl> {
    let path = store.root().join("server.toml");
    match (given, ConfigFile::read(store)?.public_url) {
        (None, Some(known)) => Ok(known),
        (None, None) => Err(Error::invalid(format!(
            "how do other computers reach this server? Put `public_url` into {}, or use --url",
            path.display()
        ))),
        // The server always answers to this computer's own names.
        (Some(url), known) if known.as_ref() == Some(&url) || url.is_loopback() => Ok(url),
        (Some(url), Some(known)) => Err(Error::invalid(format!(
            "the server goes by {known} and wouldn't answer to {url}. Change `public_url` in {} if that is wrong",
            path.display()
        ))),
        (Some(url), None) => {
            eprintln!(
                "warning: the server answers to this address only if it was started with `--public-url {url}`. With `public_url` in {} both always use the same",
                path.display()
            );
            Ok(url)
        }
    }
}

fn name_for(url: &ServerUrl, name: Option<Id>) -> Result<Id> {
    name.or_else(|| url.suggested_name()).ok_or_else(|| {
        Error::invalid(format!(
            "{url} doesn't suggest a name, choose one with --name"
        ))
    })
}

pub fn source(store: &Store, command: Source, json: bool) -> Result<Output> {
    match command {
        Source::List => {
            let unusable = github::unusable(store)?;
            output::sources(store, &store.all_added()?, &unusable)
        }
        Source::Show { name } if name.as_str() == Store::LOCAL => output::local(store, None),
        Source::Show { name } => output::source(store, &store.added(&name)?),
        Source::Rename { name, new_name } => {
            let linked = store.rename_added(&name, &new_name)?;
            Ok(output::source_done(store, &linked, "renamed")?.and("before", &name))
        }
        Source::Set(args) => set(store, *args, json),
        Source::Token(args) => token::token(store, args),
        Source::Remove { name } => {
            let done = match store.added(&name) {
                Ok(source) => output::source_done(store, &source, "removed")?,
                Err(e) if e.kind == Kind::NotFound => return Err(e),
                // It can still go. Nobody can say more about it than its name.
                Err(_) => output::source_gone(&name),
            };
            store.remove_added(&name)?;
            if let Ok(Added::GitHub(again)) = store.added(&name) {
                eprintln!(
                    "`{name}` is {} again, which a build server with the same name had hidden",
                    github::place(&again)
                );
            }
            Ok(done)
        }
        Source::Add(args) => add(store, *args, json),
    }
}

fn set(store: &Store, args: Set, json: bool) -> Result<Output> {
    let name = &args.name;
    let change = SourceChange {
        reports: args.reports.map(|reports| reports == Switch::On),
        new_apps: args.prepare_new_apps,
        apps: args.prepare.into_iter().collect(),
    };
    let nothing = change == SourceChange::default();
    if nothing && args.build.is_none() {
        let what = "say what to change: --build, --reports, --prepare or --prepare-new-apps";
        return Err(Error::invalid(what));
    }
    let is_local = name.as_str() == Store::LOCAL;
    if is_local && !nothing {
        return Err(Error::invalid(format!(
            "`{name}` is what was published on this computer, and only --build is about that"
        )));
    }
    // Before anything is changed: it can be refused, and so can the question.
    let old = match nothing {
        true => None,
        false => Some(store.added(name)?),
    };
    if change.reports.is_some() {
        build_server(store, name)?;
    }
    let question = match args.build {
        Some(Switch::On) => {
            let question = store.building_question(name)?;
            Some(match change.reports {
                Some(reports) => question.with_reports(reports),
                None => question,
            })
        }
        _ => None,
    };
    if let Some(question) = &question
        && !args.yes
        && !store.allows_building(name)
    {
        if !is_local {
            eprint!("{}", output::source_details(&store.added(name)?));
        }
        eprintln!("{}", question.text());
        ask("Allow it?", json)?;
    }
    let mut changed = false;
    if let Some(old) = old {
        changed = store.change_source(name, &change)? != old;
    }
    changed |= match (args.build, question) {
        (Some(_), Some(question)) => store.allow_building(&question)?,
        (Some(_), None) => store.forbid_building(name)?,
        (None, _) => false,
    };
    let done = if changed { "changed" } else { "unchanged" };
    match is_local {
        true => output::local(store, Some(done)),
        false => output::source_done(store, &store.added(name)?, done),
    }
}

fn add(store: &Store, args: Add, json: bool) -> Result<Output> {
    if let (Some(repository), Some(key)) = (&args.repository, &args.key) {
        let name = github::name_for(repository, args.name)?;
        let linked = LinkedRepository::new(name, repository.clone(), vec![key.clone()]);
        return add_repository(store, linked, args.yes, json);
    }
    let (url, key, suggested) = match (args.link, args.url, args.key) {
        (Some(link), ..) => match link.parse()? {
            Link::Source { url, key, name } => (url, key, Some(name)),
            Link::Repository {
                repository,
                key,
                name,
            } => {
                let name = args.name.unwrap_or(name);
                let linked = LinkedRepository::new(name, repository, vec![key]);
                return add_repository(store, linked, args.yes, json);
            }
            Link::Release { .. } => {
                return Err(Error::invalid(
                    "this link shows a release and adds no source, get one from `rampe server invite` or `rampe key invite`",
                ));
            }
        },
        (None, Some(url), Some(key)) => (url, key, None),
        _ => {
            return Err(Error::invalid(
                "give a link, or --key with --url or --repository",
            ));
        }
    };
    let name = name_for(&url, args.name.or(suggested))?;
    let linked = Linked {
        reports: !args.no_reports,
        ..Linked::new(name, url, vec![key])
    };
    let added = linked.clone().into();
    if !args.yes {
        confirm(&added, json)?;
    }
    store.add_source(&linked)?;
    output::source_done(store, &added, "added")
}

fn add_repository(
    store: &Store,
    linked: LinkedRepository,
    yes: bool,
    json: bool,
) -> Result<Output> {
    let added = linked.clone().into();
    if !yes {
        confirm(&added, json)?;
    }
    store.add_repository(&linked)?;
    output::source_done(store, &added, "added")
}

fn confirm(source: &Added, json: bool) -> Result<()> {
    let details = output::source_details(source);
    let (who, machine) = match source {
        Added::Server(_) => ("this build server signs", "on that machine"),
        Added::GitHub(_) => (
            "is in this repository and signed with this key. Whoever else can write there can't add anything to that",
            "on the machine that publishes",
        ),
    };
    eprint!(
        "This computer will run what {who}:\n{details}Compare the fingerprint with `rampe key show` {machine}.\n"
    );
    ask("Trust it?", json)
}

pub fn ask(question: &str, json: bool) -> Result<()> {
    if json || !std::io::stdin().is_terminal() {
        return Err(Error::invalid("nobody is there to confirm this, add --yes"));
    }
    eprint!("{question} [y/N] ");
    let mut answer = String::new();
    let read = std::io::stdin().read_line(&mut answer);
    match read.is_ok() && matches!(answer.trim(), "y" | "Y" | "yes") {
        true => Ok(()),
        false => Err(Error::invalid("not confirmed, nothing was changed")),
    }
}

/// The build server that a release is from.
pub fn server_of(store: &Store, release: &ReleaseRef) -> Result<BuildServer> {
    if release.source.as_str() == Store::LOCAL {
        let message = format!("{release} was published on this computer, leave out --on-server");
        return Err(Error::invalid(message));
    }
    Ok(build_server(store, &release.source)?.server())
}

pub fn usage(store: &Store, source: &Id) -> Result<Output> {
    let linked = build_server(store, source)?;
    let more = serde_json::json!({"source": source});
    let place = format!("`{source}`, {}", linked.url);
    Ok(output::usage(&place, more, &linked.server().usage()?))
}

pub fn clean(store: &Store, source: &Id, dry_run: bool, yes: bool, json: bool) -> Result<Output> {
    let server = build_server(store, source)?.server();
    if !dry_run && !yes {
        let planned = output::cleaned(&server.clean(true)?);
        eprint!("{}", output::printable(&planned.text));
        ask(&format!("Clean up on `{source}`?"), json)?;
    }
    Ok(output::cleaned(&server.clean(dry_run)?).and("source", source))
}

/// Shows how a build server cleans up, or changes the parts that are given.
pub fn policy(store: &Store, source: &Id, change: &PolicyChange) -> Result<Output> {
    let linked = build_server(store, source)?;
    let server = linked.server();
    let usage = server.usage()?;
    let old = usage.settings();
    let mut known = output::Known {
        place: format!("`{source}`, {}", linked.url),
        settings: old,
        last: usage.last_cleanup,
        remote: Some(usage.remote_policy),
        planned: None,
    };
    if !change.is_empty() {
        let answer = server.set_policy(&PolicyRequest::from(&change.applied_to(&old)))?;
        known.settings = answer.settings;
        known.planned = Some(answer.planned);
    }
    let changed = known.settings != old;
    Ok(output::policy(&known, changed).and("source", source))
}

/// Sends what is waiting for a source and says so on standard error.
pub fn send_waiting(store: &Store, source: &Id, effort: Effort) -> Result<()> {
    let tried = store.send_all(source, effort)?;
    eprint!("{}", output::printable(&output::all_sending_lines(&tried)));
    Ok(())
}

/// The same for one run.
pub fn send_run(store: &Store, run: &Id) -> Result<RunRecord> {
    let run = store.send_waiting_run(run)?;
    eprint!("{}", output::printable(&output::sending_lines(&run)));
    Ok(run)
}

pub fn send(store: &Store, run: Option<String>) -> Result<(Output, u8)> {
    let runs = match run {
        Some(run) => vec![store.send_report(&store.run(&run)?.run)?],
        None => {
            let mut all = Vec::new();
            for linked in store.sources()? {
                all.extend(store.send_all(&linked.name, Effort::TooOldToo)?);
            }
            all
        }
    };
    let mut states = runs.iter().flat_map(|r| [&r.report, &r.note_report]);
    let failed = states.find_map(|state| match state {
        Sending::Failed { retry, .. } => Some(*retry),
        Sending::ServerTooOld { .. } => Some(false),
        _ => None,
    });
    let code = match failed {
        None => 0,
        Some(true) => exit_code(Kind::Unreachable),
        Some(false) => exit_code(Kind::Refused),
    };
    Ok((output::sent(store, &runs), code))
}

/// The source that was named, or all of them.
fn chosen(store: &Store, name: Option<Id>) -> Result<Vec<Added>> {
    let sources = match name {
        Some(name) => vec![store.added(&name)?],
        None => {
            github::warn(&github::unusable(store)?);
            store.all_added()?
        }
    };
    match sources.is_empty() {
        false => Ok(sources),
        true => Err(Error::not_found(
            "there are no sources yet, add one with `rampe source add`",
        )),
    }
}

/// Fails if any source did, but only after asking all of them.
pub fn sync(store: &Store, source: Option<Id>, prepare: bool) -> Result<(Output, u8)> {
    let results: Vec<_> = chosen(store, source)?
        .into_iter()
        .map(|linked| {
            let result = sync::sync(store, &linked);
            if result.is_ok() && matches!(linked, Added::Server(_)) {
                send_waiting(store, linked.name(), Effort::TooOldToo)?;
            }
            Ok((linked, result))
        })
        .collect::<Result<_>>()?;
    let failed = results.iter().find_map(|(_, result)| result.as_ref().err());
    let mut code = failed.map_or(0, |e| exit_code(e.kind));
    let mut output = output::synced(store, &results);
    if prepare {
        let answered = results.iter().filter(|(_, result)| result.is_ok());
        let answered: BTreeSet<_> = answered.map(|(linked, _)| linked.name().clone()).collect();
        let prepared = self::prepare(store, &answered)?;
        if code == 0 {
            code = prepared
                .failed
                .first()
                .map_or(0, |(_, e)| exit_code(e.kind));
        }
        output::prepared_ahead(store, &prepared, &mut output);
    }
    Ok((output, code))
}

/// What came of downloading ahead of time.
#[derive(Default)]
pub struct Prepared {
    pub done: Vec<Release>,
    pub failed: Vec<(ReleaseRef, Error)>,
    /// Not even tried, because what stopped another one would stop these too: what that was.
    pub left: Vec<(ReleaseRef, Error)>,
    /// The size limit of the store leaves no room for these.
    pub no_room: Vec<Release>,
    /// The disk leaves none.
    pub disk_full: Vec<Release>,
}

/// Downloads what the settings of these sources want, one after the other. A server that can't be
/// reached or a disk that can't be written is no better for the next release, so that ends it.
fn prepare(store: &Store, sources: &BTreeSet<Id>) -> Result<Prepared> {
    let target = Target::current();
    let care = Care::default();
    let mut prepared = Prepared::default();
    loop {
        let now = Timestamp::now();
        let skip = |id: &ReleaseRef| {
            let mut given_up = prepared.failed.iter().chain(&prepared.left);
            !sources.contains(&id.source) || given_up.any(|(other, _)| other == id)
        };
        let ahead = store.look_ahead(&target, &care, now, &skip)?;
        let Some(release) = ahead.next else {
            prepared.no_room = ahead.no_room;
            prepared.disk_full = ahead.disk_full;
            return Ok(prepared);
        };
        let name = ReleaseRef::from(&release);
        eprintln!("{name}");
        let size = release.record().build(&target).map_or(0, |p| p.size);
        let error = match store.prepare_ahead(&release, &target, &care, now, &mut telling(size)) {
            Ok(()) => {
                prepared.done.push(release);
                continue;
            }
            Err(e) => e,
        };
        let is_hit = |other: &ReleaseRef| match error.kind {
            Kind::Unreachable => other.source == name.source,
            Kind::Io => true,
            _ => false,
        };
        let left = ahead.wanted.into_iter();
        let left = left.filter(|other| *other != name && is_hit(other));
        prepared
            .left
            .extend(left.map(|other| (other, error.clone())));
        prepared.failed.push((name, error));
    }
}

/// Prints a line at once. A reader that is gone ends the command.
fn print(line: &str) -> Result<()> {
    let mut out = std::io::stdout();
    out.write_all(line.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|e| Error::new(Kind::Io, format!("can't write: {e}")))
}

/// Never returns without an error.
pub fn watch(store: Store, source: Option<Id>, json: bool) -> Result<(Output, u8)> {
    let sources = chosen(&store, source)?;
    // What the store has counts and not only what this process learns: `rampe sync` or the
    // launcher may be faster to keep a new release.
    let mut seen: BTreeSet<ReleaseRef> = store.release_refs()?.into_iter().collect();
    // Names and not reasons: a hostile server could make up a new one each time.
    let mut told: BTreeSet<ReleaseRef> = BTreeSet::new();
    let (send, news) = mpsc::channel();
    let store = Arc::new(store);
    for linked in sources.clone() {
        let (send, store) = (send.clone(), store.clone());
        std::thread::spawn(move || follow(&store, linked, &send));
    }
    // So that it ends with the last of them.
    drop(send);
    for synced in news {
        for refused in synced.refused {
            let name = ReleaseRef {
                source: refused.source.clone(),
                app: refused.app.clone(),
                release: refused.release.clone(),
            };
            if told.len() < MOST_REFUSED && told.insert(name) {
                print(&match json {
                    true => output::json_line(&serde_json::json!({"refused": refused})),
                    false => output::printable(&output::refused_line(&refused)),
                })?;
            }
        }
        let mut listing = Listing::default();
        // Another server may have the name of one that isn't followed any more.
        for linked in sources
            .iter()
            .filter(|linked| store.still_has_added(linked))
        {
            let releases = store.trusted(linked.name())?.releases()?.releases;
            listing.releases.extend(releases);
        }
        listing.releases.sort_by_key(|r| r.record().created);
        for release in listing.releases {
            if seen.insert((&release).into()) {
                print(&match json {
                    true => output::json_line(&output::release_json(&store, &release)),
                    false => output::printable(&output::release_line(&store, &release)),
                })?;
            }
        }
    }
    Err(Error::unreachable("no source is left to watch"))
}

/// Follows one source and survives every interruption. Ends when it is removed or gets another
/// name, because what it has is not this source's any more.
fn follow(store: &Store, linked: Added, news: &mpsc::Sender<Synced>) {
    let name = linked.name().clone();
    let mut follow = Follow::new(linked.clone());
    let mut failing = false;
    let mut said = None;
    // What was said last about the token, and which one that was.
    let mut denied = None;
    loop {
        match follow.next(store) {
            Ok(synced) => {
                if failing {
                    eprintln!("`{name}` is back");
                }
                failing = false;
                denied = None;
                // It can stay like that for long.
                if synced.unfinished != said
                    && let Some(why) = &synced.unfinished
                {
                    eprintln!("`{name}`: {why}");
                }
                said = synced.unfinished;
                if news.send(synced).is_err() {
                    return;
                }
            }
            Err(_) if !store.still_has_added(&linked) => {
                eprintln!(
                    "warning: `{name}` was removed, or has another name now. It is not watched any more"
                );
                return;
            }
            Err(e) => {
                let now = e
                    .about_token()
                    .map(|login| (login.clone(), e.message.clone()));
                // What helps is something else then, so it counts as news also while it fails.
                if !failing || now != denied {
                    let why = output::printable(&output::continued(&e.message));
                    let then = match now.is_some() {
                        true => "It is asked again when it has another token, and once an hour",
                        false => "Trying again until it works",
                    };
                    eprintln!("warning: `{name}`: {why}. {then}");
                }
                failing = true;
                denied = now;
                // Some releases can have been learned all the same.
                if news.send(Synced::default()).is_err() {
                    return;
                }
            }
        }
    }
}

pub fn fetch(store: &Store, release: &str, source: bool) -> Result<Output> {
    let found = store.find(release)?;
    let release = store
        .trusted(&found.source)?
        .release(&found.app, &found.release)?;
    if source {
        let new = download_source(store, &release)?;
        return Ok(output::fetched_source(store, &release, new));
    }
    let new = download(store, &release)?;
    Ok(output::fetched(store, &release, new))
}

fn warn_of_full_disk(space: Space) {
    if !space.is_enough() {
        eprintln!(
            "warning: only {} are free on the disk of the store. With this release it gets full, or nearly",
            size_text(space.free)
        );
    }
}

/// Gets the build for this platform from the release's source. Returns whether it had to.
pub fn download(store: &Store, release: &Release) -> Result<bool> {
    let target = Target::current();
    if store.state(release, &target) == State::Ready {
        return Ok(false);
    }
    let source = store.online(release.source())?;
    let size = release.record().build(&target).map_or(0, |p| p.size);
    warn_of_full_disk(store.space_for(release, &target, &Margin::default())?);
    store.download(&source, release, &target, &mut telling(size))?;
    Ok(true)
}

/// The same for the source that it carries. That stays packed in the store.
pub fn download_source(store: &Store, release: &Release) -> Result<bool> {
    let payload = release.record().source();
    if payload.is_some_and(|p| store.has_file(&p.sha256)) {
        return Ok(false);
    }
    let size = payload.map_or(0, |p| p.size);
    warn_of_full_disk(store.space_for_bytes(size, &Margin::default())?);
    store.download_source(
        &store.online(release.source())?,
        release,
        &mut telling(size),
    )?;
    Ok(true)
}

/// Says every now and then how far a download is.
fn telling(size: u64) -> impl FnMut(u64) -> ControlFlow<()> {
    let mut last = Instant::now();
    move |have| {
        if last.elapsed() > Duration::from_secs(2) {
            last = Instant::now();
            eprintln!("{} of {}", size_text(have), size_text(size));
        }
        ControlFlow::Continue(())
    }
}
