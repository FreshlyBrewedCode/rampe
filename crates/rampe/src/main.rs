//! The `rampe` command. Parses arguments, calls `rampe-core` and prints. `docs/cli.md` documents
//! the commands, the JSON and the exit codes.

mod building;
mod downloads;
mod github;
mod network;
mod output;
mod project;
mod token;
mod version;
#[cfg(feature = "ui")]
mod window;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use rampe_core::cleanup::{Policy, Settings};
use rampe_core::github::Repository;
use rampe_core::model::{Id, Target, size_text};
use rampe_core::release::Release;
use rampe_core::report::{Effort, Wanted};
use rampe_core::run::{RunListing, RunRecord};
use rampe_core::source::{Listing, TrustedSource};
use rampe_core::store::{FileState, ReleaseRef, State, Store};
use rampe_core::{Error, Kind, Result, publish, run};
use serde_json::json;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use output::Output;

/// Publish, run and look after releases of apps that are still being made.
#[derive(Parser)]
#[command(version = version::LONG.as_str(), arg_required_else_help = true)]
struct Cli {
    /// Print one JSON document instead of text.
    #[arg(long, global = true)]
    json: bool,
    /// Where releases, runs and keys are kept.
    #[arg(long, global = true, env = "RAMPE_STORE", value_name = "DIR")]
    store: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// The key that signs what is published here.
    #[command(subcommand)]
    Key(Key),
    /// Build an app from its manifest and add it as a signed release.
    Publish(Publish),
    /// What was published here or synced from other places.
    #[command(subcommand)]
    Releases(Releases),
    /// The build servers and GitHub repositories whose releases this computer trusts.
    #[command(subcommand)]
    Source(network::Source),
    /// Ask the sources what they have and keep the verified records.
    Sync {
        /// Default: all sources.
        source: Option<Id>,
        /// Then download what `rampe source set --prepare` says, as the window does by itself.
        /// Starts nothing.
        #[arg(long)]
        prepare: bool,
    },
    /// Print releases as they appear at the sources, until interrupted.
    Watch {
        /// Default: all sources.
        source: Option<Id>,
    },
    /// Download the build for this platform. Goes on where an earlier attempt stopped.
    Fetch {
        release: String,
        /// Download the source that the release carries, and not the build.
        #[arg(long)]
        source: bool,
    },
    /// Build a release from its source on this computer, if it has no build for this platform and
    /// `rampe source set --build on` has allowed that. Gets the source first. Starts nothing after
    /// that.
    Build(building::Build),
    /// Start a release and record its output, files and exit status.
    Run(Run),
    /// What happened when releases were run.
    #[command(subcommand)]
    Runs(Runs),
    /// Open branches of a git repository in an editor, and send changes back.
    #[command(subcommand)]
    Project(project::Command),
    /// How much is kept, and cleaning up.
    #[command(subcommand)]
    Storage(Storage),
    /// Show this store to launchers on other computers, through `tailscale serve`.
    Serve(network::Serve),
    /// About being a build server.
    #[command(subcommand)]
    Server(network::Server),
    /// Ask the open window to close, as its menu does, and wait until it has. It asks the person
    /// first if an app is running.
    #[cfg(feature = "ui")]
    Quit {
        /// Give up waiting after this time. The window may still close later.
        #[arg(long, value_name = "SECONDS", default_value_t = 60)]
        timeout: u64,
    },
}

#[derive(Subcommand)]
enum Key {
    /// Create the publishing key. Needed once per machine.
    Create,
    /// Show the public key and its fingerprint.
    Show,
    /// Print the link that makes a launcher trust what this machine signed and somebody put into
    /// a GitHub repository.
    Invite {
        #[arg(long, value_name = "OWNER/REPO")]
        repository: Repository,
        /// What to suggest as its name. Default: that of the repository.
        #[arg(long)]
        name: Option<Id>,
    },
}

#[derive(Args)]
struct Publish {
    #[arg(long, default_value = "rampe.toml", value_name = "PATH")]
    manifest: PathBuf,
    /// One line about what this is. Default: the subject of the current commit.
    #[arg(long)]
    title: Option<String>,
    /// What to look at or try.
    #[arg(long, default_value = "")]
    notes: String,
    /// A label for people. Default: the short commit id.
    #[arg(long)]
    version: Option<String>,
    /// What people call the state of the app that this is made from, such as a commit or a branch
    /// of its own repository. Any line of at most 100 characters.
    #[arg(long, value_name = "REV")]
    revision: Option<String>,
    /// Build only this target. Can be repeated. Default: all in the manifest.
    #[arg(long, value_name = "TARGET")]
    target: Vec<Target>,
    /// Leave the source out of this release, although the manifest has [source].
    #[arg(long)]
    no_source: bool,
    /// Publish only the build and not the branch, although the manifest has [checkout]. Then
    /// nobody can open the release as a branch.
    #[arg(long)]
    no_branch: bool,
    /// Build, also if an earlier release has every compiled file that somebody needs who opens the
    /// branch.
    #[arg(long)]
    build: bool,
    /// Check the manifest and show what would be built, without building.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Subcommand)]
enum Releases {
    /// List releases, newest first.
    List { app: Option<Id> },
    /// Show one release. RELEASE is an id or the start of one.
    Show { release: String },
    /// Check signatures and read all files. Default: every release.
    Verify { release: Option<String> },
    /// Put the source of a release into DIR, checked. Runs nothing. `rampe fetch --source` gets it
    /// first.
    Unpack {
        release: String,
        /// A new directory, outside of the store.
        dir: PathBuf,
    },
    /// Keep a release's files through every cleanup.
    Pin(Named),
    /// Leave a release to the cleanup policy again.
    Unpin(Named),
    /// Remove a release and its record. Its runs stay.
    Remove(Named),
    /// Write the signed record and all files of a release into a new directory, for a release on
    /// GitHub. All of them must be on this computer.
    Export { release: String, dir: PathBuf },
}

#[derive(Args)]
struct Named {
    release: String,
    /// Do it on the build server that the release is from, and not on this computer.
    #[arg(long)]
    on_server: bool,
}

#[derive(Args)]
struct Run {
    app: Id,
    /// An id or the start of one. Default: the newest.
    release: Option<String>,
    /// Default: the first action that runs on this platform and isn't hidden.
    #[arg(long)]
    action: Option<Id>,
    /// Default: that of the action, if it has one.
    #[arg(long)]
    variant: Option<Id>,
    /// Kept with the run.
    #[arg(long)]
    note: Option<String>,
    /// Where the app is from, if several sources have it.
    #[arg(long, value_name = "NAME")]
    source: Option<Id>,
    /// Download the build first if it isn't here yet.
    #[arg(long)]
    fetch: bool,
    /// Get the source and build it here first, if the release has no build for this platform. Only
    /// if `rampe source set --build on` has allowed that.
    #[arg(long)]
    build: bool,
    /// Don't send the report back to the build server that the release is from.
    #[arg(long)]
    no_report: bool,
    /// Extra arguments for the app in this run, after its own. They are kept with the run and go
    /// back in its report.
    #[arg(last = true, value_name = "ARGS")]
    args: Vec<String>,
}

#[derive(Subcommand)]
enum Runs {
    /// List runs, newest first.
    List { app: Option<Id> },
    /// Show one run with the end of its output. RUN is an id or the start of one.
    Show { run: String },
    /// Change your note about a run that has ended, and send it to the build server that gets the
    /// report. An empty TEXT removes it.
    Note {
        run: String,
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Send reports and notes to the build servers of their releases. Default: all that are waiting.
    Send { run: Option<String> },
    /// On a build server: wait until a report arrives from another computer, or the note about one,
    /// and show it.
    Wait {
        /// Wait for the note about this run, whose report is here. Also counts one that is here
        /// already.
        #[arg(long, value_name = "RUN", conflicts_with_all = ["app", "release", "after"])]
        note: Option<String>,
        /// With --note: only a note that changed after this time, `received.note.at` in the JSON.
        #[arg(long, value_name = "TIME", requires = "note")]
        since: Option<jiff::Timestamp>,
        #[arg(long)]
        app: Option<Id>,
        /// Also counts a report that is here already.
        #[arg(long)]
        release: Option<String>,
        /// Only what arrived after this run. Also counts what is here already.
        #[arg(long, value_name = "RUN")]
        after: Option<String>,
        /// Give up after this time. Default: never.
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u64>,
    },
}

#[derive(Subcommand)]
enum Storage {
    /// Show what takes space.
    Show {
        /// On this build server instead of this computer.
        #[arg(long, value_name = "NAME")]
        source: Option<Id>,
    },
    /// Remove files by the policy. Records and runs stay.
    Clean {
        /// Only say what would go, and why.
        #[arg(long)]
        dry_run: bool,
        /// On this build server, by its own policy. Shows first what would go, and asks.
        #[arg(long, value_name = "NAME")]
        source: Option<Id>,
        /// Don't ask.
        #[arg(long)]
        yes: bool,
    },
    /// Show the cleanup policy, or change the parts that are given. Removes nothing by itself, and
    /// says what the next cleanup would remove.
    Policy {
        #[command(flatten)]
        change: PolicyChange,
        /// That of this build server, if it allows that.
        #[arg(long, value_name = "NAME")]
        source: Option<Id>,
    },
}

#[derive(Args)]
struct PolicyChange {
    /// So many of the newest releases of each app keep their files.
    #[arg(long, value_name = "N")]
    keep_newest: Option<usize>,
    /// Releases younger than this keep their files.
    #[arg(long, value_name = "N")]
    keep_days: Option<u32>,
    /// The oldest go while the store is larger, without runs.
    #[arg(long, value_name = "N")]
    max_total_mb: Option<u64>,
    /// Whether `rampe serve` and the window clean up without being asked.
    #[arg(long)]
    automatic: Option<Switch>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Switch {
    On,
    Off,
}

impl PolicyChange {
    fn is_empty(&self) -> bool {
        let PolicyChange {
            keep_newest,
            keep_days,
            max_total_mb,
            automatic,
        } = self;
        keep_newest.is_none()
            && keep_days.is_none()
            && max_total_mb.is_none()
            && automatic.is_none()
    }

    fn applied_to(&self, old: &Settings) -> Settings {
        Settings {
            policy: Policy {
                keep_newest: self.keep_newest.unwrap_or(old.policy.keep_newest),
                keep_days: self.keep_days.unwrap_or(old.policy.keep_days),
                max_total_mb: self.max_total_mb.unwrap_or(old.policy.max_total_mb),
                ..old.policy
            },
            automatic: self.automatic.map_or(old.automatic, |a| a == Switch::On),
        }
    }
}

/// An app that ended badly. Everything else worked, so this is no error of Rampe.
const APP_FAILED: u8 = 7;

fn exit_code(kind: Kind) -> u8 {
    match kind {
        Kind::Io => 1,
        Kind::Invalid => 2,
        Kind::NotFound => 3,
        Kind::Refused => 4,
        Kind::Unavailable => 5,
        Kind::BuildFailed => 6,
        Kind::Busy => 8,
        Kind::Unreachable => 9,
        Kind::Timeout => 10,
    }
}

fn main() -> ExitCode {
    #[cfg(feature = "ui")]
    if let Some(code) = window::open() {
        return code;
    }
    let cli = Cli::try_parse().unwrap_or_else(|e| without_logins(e).exit());
    let json = cli.json;
    let (output, code) = match execute(cli) {
        Ok(done) => done,
        Err(e) => {
            if !json {
                let message = output::continued(&e.message);
                eprintln!("error: {}", output::printable(&message));
            }
            let error = json!({"error": {"kind": e.kind.name(), "message": e.message}});
            let output = Output::new(error, String::new());
            let output = match e.aside() {
                Some(aside) => output.and("set_aside", aside),
                None => output,
            };
            (output, exit_code(e.kind))
        }
    };
    let text = if json {
        output.json()
    } else {
        output::printable(&output.text)
    };
    // A reader that has seen enough, such as `head`, is no reason to fail.
    let _ = std::io::stdout().write_all(text.as_bytes());
    ExitCode::from(code)
}

/// Clap repeats what it can't read. An address with a login in it must not get into a log like that.
fn without_logins(mut error: clap::Error) -> clap::Error {
    use clap::error::{ContextKind, ContextValue};
    for kind in [ContextKind::InvalidValue, ContextKind::InvalidArg] {
        if let Some(ContextValue::String(text)) = error.get(kind)
            && (text.contains('@') || text.contains("%40"))
        {
            error.insert(kind, ContextValue::String("…".into()));
        }
    }
    error
}

fn execute(cli: Cli) -> Result<(Output, u8)> {
    let root = cli.store.map_or_else(Store::default_root, Ok)?;
    // Before the store is opened, which would create one.
    #[cfg(feature = "ui")]
    if let Command::Quit { timeout } = cli.command {
        return Ok((window::quit(&root, Duration::from_secs(timeout))?, 0));
    }
    let store = Store::open(&root)?;
    let output = match cli.command {
        #[cfg(feature = "ui")]
        Command::Quit { .. } => unreachable!("done above"),
        Command::Key(Key::Create) => output::key(&store.create_key()?),
        Command::Key(Key::Show) => output::key(&store.public_key()?),
        Command::Key(Key::Invite { repository, name }) => github::invite(&store, repository, name)?,
        Command::Publish(args) => publish(&store, args)?,
        Command::Releases(command) => return releases(&store, command),
        Command::Source(command) => network::source(&store, command, cli.json)?,
        Command::Sync { source, prepare } => return network::sync(&store, source, prepare),
        Command::Watch { source } => return network::watch(store, source, cli.json),
        Command::Fetch { release, source } => network::fetch(&store, &release, source)?,
        Command::Serve(args) => return network::serve(store, args, cli.json),
        Command::Server(command) => network::server(&store, command)?,
        Command::Build(args) => building::build(&store, args, cli.json)?,
        Command::Project(command) => return project::project(&store, command, cli.json),
        Command::Run(args) => return run(&store, args, cli.json),
        Command::Runs(Runs::List { app }) => {
            let mut listing = readable_runs(&store)?;
            let wanted = |r: &RunRecord| app.as_ref().is_none_or(|app| r.release.app == *app);
            listing.runs.retain(wanted);
            output::runs(&store, &listing)
        }
        Command::Runs(Runs::Show { run }) => output::run_details(&store, &store.run(&run)?),
        Command::Runs(Runs::Note { run, text }) => {
            let run = store.set_note(&store.run(&run)?.run, &text)?;
            // The note is saved, whatever comes of this. The next run or sync tries again.
            let run = match run.is_waiting() {
                true => network::send_run(&store, &run.run)?,
                false => run,
            };
            output::run_details(&store, &run)
        }
        Command::Runs(Runs::Send { run }) => return network::send(&store, run),
        Command::Runs(Runs::Wait {
            note: Some(run),
            since,
            timeout,
            ..
        }) => {
            let run = store.run(&run)?.run;
            let timeout = timeout.map(Duration::from_secs);
            output::run_details(&store, &store.wait_for_note(&run, since, timeout)?)
        }
        Command::Runs(Runs::Wait {
            app,
            release,
            after,
            timeout,
            ..
        }) => {
            let wanted = Wanted {
                app,
                release: release.map(|r| store.find(&r)).transpose()?,
                after: after.map(|r| store.run(&r)).transpose()?,
            };
            readable_runs(&store)?;
            let timeout = timeout.map(Duration::from_secs);
            output::run_details(&store, &store.wait_for_report(&wanted, timeout)?)
        }
        Command::Storage(Storage::Show { source: None }) => {
            let more = json!({"store": store.root()});
            output::usage(&store.root().display().to_string(), more, &store.usage()?)
        }
        Command::Storage(Storage::Show {
            source: Some(source),
        }) => network::usage(&store, &source)?,
        Command::Storage(Storage::Clean {
            dry_run,
            source: Some(source),
            yes,
        }) => network::clean(&store, &source, dry_run, yes, cli.json)?,
        Command::Storage(Storage::Clean { dry_run, .. }) => {
            output::cleaned(&store.clean_by_policy(jiff::Timestamp::now(), dry_run)?)
        }
        Command::Storage(Storage::Policy {
            change,
            source: Some(source),
        }) => network::policy(&store, &source, &change)?,
        Command::Storage(Storage::Policy { change, .. }) => policy(&store, &change)?,
    };
    Ok((output, 0))
}

fn policy(store: &Store, change: &PolicyChange) -> Result<Output> {
    let old = Settings::read(store)?;
    let mut known = output::Known {
        place: store.root().display().to_string(),
        settings: old,
        last: store.last_cleanup(),
        remote: None,
        planned: None,
    };
    if !change.is_empty() {
        let policy = change.applied_to(&old).policy;
        known.planned = Some(store.clean(&policy, jiff::Timestamp::now(), true)?);
        known.settings = store.change_settings(|old| Ok(change.applied_to(old)))?;
    }
    let changed = known.settings != old;
    Ok(output::policy(&known, changed).and("store", &store.root()))
}

/// All runs, with a warning for each that is left out.
fn readable_runs(store: &Store) -> Result<RunListing> {
    let listing = store.list_runs()?;
    for bad in &listing.unreadable {
        let reason = output::printable(&output::continued(&bad.reason));
        eprintln!("warning: the run {} is left out: {reason}", bad.run);
    }
    Ok(listing)
}

fn publish(store: &Store, args: Publish) -> Result<Output> {
    let build = args.build || !args.target.is_empty();
    let mut plan = publish::plan(publish::Request {
        manifest: args.manifest,
        title: args.title,
        notes: args.notes,
        version: args.version,
        revision: args.revision,
        targets: args.target,
        no_source: args.no_source,
        no_branch: args.no_branch,
    })?;
    plan.use_earlier(store, build)?;
    if plan.commit.as_ref().is_some_and(|c| c.dirty) {
        eprintln!(
            "warning: the working tree has changes that are not in the commit. The release says so, but nobody can look them up"
        );
    }
    if let Some(missing) = output::unpublished(&plan) {
        eprintln!("warning: {missing}");
    }
    if args.dry_run {
        return Ok(output::plan(&plan));
    }
    let release = publish::publish(store, &plan, &mut |step| eprintln!("{step}"))?;
    Ok(output::published(store, &plan, &release))
}

fn releases(store: &Store, command: Releases) -> Result<(Output, u8)> {
    let output = match command {
        Releases::List { app } => {
            let mut listing = Listing::merged(&store.all_trusted()?)?;
            let wanted = |id: &Id| app.as_ref().is_none_or(|app| app == id);
            listing.releases.retain(|r| wanted(&r.record().app.id));
            listing.refused.retain(|r| wanted(&r.app));
            output::releases(store, &listing)
        }
        Releases::Show { release } => {
            let found = store.find(&release)?;
            let source = store.trusted(&found.source)?;
            output::release(store, &source.release(&found.app, &found.release)?)
        }
        Releases::Verify { release } => return verify(store, release),
        Releases::Unpack { release, dir } => {
            let found = store.find(&release)?;
            let source = store.trusted(&found.source)?;
            let release = source.release(&found.app, &found.release)?;
            output::unpacked(&release, &unpack(store, &source, &release, &dir)?)
        }
        Releases::Pin(named) => {
            let found = store.find(&named.release)?;
            match named.on_server {
                true => network::server_of(store, &found)?.set_pinned(
                    &found.app,
                    &found.release,
                    true,
                )?,
                false => store.set_pinned(&found, true)?,
            }
            output::done(&found, "pinned", named.on_server)
        }
        Releases::Unpin(named) => {
            let found = store.find(&named.release)?;
            match named.on_server {
                true => network::server_of(store, &found)?.set_pinned(
                    &found.app,
                    &found.release,
                    false,
                )?,
                false => store.set_pinned(&found, false)?,
            }
            output::done(&found, "unpinned", named.on_server)
        }
        Releases::Remove(named) => {
            let found = store.find(&named.release)?;
            match named.on_server {
                true => network::server_of(store, &found)?.remove(&found.app, &found.release)?,
                false => store.remove(&found)?,
            }
            output::done(&found, "removed", named.on_server)
        }
        Releases::Export { release, dir } => github::export(store, &release, &dir)?,
    };
    Ok((output, 0))
}

fn verify(store: &Store, only: Option<String>) -> Result<(Output, u8)> {
    let refs = match only {
        Some(text) => vec![store.find(&text)?],
        None => store.release_refs()?,
    };
    let mut results = Vec::new();
    for found in refs {
        let source = store.trusted(&found.source)?;
        let mut files = Vec::new();
        let mut reason = None;
        match source.release(&found.app, &found.release) {
            Ok(release) => {
                for payload in &release.record().payloads {
                    let state = store.check_file(payload)?;
                    if let FileState::Damaged { reason: why } = &state {
                        reason = Some(format!("{found}: {why}"));
                    }
                    files.push((payload.clone(), state));
                }
            }
            Err(e) if e.kind == Kind::Refused => reason = Some(e.message),
            Err(e) => return Err(e),
        }
        results.push(output::Verified {
            release: found,
            reason,
            files,
        });
    }
    let bad = results.iter().any(|r| r.reason.is_some());
    let code = if bad { exit_code(Kind::Refused) } else { 0 };
    Ok((output::verified(&results), code))
}

fn run(store: &Store, args: Run, json: bool) -> Result<(Output, u8)> {
    let target = Target::current();
    let release = match &args.release {
        Some(text) => {
            let start = args
                .source
                .as_ref()
                .map(|s| format!("{s}/"))
                .unwrap_or_default();
            let found = store.find(&format!("{start}{}/{text}", args.app))?;
            let source = store.trusted(&found.source)?;
            source.release(&found.app, &found.release)?
        }
        None => newest(store, args.source.as_ref(), &args.app, &target, args.build)?,
    };
    let request = run::Request {
        action: args.action,
        variant: args.variant,
        args: args.args,
        note: args.note,
        keep_report: args.no_report,
        ..run::Request::default()
    };
    // What is missing or too long is better known before a long download than after it. Preparing
    // has the message for a release without a build for this platform.
    let from_source = matches!(
        store.state(&release, &target),
        State::NeedsBuilding | State::BuiltHere
    );
    let picked = match release.record().build(&target).is_some() || from_source {
        true => Some(run::pick(release.record(), &target, &request)?.0.id.clone()),
        false => None,
    };
    if args.fetch && !from_source {
        network::download(store, &release)?;
    }
    check_downloaded(store, &release, &target)?;
    let source = store.trusted(release.source())?;

    let signals = Signals::watch()?;
    if from_source && args.build {
        let wish = building::Wish {
            again: false,
            no_report: request.keep_report,
            json,
        };
        building::make(store, &source, &release, picked.as_ref(), &wish, &signals)?;
    }
    // From here on a signal ends the app and records that, instead of ending only Rampe.
    signals.hold();
    let echo = (!json).then(|| Box::new(std::io::stderr()) as Box<dyn Write + Send>);
    let running = match from_source {
        true => {
            let build = store.local_build(&source, &release, &target)?;
            // The last look before it starts.
            if signals.has_stopped() {
                let name = ReleaseRef::from(&release);
                let message = format!("{name} was not started, because somebody asked to stop");
                return Err(Error::new(Kind::BuildFailed, message));
            }
            run::start_local(store, build, request, echo)
        }
        false => {
            let build = store.prepare(&source, &release, &target)?;
            run::start(store, build, request, echo)
        }
    };
    let record = running.and_then(|running| running.wait(&signals.stop));
    // Nothing is lost if this is interrupted. The next run or sync sends it.
    signals.let_go();
    // Also if the app couldn't be started: that is what its author needs to hear.
    network::send_waiting(store, release.source(), Effort::Waiting)?;
    let record = store.run(record?.run.as_str())?;
    let code = match record.outcome.is_success() {
        true => 0,
        false => APP_FAILED,
    };
    Ok((output::run(store, &record), code))
}

/// What a signal that asks Rampe to end does. At once, or while something is held by setting `stop`.
struct Signals {
    stop: Arc<AtomicBool>,
    at_once: Arc<AtomicBool>,
}

impl Signals {
    fn watch() -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let at_once = Arc::new(AtomicBool::new(true));
        for signal in [SIGINT, SIGTERM, SIGHUP] {
            signal_hook::flag::register_conditional_shutdown(signal, 128 + signal, at_once.clone())
                .and_then(|_| signal_hook::flag::register(signal, stop.clone()))
                .map_err(|e| Error::new(Kind::Io, format!("can't handle signals: {e}")))?;
        }
        Ok(Signals { stop, at_once })
    }

    fn hold(&self) {
        self.at_once.store(false, Ordering::Relaxed);
    }

    fn let_go(&self) {
        self.at_once.store(true, Ordering::Relaxed);
    }

    fn has_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// Unpacks source, and cleans up if a signal ends that.
fn unpack(store: &Store, source: &TrustedSource, release: &Release, to: &Path) -> Result<PathBuf> {
    let stop = Arc::new(AtomicBool::new(false));
    let which = Arc::new(AtomicUsize::new(0));
    for signal in [SIGINT, SIGTERM, SIGHUP] {
        // A second one ends it at once.
        signal_hook::flag::register_conditional_shutdown(signal, 128 + signal, stop.clone())
            .and_then(|_| {
                let number = signal.unsigned_abs() as usize;
                signal_hook::flag::register_usize(signal, which.clone(), number)
            })
            .and_then(|_| signal_hook::flag::register(signal, stop.clone()))
            .map_err(|e| Error::new(Kind::Io, format!("can't handle signals: {e}")))?;
    }
    let unpacked = store.unpack_source(source, release, to, &|| !stop.load(Ordering::Relaxed));
    if unpacked.is_err() && stop.load(Ordering::Relaxed) {
        // Whoever started this sees that a signal ended it, as if nobody had caught it.
        let signal = which.load(Ordering::Relaxed) as i32;
        let _ = signal_hook::low_level::emulate_default_handler(signal);
    }
    unpacked
}

/// Downloading something large is the user's decision, so running doesn't do it silently.
fn check_downloaded(store: &Store, release: &Release, target: &Target) -> Result<()> {
    let name = rampe_core::store::ReleaseRef::from(release);
    let source = release.source();
    match store.state(release, target) {
        State::Available => {
            let size = release.record().build(target).map_or(0, |p| p.size);
            Err(Error::unavailable(format!(
                "{name} is on `{source}` and not on this computer yet ({}). Add --fetch, or run `rampe fetch {name}` first",
                size_text(size)
            )))
        }
        State::Expired if source.as_str() != Store::LOCAL => Err(Error::unavailable(format!(
            "the files of {name} have expired on `{source}`. Publish it again there, and pin what should stay"
        ))),
        // Preparing it has the message for the rest.
        _ => Ok(()),
    }
}

/// The newest release of an app. Never an older one instead because the newest doesn't run here:
/// the caller would believe that they saw the newest.
///
/// One that has to be built here counts if that was done, or if it is about to be.
fn newest(
    store: &Store,
    source: Option<&Id>,
    app: &Id,
    target: &Target,
    build: bool,
) -> Result<Release> {
    let sources: Vec<TrustedSource> = match source {
        Some(source) => vec![store.trusted(source)?],
        None => store.all_trusted()?,
    };
    let mut listing = Listing::merged(&sources)?;
    listing.releases.retain(|r| r.record().app.id == *app);
    for refused in listing.refused.iter().filter(|r| r.app == *app) {
        let id = &refused.release;
        let reason = output::printable(&output::continued(&refused.reason));
        eprintln!("warning: {app}/{id} is refused: {reason}");
    }
    let Some(newest) = listing.releases.first() else {
        return Err(Error::not_found(format!(
            "there is no verified release of `{app}`, see `rampe releases list`"
        )));
    };
    // Which of them is meant is not for the clock to decide: each source is trusted for itself.
    if let Some(other) = listing
        .releases
        .iter()
        .find(|r| r.source() != newest.source())
    {
        return Err(Error::invalid(format!(
            "`{app}` is offered by `{}` and `{}`, choose one with --source",
            newest.source(),
            other.source()
        )));
    }
    let starts = match store.state(newest, target) {
        State::BuiltHere => true,
        State::NeedsBuilding => build,
        _ => newest.record().build(target).is_some(),
    };
    if !starts {
        let id = &newest.record().release;
        let older = listing.releases.iter().map(Release::record);
        let hint = match older.clone().find(|r| r.build(target).is_some()) {
            Some(older) => format!("The newest that has one is {}", older.release),
            None => "No other release has one either".to_owned(),
        };
        if newest.record().is_only_branch() {
            return Err(Error::unavailable(format!(
                "the newest release {app}/{id} has no build, it is a branch. `rampe project open --release {app}/{id}` opens it. {hint}"
            )));
        }
        let source = store.about_source(newest, target);
        let source = source.map_or_else(String::new, |line| format!(". {line}"));
        let needs = store.about_needs(newest, target);
        let needs = needs.map_or_else(String::new, |line| format!("\n{line}"));
        return Err(Error::unavailable(format!(
            "the newest release {app}/{id} has no build for {target}{source}. {hint}{needs}"
        )));
    }
    Ok(newest.clone())
}
