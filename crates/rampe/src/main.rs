//! The `rampe` command. Parses arguments, calls `rampe-core` and prints. `docs/cli.md` documents
//! the commands, the JSON and the exit codes.

mod output;
#[cfg(feature = "ui")]
mod window;

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use clap::{Args, Parser, Subcommand};
use rampe_core::cleanup::Policy;
use rampe_core::model::{Id, Target};
use rampe_core::release::Release;
use rampe_core::source::TrustedSource;
use rampe_core::store::{FileState, Store};
use rampe_core::{Error, Kind, Result, publish, run};
use serde_json::json;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use output::Output;

/// Publish, run and look after releases of apps that are still being made.
#[derive(Parser)]
#[command(version, arg_required_else_help = true)]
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
    /// What was published.
    #[command(subcommand)]
    Releases(Releases),
    /// Start a release and record its output, files and exit status.
    Run(Run),
    /// What happened when releases were run.
    #[command(subcommand)]
    Runs(Runs),
    /// How much is kept, and cleaning up.
    #[command(subcommand)]
    Storage(Storage),
}

#[derive(Subcommand)]
enum Key {
    /// Create the publishing key. Needed once per machine.
    Create,
    /// Show the public key and its fingerprint.
    Show,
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
    /// Build only this target. Can be repeated. Default: all in the manifest.
    #[arg(long, value_name = "TARGET")]
    target: Vec<Target>,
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
    /// Keep a release's files through every cleanup.
    Pin { release: String },
    /// Leave a release to the cleanup policy again.
    Unpin { release: String },
    /// Remove a release and its record. Its runs stay.
    Remove { release: String },
}

#[derive(Args)]
struct Run {
    app: Id,
    /// An id or the start of one. Default: the newest.
    release: Option<String>,
    /// Default: the first action that runs on this platform.
    #[arg(long)]
    action: Option<Id>,
    #[arg(long)]
    variant: Option<Id>,
    /// Kept with the run.
    #[arg(long)]
    note: Option<String>,
}

#[derive(Subcommand)]
enum Runs {
    /// List runs, newest first.
    List { app: Option<Id> },
    /// Show one run with the end of its output. RUN is an id or the start of one.
    Show { run: String },
}

#[derive(Subcommand)]
enum Storage {
    /// Show what takes space.
    Show,
    /// Remove files by the policy. Records and runs stay.
    Clean {
        /// Only say what would go, and why.
        #[arg(long)]
        dry_run: bool,
    },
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
    }
}

fn main() -> ExitCode {
    #[cfg(feature = "ui")]
    if let Some(code) = window::open() {
        return code;
    }
    let cli = Cli::parse();
    let json = cli.json;
    let (output, code) = match execute(cli) {
        Ok(done) => done,
        Err(e) => {
            if !json {
                eprintln!("error: {e}");
            }
            let error = json!({"error": {"kind": e.kind.name(), "message": e.message}});
            (Output::new(error, String::new()), exit_code(e.kind))
        }
    };
    let text = if json { output.json() } else { output.text };
    // A reader that has seen enough, such as `head`, is no reason to fail.
    let _ = std::io::stdout().write_all(text.as_bytes());
    ExitCode::from(code)
}

fn execute(cli: Cli) -> Result<(Output, u8)> {
    let root = cli.store.map_or_else(Store::default_root, Ok)?;
    let store = Store::open(&root)?;
    let output = match cli.command {
        Command::Key(Key::Create) => output::key(&store.create_key()?),
        Command::Key(Key::Show) => output::key(&store.public_key()?),
        Command::Publish(args) => publish(&store, args)?,
        Command::Releases(command) => return releases(&store, command),
        Command::Run(args) => return run(&store, args, cli.json),
        Command::Runs(Runs::List { app }) => {
            let mut runs = store.runs()?;
            runs.retain(|r| app.as_ref().is_none_or(|app| r.release.app == *app));
            output::runs(&store, &runs)
        }
        Command::Runs(Runs::Show { run }) => output::run_details(&store, &store.run(&run)?),
        Command::Storage(Storage::Show) => output::usage(store.root(), &store.usage()?),
        Command::Storage(Storage::Clean { dry_run }) => {
            let policy = Policy::read(&store)?;
            output::cleaned(&store.clean(&policy, jiff::Timestamp::now(), dry_run)?)
        }
    };
    Ok((output, 0))
}

fn publish(store: &Store, args: Publish) -> Result<Output> {
    let plan = publish::plan(publish::Request {
        manifest: args.manifest,
        title: args.title,
        notes: args.notes,
        version: args.version,
        targets: args.target,
    })?;
    if plan.commit.as_ref().is_some_and(|c| c.dirty) {
        eprintln!(
            "warning: the working tree has changes that are not in the commit. The release says so, but nobody can look them up"
        );
    }
    if plan.manifest.source.is_some() {
        eprintln!("warning: [source] is checked but not published yet, only builds are");
    }
    if args.dry_run {
        return Ok(output::plan(&plan));
    }
    let release = publish::publish(store, &plan, &mut |step| eprintln!("{step}"))?;
    Ok(output::published(store, &release))
}

fn releases(store: &Store, command: Releases) -> Result<(Output, u8)> {
    let source = TrustedSource::local(store)?;
    let output = match command {
        Releases::List { app } => {
            let mut listing = source.releases()?;
            let wanted = |id: &Id| app.as_ref().is_none_or(|app| app == id);
            listing.releases.retain(|r| wanted(&r.record().app.id));
            listing.refused.retain(|r| wanted(&r.app));
            output::releases(store, &source, &listing)
        }
        Releases::Show { release } => {
            let found = store.find(&release)?;
            output::release(store, &source.release(&found.app, &found.release)?)
        }
        Releases::Verify { release } => return verify(store, &source, release),
        Releases::Pin { release } => {
            let found = store.find(&release)?;
            store.set_pinned(&found, true)?;
            output::done(&found, "pinned")
        }
        Releases::Unpin { release } => {
            let found = store.find(&release)?;
            store.set_pinned(&found, false)?;
            output::done(&found, "unpinned")
        }
        Releases::Remove { release } => {
            let found = store.find(&release)?;
            store.remove(&found)?;
            output::done(&found, "removed")
        }
    };
    Ok((output, 0))
}

fn verify(store: &Store, source: &TrustedSource, only: Option<String>) -> Result<(Output, u8)> {
    let refs = match only {
        Some(text) => vec![store.find(&text)?],
        None => store.release_refs()?,
    };
    let mut results = Vec::new();
    for found in refs {
        if found.source != *source.id() {
            continue;
        }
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
    let source = TrustedSource::local(store)?;
    let target = Target::current();
    let release = match args.release {
        Some(text) => {
            let found = store.find(&format!("{}/{text}", args.app))?;
            source.release(&found.app, &found.release)?
        }
        None => newest(&source, &args.app, &target)?,
    };

    // From here on a signal ends the app and records that, instead of ending only Rampe.
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM, SIGHUP] {
        signal_hook::flag::register(signal, stop.clone())
            .map_err(|e| Error::new(Kind::Io, format!("can't handle signals: {e}")))?;
    }
    let build = store.prepare(&source, &release, &target)?;
    let request = run::Request {
        action: args.action,
        variant: args.variant,
        note: args.note,
        ..run::Request::default()
    };
    let echo = (!json).then(|| Box::new(std::io::stderr()) as Box<dyn Write + Send>);
    let running = run::start(store, build, request, echo)?;
    let record = running.wait(&stop)?;
    let code = match record.outcome.is_success() {
        true => 0,
        false => APP_FAILED,
    };
    Ok((output::run(store, &record), code))
}

/// The newest release of an app. Never an older one instead because the newest doesn't run here:
/// the caller would believe that they saw the newest.
fn newest(source: &TrustedSource, app: &Id, target: &Target) -> Result<Release> {
    let mut listing = source.releases()?;
    listing.releases.retain(|r| r.record().app.id == *app);
    for refused in listing.refused.iter().filter(|r| r.app == *app) {
        let id = &refused.release;
        eprintln!("warning: {app}/{id} is refused: {}", refused.reason);
    }
    let Some(newest) = listing.releases.first() else {
        return Err(Error::not_found(format!(
            "there is no verified release of `{app}`, see `rampe releases list`"
        )));
    };
    if newest.record().build(target).is_none() {
        let id = &newest.record().release;
        let older = listing.releases.iter().map(Release::record);
        let hint = match older.clone().find(|r| r.build(target).is_some()) {
            Some(older) => format!("The newest that has one is {}", older.release),
            None => "No other release has one either".to_owned(),
        };
        return Err(Error::unavailable(format!(
            "the newest release {app}/{id} has no build for {target}. {hint}"
        )));
    }
    Ok(newest.clone())
}
