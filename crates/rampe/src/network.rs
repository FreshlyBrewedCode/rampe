//! Commands about other computers: serving a store, and using the ones that others serve.

use std::collections::BTreeSet;
use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use rampe_core::keys::PublicKey;
use rampe_core::link::{Link, ServerUrl};
use rampe_core::linked::Linked;
use rampe_core::model::{Id, Target, size_text};
use rampe_core::release::Release;
use rampe_core::source::{Listing, Refused};
use rampe_core::store::{ReleaseRef, State, Store};
use rampe_core::sync::{Follow, Synced};
use rampe_core::{Error, Kind, Result, sync};
use rampe_server::{Access, Config, ConfigFile};

use crate::exit_code;
use crate::output::{self, Output};

const DEFAULT_LISTEN: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 7960);

#[derive(Subcommand)]
pub enum Source {
    /// Trust a build server. Shows its address and key and asks first.
    Add(Box<Add>),
    /// List them with their addresses and key fingerprints.
    List,
    /// Forget one with its key and releases. Runs stay.
    Remove { name: Id },
}

#[derive(Args)]
pub struct Add {
    /// What `rampe server invite` printed there.
    #[arg(required_unless_present_all = ["url", "key"])]
    link: Option<String>,
    /// Instead of a link.
    #[arg(long, requires = "key", conflicts_with = "link")]
    url: Option<ServerUrl>,
    /// Instead of a link: `ed25519:` and 64 hex digits.
    #[arg(long, requires = "url", conflicts_with = "link")]
    key: Option<PublicKey>,
    /// What to call it on this computer. Default: what the link says, or the host name.
    #[arg(long)]
    name: Option<Id>,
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
    /// For development only: answer everybody who can reach the port.
    #[arg(long, conflicts_with = "allow_login")]
    unauthenticated_for_development: bool,
}

#[derive(Subcommand)]
pub enum Server {
    /// Print the link that makes a launcher trust this machine's releases.
    Invite {
        /// How the other computers reach this server, such as https://build.example.com:8449
        #[arg(long)]
        url: ServerUrl,
        /// What to suggest as its name. Default: the host name.
        #[arg(long)]
        name: Option<Id>,
    },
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
    let url = format!("http://{}", server.address()?);
    let text = match json {
        true => format!("{}\n", serde_json::json!({"listening": url})),
        false => format!("serving {} on {url}\n", root.display()),
    };
    print(&text)?;
    match server.run()? {}
}

pub fn server(store: &Store, command: Server) -> Result<Output> {
    let Server::Invite { url, name } = command;
    let key = store.public_key()?;
    let name = name_for(&url, name)?;
    let link = Link::Source {
        url,
        key: key.clone(),
        name,
    };
    Ok(output::invite(&link, &key))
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
        Source::List => Ok(output::sources(&store.sources()?)),
        Source::Remove { name } => {
            let linked = store.source(&name)?;
            store.remove_source(&name)?;
            Ok(output::source_done(&linked, "removed"))
        }
        Source::Add(args) => add(store, *args, json),
    }
}

fn add(store: &Store, args: Add, json: bool) -> Result<Output> {
    let (url, key, suggested) = match (args.link, args.url, args.key) {
        (Some(link), ..) => match link.parse()? {
            Link::Source { url, key, name } => (url, key, Some(name)),
            Link::Release { .. } => {
                return Err(Error::invalid(
                    "this link shows a release and adds no source, get one from `rampe server invite`",
                ));
            }
        },
        (None, Some(url), Some(key)) => (url, key, None),
        _ => return Err(Error::invalid("give a link, or --url and --key")),
    };
    let linked = Linked {
        name: name_for(&url, args.name.or(suggested))?,
        url,
        keys: vec![key],
    };
    if !args.yes {
        confirm(&linked, json)?;
    }
    store.add_source(&linked)?;
    Ok(output::source_done(&linked, "added"))
}

fn confirm(linked: &Linked, json: bool) -> Result<()> {
    let details = output::source_details(linked);
    eprint!(
        "This computer will run what this build server signs:\n{details}Compare the fingerprint with `rampe key show` on that machine.\n"
    );
    if json || !std::io::stdin().is_terminal() {
        return Err(Error::invalid("nobody is there to confirm this, add --yes"));
    }
    eprint!("Trust it? [y/N] ");
    let mut answer = String::new();
    let read = std::io::stdin().read_line(&mut answer);
    match read.is_ok() && matches!(answer.trim(), "y" | "Y" | "yes") {
        true => Ok(()),
        false => Err(Error::invalid("not confirmed, nothing was added")),
    }
}

/// The source that was named, or all of them.
fn chosen(store: &Store, name: Option<Id>) -> Result<Vec<Linked>> {
    let sources = match name {
        Some(name) => vec![store.source(&name)?],
        None => store.sources()?,
    };
    match sources.is_empty() {
        false => Ok(sources),
        true => Err(Error::not_found(
            "there are no sources yet, add one with `rampe source add`",
        )),
    }
}

/// Fails if any source did, but only after asking all of them.
pub fn sync(store: &Store, source: Option<Id>) -> Result<(Output, u8)> {
    let results: Vec<_> = chosen(store, source)?
        .into_iter()
        .map(|linked| {
            let result = sync::sync(store, &linked);
            (linked, result)
        })
        .collect();
    let failed = results.iter().find_map(|(_, result)| result.as_ref().err());
    let code = failed.map_or(0, |e| exit_code(e.kind));
    Ok((output::synced(store, &results), code))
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
    let names: BTreeSet<Id> = sources.iter().map(|s| s.name.clone()).collect();
    // What the store has counts and not only what this process learns: `rampe sync` or the
    // launcher may be faster to keep a new release.
    let mut seen: BTreeSet<ReleaseRef> = store.release_refs()?.into_iter().collect();
    let mut told: BTreeSet<Refused> = BTreeSet::new();
    let (send, news) = mpsc::channel();
    let store = Arc::new(store);
    for linked in sources {
        let (send, store) = (send.clone(), store.clone());
        std::thread::spawn(move || follow(&store, linked, &send));
    }
    for synced in news {
        for refused in synced.refused {
            if told.insert(refused.clone()) {
                print(&match json {
                    true => format!("{}\n", serde_json::json!({"refused": refused})),
                    false => output::refused_line(&refused),
                })?;
            }
        }
        let mut listing = Listing::default();
        for name in &names {
            listing
                .releases
                .extend(store.trusted(name)?.releases()?.releases);
        }
        listing.releases.sort_by_key(|r| r.record().created);
        for release in listing.releases {
            if seen.insert((&release).into()) {
                print(&match json {
                    true => format!("{}\n", output::release_json(&store, &release)),
                    false => output::release_line(&store, &release),
                })?;
            }
        }
    }
    Err(Error::unreachable("no source is left to watch"))
}

/// Follows one source and survives every interruption.
fn follow(store: &Store, linked: Linked, news: &mpsc::Sender<Synced>) {
    let name = linked.name.clone();
    let mut follow = Follow::new(linked);
    let mut pause = Duration::from_secs(1);
    let mut failing = false;
    loop {
        match follow.next(store) {
            Ok(synced) => {
                if failing {
                    eprintln!("`{name}` is back");
                }
                (failing, pause) = (false, Duration::from_secs(1));
                if news.send(synced).is_err() {
                    return;
                }
            }
            Err(e) => {
                if !failing {
                    eprintln!("warning: `{name}`: {e}. Trying again until it works");
                }
                failing = true;
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_secs(30));
            }
        }
    }
}

pub fn fetch(store: &Store, release: &str) -> Result<Output> {
    let found = store.find(release)?;
    let release = store
        .trusted(&found.source)?
        .release(&found.app, &found.release)?;
    let new = download(store, &release)?;
    Ok(output::fetched(store, &release, new))
}

/// Gets the build for this platform from the release's source. Returns whether it had to.
pub fn download(store: &Store, release: &Release) -> Result<bool> {
    let target = Target::current();
    if store.state(release, &target) == State::Ready {
        return Ok(false);
    }
    let source = match release.source().as_str() {
        Store::LOCAL => store.trusted(release.source())?,
        _ => store.source(release.source())?.online(),
    };
    let size = release.record().build(&target).map_or(0, |p| p.size);
    let mut last = Instant::now();
    store.download(&source, release, &target, &mut |have| {
        if last.elapsed() > Duration::from_secs(2) {
            last = Instant::now();
            eprintln!("{} of {}", size_text(have), size_text(size));
        }
    })?;
    Ok(true)
}
