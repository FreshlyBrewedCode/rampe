//! Starting an app and keeping what it leaves: its output, exit status and files.
//!
//! A run lives in `runs/<id>`. Its `lock` file is held by the launcher and, as standard input, by
//! the app itself. So the app counts as running for as long as it exists, also when the launcher
//! was killed. A run that has no recorded end and whose lock is free is `lost`.

use std::collections::{BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
use serde::{Deserialize, Serialize};

use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::github::Repository;
use crate::login::SearchPath;
use crate::made::{LocalBuild, MADE_HERE, Making, ceiling, program};
use crate::model::{Action, BlobId, Id, ReleaseRecord, Target, Variant, check_text};
use crate::release::Release;
use crate::report::{Received, Sending, check_file_path, dropped_path};
use crate::repositories::{Added, origin_of, write_origin};
use crate::store::{Build, ReleaseRef, Store, StoreLock};

/// How long an app may take to end after it was asked to, before it is killed.
const STOP_TIME: Duration = Duration::from_secs(5);

/// How long to wait for the rest of the output when the app has ended but something it started
/// still holds the pipe.
const DRAIN_TIME: Duration = Duration::from_secs(1);

/// Characters in a note, also in one from another computer.
pub(crate) const NOTE_LIMIT: usize = 64 * 1024;

/// Extra arguments of a run, and all their bytes together. Far below what systems allow, because
/// they are part of the record that travels in a report.
const ARGS_LIMIT: usize = 1000;
const ARGS_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Default)]
pub struct Request {
    /// The first action that runs on this target and isn't hidden if not given.
    pub action: Option<Id>,
    /// The action's default if not given.
    pub variant: Option<Id>,
    /// Added after those of the action and the variant.
    pub args: Vec<String>,
    pub note: Option<String>,
    /// Keep the report here, also if the release is from a build server.
    pub keep_report: bool,
    pub limits: Limits,
}

/// How much of a run is kept.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Bytes of output. The beginning and the end survive, the middle goes.
    pub output: usize,
    /// Bytes of files from `RAMPE_RUN_DIR`.
    pub file_bytes: u64,
    pub files: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            output: 8 * 1024 * 1024,
            file_bytes: 256 * 1024 * 1024,
            files: 1000,
        }
    }
}

/// `run.json`, and what `rampe runs show --json` prints.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunRecord {
    pub run: Id,
    #[serde(flatten)]
    pub release: ReleaseRef,
    /// The fingerprint of the key that signed the release.
    #[serde(default)]
    pub key: Option<String>,
    /// The GitHub repository that the release came from, if it did. Nothing about such a run goes
    /// anywhere, also not to a build server with the same key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<Repository>,
    pub target: Target,
    pub action: Id,
    pub variant: Option<Id>,
    /// If it was built from source on the computer where this ran: whether this is that build, or
    /// a start of what it made. Everybody else ran what was published. A build server from before
    /// this drops it, and the first line of the log says it too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_here: Option<MadeHere>,
    /// Extra arguments that somebody gave for this run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    pub note: Option<String>,
    /// When the note was last changed, by the clock of the computer that it was written on. Orders
    /// the versions of a note, also when they arrive out of order. Also set for a removed one.
    #[serde(default)]
    pub note_written: Option<Timestamp>,
    pub started: Timestamp,
    /// Absent while running, and for a lost run.
    pub ended: Option<Timestamp>,
    pub outcome: Outcome,
    /// Bytes the app wrote, also those that were left out of the log.
    pub output_bytes: u64,
    pub output_dropped: u64,
    /// What the app left in `RAMPE_RUN_DIR`.
    pub files: Vec<RunFile>,
    /// What it left there too, but went over a limit or was not a plain file. Not kept.
    pub files_dropped: Vec<RunFile>,
    /// Whether this went back to the build server.
    #[serde(default)]
    pub report: Sending,
    /// Whether the build server has the note as it is now. While the report hasn't arrived, the
    /// note goes with it and stays `unsent`. `off` if there never was one, or if it stays here.
    #[serde(default)]
    pub note_report: Sending,
    /// Set on a build server for a run on another computer.
    #[serde(default)]
    pub received: Option<Received>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MadeHere {
    /// This was the build.
    Build,
    /// This started what a build here had made.
    Run,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunFile {
    pub path: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum Outcome {
    Running,
    Exited {
        code: i32,
    },
    Killed {
        signal: i32,
    },
    /// It never started.
    Failed {
        error: String,
    },
    /// The launcher was killed, so nobody saw how it ended.
    Lost,
}

impl Outcome {
    pub fn is_success(&self) -> bool {
        *self == Outcome::Exited { code: 0 }
    }
}

/// What a process was started from. It is held until its end is recorded.
enum Held {
    Published(#[expect(dead_code, reason = "held for its lock")] Build),
    MadeHere(#[expect(dead_code, reason = "held for its lock")] LocalBuild),
    Making {
        making: Making,
        /// Whether the build server hears of it if it fails.
        reports: bool,
    },
}

/// An app that was started, or a build. Its record says which, in `made_here`. Call
/// [`wait`](Running::wait) to record how it ends.
pub struct Running {
    store: Store,
    record: RunRecord,
    dir: PathBuf,
    limits: Limits,
    child: Child,
    log: Arc<Mutex<Log>>,
    drained: mpsc::Receiver<()>,
    /// Bytes at the start of the log that are Rampe's own.
    own_bytes: u64,
    held: Held,
    // Held until the end is recorded.
    _lock: File,
}

/// What to start, and what to say about it.
struct Launch<'a> {
    release: &'a Release,
    target: &'a Target,
    action: Id,
    variant: Option<&'a Variant>,
    /// Not there if it can't be started. Then that is what the run says.
    program: Result<PathBuf>,
    /// What the release calls it.
    shown: String,
    args: &'a [String],
    dir: &'a Path,
    /// Which of the two it is, and in which directory of `made-here`.
    made: Option<(MadeHere, &'a BlobId)>,
    /// Where it finds programs, if not where this process does.
    path: Option<&'a SearchPath>,
    /// Whether the report goes back from the start.
    reports: bool,
}

/// A process with everything but what it was started from.
struct Launched {
    record: RunRecord,
    dir: PathBuf,
    child: Child,
    log: Arc<Mutex<Log>>,
    drained: mpsc::Receiver<()>,
    own_bytes: u64,
    lock: File,
}

impl Launched {
    fn holding(self, store: &Store, limits: Limits, held: Held) -> Running {
        Running {
            store: store.clone(),
            record: self.record,
            dir: self.dir,
            limits,
            child: self.child,
            log: self.log,
            drained: self.drained,
            own_bytes: self.own_bytes,
            held,
            _lock: self.lock,
        }
    }
}

/// The directory of a build, without links in its path.
fn real(dir: &Path) -> Result<PathBuf> {
    fs::canonicalize(dir).at(dir)
}

/// Starts an action. `echo` gets the app's output as it comes.
pub fn start(
    store: &Store,
    build: Build,
    request: Request,
    echo: Option<Box<dyn Write + Send>>,
) -> Result<Running> {
    let current = Target::current();
    if *build.target() != current {
        let message = format!("this is {current}, the build is for {}", build.target());
        return Err(Error::unavailable(message));
    }
    let (action, variant) = pick(build.release().record(), build.target(), &request)?;
    let launch = &action.run[build.target()].command;
    let root = real(build.dir())?;
    let program = root.join(launch.program.as_str());
    let inside = fs::canonicalize(&program).is_ok_and(|p| p.starts_with(&root) && p.is_file());
    if !inside {
        let message = format!("the build has no program {}", launch.program);
        return Err(Error::unavailable(message));
    }
    let what = Launch {
        release: build.release(),
        target: build.target(),
        action: action.id.clone(),
        variant,
        program: Ok(program),
        shown: launch.program.to_string(),
        args: &launch.args,
        dir: &root,
        made: None,
        path: None,
        reports: !request.keep_report && sends_reports(store, build.release())?,
    };
    let limits = request.limits;
    let launched = launch_with(store, store.lock()?, what, request, echo)?;
    Ok(launched.holding(store, limits, Held::Published(build)))
}

/// Starts an action from what was built on this computer. That is allowed or not at this moment,
/// whatever it was when it was built. The action gets the same arguments and environment as from a
/// published build. Only its command is the one for this.
pub fn start_local(
    store: &Store,
    build: LocalBuild,
    request: Request,
    echo: Option<Box<dyn Write + Send>>,
) -> Result<Running> {
    let record = build.release().record();
    let (action, variant) = pick(record, build.target(), &request)?;
    let says = record.buildable(build.target());
    let command = says.and_then(|says| says.run.get(&action.id));
    let command = command.ok_or_else(|| {
        let message = format!("the action `{}` can't be started from source", action.id);
        Error::unavailable(message)
    })?;
    let reports = !request.keep_report && sends_reports(store, build.release())?;
    let limits = request.limits;
    // From here to the start nobody can take the permission back or give the name to another
    // source.
    let lock = store.lock()?;
    store.check_building(&lock, build.trust())?;
    store.check_made_id(&lock, build.release(), build.target(), Some(build.id()))?;
    if !store.is_made(build.id()) {
        return Err(store.no_build(build.release(), build.target()));
    }
    let root = real(build.dir())?;
    let program = program(&root, command, build.path())?;
    let what = Launch {
        release: build.release(),
        target: build.target(),
        action: action.id.clone(),
        variant,
        program: Ok(program),
        shown: command.program().to_owned(),
        args: &command.words()[1..],
        dir: &root,
        made: Some((MadeHere::Run, build.id())),
        path: build.path(),
        reports,
    };
    let launched = launch_with(store, lock, what, request, echo)?;
    Ok(launched.holding(store, limits, Held::MadeHere(build)))
}

/// Starts the build of what [`start_making`](Store::start_making) has unpacked, if that is still
/// allowed. It is a run with the action `build`. When it has succeeded,
/// [`local_build`](Store::local_build) has it. A build that failed leaves only its log, and the
/// build server gets that like the report of any run, unless `keep_report`. What succeeded or was
/// stopped stays here, because nobody there could tell it from somebody who tried the app.
///
/// `None` if the release says that there is nothing to do before it starts. Then it is finished.
pub fn build(
    store: &Store,
    making: Making,
    keep_report: bool,
    limits: Limits,
    echo: Option<Box<dyn Write + Send>>,
) -> Result<Option<Running>> {
    let launched = launch_build(store, &making, keep_report, limits, echo);
    match launched {
        Ok(Some((launched, reports))) => {
            let held = Held::Making { making, reports };
            Ok(Some(launched.holding(store, limits, held)))
        }
        Ok(None) => {
            making.finish(store, None)?;
            Ok(None)
        }
        Err(e) => {
            let _ = making.discard(store);
            Err(e)
        }
    }
}

fn launch_build(
    store: &Store,
    making: &Making,
    keep_report: bool,
    limits: Limits,
    echo: Option<Box<dyn Write + Send>>,
) -> Result<Option<(Launched, bool)>> {
    let release = making.release();
    let reports = !keep_report && sends_reports(store, release)?;
    let lock = store.lock()?;
    store.check_building(&lock, making.trust())?;
    store.check_made_id(&lock, release, making.target(), Some(making.id()))?;
    let says = release.record().buildable(making.target());
    let says = says.ok_or_else(|| store.no_build(release, making.target()))?;
    let Some(command) = &says.build else {
        return Ok(None);
    };
    let root = real(&making.tree())?;
    let what = Launch {
        release,
        target: making.target(),
        action: "build".parse()?,
        variant: None,
        program: program(&root, command, making.path()),
        shown: command.program().to_owned(),
        args: &command.words()[1..],
        dir: &root,
        made: Some((MadeHere::Build, making.id())),
        path: making.path(),
        reports,
    };
    let request = Request {
        limits,
        ..Request::default()
    };
    let launched = launch_with(store, lock, what, request, echo)?;
    Ok(Some((launched, reports)))
}

/// Records a run and starts its process, with the store locked until both are done.
fn launch_with(
    store: &Store,
    guard: StoreLock,
    what: Launch<'_>,
    request: Request,
    echo: Option<Box<dyn Write + Send>>,
) -> Result<Launched> {
    let made_here = what.made.map(|(made, _)| made);
    let is_build = made_here == Some(MadeHere::Build);
    let started = files::now();
    let sending = |sends| match sends {
        true => Sending::Unsent,
        false => Sending::Off,
    };
    let sends = what.reports && !is_build;
    let mut record = RunRecord {
        run: files::timed_id(started)?,
        release: ReleaseRef::from(what.release),
        key: Some(what.release.key().id()),
        repository: what.release.repository().cloned(),
        target: what.target.clone(),
        action: what.action,
        variant: what.variant.map(|v| v.id.clone()),
        made_here,
        args: request.args,
        note_written: request.note.as_ref().map(|_| started),
        note_report: sending(sends && request.note.is_some()),
        note: request.note,
        started,
        ended: None,
        outcome: Outcome::Running,
        output_bytes: 0,
        output_dropped: 0,
        files: Vec::new(),
        files_dropped: Vec::new(),
        report: sending(sends),
        received: None,
    };
    let (dir, lock) = create_run(store, &guard, &record, what.made.map(|(_, id)| id))?;
    let log_path = dir.join("output.log");
    let log = File::create(&log_path).at(&log_path)?;
    let mut log = Log::new(log, request.limits.output);
    let line = made_here.map(|made| first_line(made, &record.release));
    let mut line = line.unwrap_or_default();
    line.extend(what.path.map(SearchPath::line));
    log.write(line.as_bytes());
    let log = Arc::new(Mutex::new(log));

    let started = what.program.map_err(|e| e.message).and_then(|program| {
        let mut command = std::process::Command::new(&program);
        command
            .args(what.args)
            .args(what.variant.iter().flat_map(|v| &v.args))
            .args(&record.args)
            .current_dir(what.dir);
        // Rampe's own settings, such as RAMPE_STORE, are none of the app's business.
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("RAMPE_") {
                command.env_remove(name);
            }
        }
        // There is no repository in what was unpacked, and one further up is about something else.
        if made_here.is_some()
            && let Some(dirs) = ceiling(what.dir)
        {
            command.env("GIT_CEILING_DIRECTORIES", dirs);
        }
        command.envs(what.path.map(|path| ("PATH", path.dirs())));
        command.envs(what.variant.iter().flat_map(|v| &v.env));
        match is_build {
            // Not the release: others with the same id get what is built here too.
            true => {
                let commit = what.release.record().commit.as_ref();
                command.envs(commit.map(|c| ("RAMPE_COMMIT", &c.id)));
            }
            false => {
                command
                    .env("RAMPE_RUN_DIR", dir.join("files"))
                    .env("RAMPE_RUN_ID", record.run.as_str())
                    .env("RAMPE_RELEASE", record.release.release.as_str());
            }
        }
        command
            .env("RAMPE_APP", record.release.app.as_str())
            .envs(what.variant.map(|v| ("RAMPE_VARIANT", v.id.as_str())))
            // Its own group, so that stopping it also stops what it started.
            .process_group(0);
        let spawned = spawn(command, &lock, log.clone(), echo);
        spawned.map_err(|e| format!("{} could not be started: {e}", what.shown))
    });
    match started {
        Ok((child, drained)) => Ok(Launched {
            record,
            dir,
            child,
            log,
            drained,
            own_bytes: line.len() as u64,
            lock,
        }),
        Err(error) => {
            let outcome = Outcome::Failed {
                error: error.clone(),
            };
            let run = record.run.clone();
            if is_build {
                record.report = sending(what.reports);
            }
            let record = finish(record, &dir, outcome, Some(files::now()), &request.limits)?;
            store.write_run(&guard, &record)?;
            let kind = match is_build {
                true => Kind::BuildFailed,
                false => Kind::Unavailable,
            };
            Err(Error::new(kind, format!("{error} (recorded as run {run})")))
        }
    }
}

/// Tells whoever reads the log what this was, also on a build server that knows only runs of what
/// it published.
fn first_line(made_here: MadeHere, release: &ReleaseRef) -> String {
    let ReleaseRef { app, release, .. } = release;
    match made_here {
        MadeHere::Build => format!(
            "[rampe: this is a build of {app}/{release} from its source, on the computer that the report is from]\n"
        ),
        MadeHere::Run => format!(
            "[rampe: this ran what was built from the source of {app}/{release}, on the computer that the report is from]\n"
        ),
    }
}

/// Nothing goes anywhere but to the build server that a release came from.
fn sends_reports(store: &Store, release: &Release) -> Result<bool> {
    if release.repository().is_some() {
        return Ok(false);
    }
    match store.source(release.source()) {
        Ok(linked) => Ok(linked.reports),
        Err(e) if e.kind == Kind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// What a request means for this release, or what is wrong with it. Callers can ask before they
/// download anything.
pub fn pick<'a>(
    record: &'a ReleaseRecord,
    target: &Target,
    request: &Request,
) -> Result<(&'a Action, Option<&'a Variant>)> {
    check_args(&request.args)?;
    if let Some(note) = &request.note {
        check_text("the note", note, NOTE_LIMIT)?;
    }
    let action = pick_action(record, target, request.action.as_ref())?;
    let variant = pick_variant(record, action, request.variant.as_ref())?;
    Ok((action, variant))
}

fn pick_action<'a>(
    record: &'a ReleaseRecord,
    target: &Target,
    id: Option<&Id>,
) -> Result<&'a Action> {
    let actions = &record.actions;
    let runs_here = |a: &&Action| record.starts_on(a, target);
    let Some(id) = id else {
        return actions
            .iter()
            .filter(|a| !a.hidden)
            .find(runs_here)
            .ok_or_else(|| Error::unavailable(format!("no action runs on {target}")));
    };
    let action = actions
        .iter()
        .find(|a| a.id == *id)
        .ok_or_else(|| unknown("action", id, actions.iter().map(|a| &a.id)))?;
    if !runs_here(&action) {
        let message = format!("the action `{id}` doesn't run on {target}");
        return Err(Error::unavailable(message));
    }
    Ok(action)
}

fn pick_variant<'a>(
    record: &'a ReleaseRecord,
    action: &Action,
    id: Option<&Id>,
) -> Result<Option<&'a Variant>> {
    let variants = &record.variants;
    let fitting = || {
        let fitting = variants.iter().filter(|v| v.applies_to(&action.id));
        let fitting: Vec<_> = fitting.map(|v| v.id.as_str()).collect();
        fitting.join(", ")
    };
    let Some(id) = id.or(action.default_variant.as_ref()) else {
        return match action.requires_variant {
            false => Ok(None),
            true => Err(Error::invalid(format!(
                "the action `{}` needs a variant, choose one with --variant: {}",
                action.id,
                fitting()
            ))),
        };
    };
    let variant = variants
        .iter()
        .find(|v| v.id == *id)
        .ok_or_else(|| unknown("variant", id, variants.iter().map(|v| &v.id)))?;
    if !variant.applies_to(&action.id) {
        let fitting = match fitting() {
            none if none.is_empty() => "It has no variants".to_owned(),
            some => format!("It has {some}"),
        };
        return Err(Error::invalid(format!(
            "the variant `{id}` is not for the action `{}`. {fitting}",
            action.id
        )));
    }
    Ok(Some(variant))
}

/// The limits for extra arguments, also in a report from another computer.
pub(crate) fn check_args(args: &[String]) -> Result<()> {
    if args.len() > ARGS_LIMIT || args.iter().map(String::len).sum::<usize>() > ARGS_BYTES {
        return Err(Error::invalid(format!(
            "there are more extra arguments than {ARGS_LIMIT}, or they are longer than {ARGS_BYTES} bytes together"
        )));
    }
    if args.iter().any(|arg| arg.contains('\0')) {
        return Err(Error::invalid("an argument can't contain a NUL character"));
    }
    Ok(())
}

fn unknown<'a>(what: &str, id: &Id, known: impl Iterator<Item = &'a Id>) -> Error {
    let known: Vec<_> = known.map(Id::as_str).collect();
    let known = match known.as_slice() {
        [] => "it has none".to_owned(),
        some => format!("it has {}", some.join(", ")),
    };
    Error::not_found(format!("the release has no {what} `{id}`, {known}"))
}

/// Makes the run's directory with its lock held before anybody else can see it.
fn create_run(
    store: &Store,
    guard: &StoreLock,
    record: &RunRecord,
    made: Option<&BlobId>,
) -> Result<(PathBuf, File)> {
    let workspace = store.workspace(guard)?;
    let new = workspace.path("run");
    fs::create_dir_all(new.join("files")).at(&new)?;
    let lock = files::lock_file(&new.join("lock"))?;
    lock.lock().at(&new)?;
    files::write_synced(&new.join("run.json"), &json(record)?)?;
    write_origin(&new, record.repository.as_ref())?;
    if let Some(id) = made {
        files::write_synced(&new.join(MADE_HERE), format!("{id}\n").as_bytes())?;
    }
    let dir = store.runs_dir().join(record.run.as_str());
    fs::rename(&new, &dir).at(&dir)?;
    files::sync_dir(&store.runs_dir())?;
    Ok((dir, lock))
}

/// What `run.json` says.
pub(crate) fn json(record: &RunRecord) -> Result<Vec<u8>> {
    serde_json::to_vec_pretty(record)
        .map_err(|e| Error::new(Kind::Io, format!("can't write the run record: {e}")))
}

fn spawn(
    mut command: std::process::Command,
    lock: &File,
    log: Arc<Mutex<Log>>,
    mut echo: Option<Box<dyn Write + Send>>,
) -> io::Result<(Child, mpsc::Receiver<()>)> {
    let (mut output, input) = io::pipe()?;
    command
        .stdin(Stdio::from(lock.try_clone()?))
        .stdout(input.try_clone()?)
        .stderr(input);
    let mut attempts = 0;
    let child = loop {
        match command.spawn() {
            // The program was written a moment ago. A process that this one forked at that time
            // may hold it open for writing until its own program starts.
            Err(e) if e.kind() == io::ErrorKind::ExecutableFileBusy && attempts < 50 => {
                attempts += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            other => break other?,
        }
    };
    // Closes this process's copies of the pipe, or its end would never be seen.
    drop(command);
    let (done, drained) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 16 * 1024];
        loop {
            match output.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    locked(&log).write(&buffer[..read]);
                    if let Some(echo) = &mut echo {
                        let _ = echo.write_all(&buffer[..read]).and_then(|()| echo.flush());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = done.send(());
    });
    Ok((child, drained))
}

fn locked(log: &Mutex<Log>) -> MutexGuard<'_, Log> {
    log.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Running {
    pub fn record(&self) -> &RunRecord {
        &self.record
    }

    /// Waits for the app to end and records the result. Setting `stop` asks it to end, and kills
    /// it if it doesn't within a few seconds.
    pub fn wait(mut self, stop: &AtomicBool) -> Result<RunRecord> {
        let (status, stopped) = self.wait_for_exit(stop)?;
        let _ = self.drained.recv_timeout(DRAIN_TIME);
        let mut built = Ok(());
        if let Held::Making { making, reports } = self.held {
            // Before anything is written: a disk that is full may be full of this.
            // Many tools end well when they are asked to end, with half of the work done.
            built = match status.success() && !stopped {
                true => making.finish(&self.store, Some(&self.record.run)),
                false => making.discard(&self.store),
            };
            if reports && !status.success() && !stopped {
                self.record.report = Sending::Unsent;
            }
        }
        let path = self.dir.join("output.log");
        let (bytes, dropped) = locked(&self.log).finish().at(&path)?;
        self.record.output_bytes = bytes.saturating_sub(self.own_bytes);
        self.record.output_dropped = dropped;
        let outcome = match (status.code(), status.signal()) {
            (Some(code), _) => Outcome::Exited { code },
            (None, signal) => Outcome::Killed {
                signal: signal.unwrap_or_default(),
            },
        };
        let ended = Some(files::now());
        let record = finish(self.record, &self.dir, outcome, ended, &self.limits)?;
        self.store.write_run(&self.store.lock()?, &record)?;
        built.map(|()| record)
    }

    /// Also says whether it was asked to end.
    fn wait_for_exit(&mut self, stop: &AtomicBool) -> Result<(ExitStatus, bool)> {
        let mut asked: Option<Instant> = None;
        let failed = |e| Error::new(Kind::Io, format!("lost track of the app: {e}"));
        let group = Pid::from_child(&self.child);
        loop {
            // A process that was just being started when the signal went out can have missed it. On
            // macOS nothing prevents that. Whoever started it has ended now, so none can follow. The
            // group can't be another one yet, because nobody has asked for the status so far.
            let look = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
            if asked.is_some() && matches!(waitid(WaitId::Pid(group), look), Ok(Some(_))) {
                let _ = kill_process_group(group, Signal::TERM);
            }
            // Signals are sent only between this check and the next, when the process id can't
            // have been given to another process yet.
            if let Some(status) = self.child.try_wait().map_err(failed)? {
                // Whoever asked just as it ended has asked too.
                let stopped = asked.is_some() || stop.load(Ordering::Relaxed);
                return Ok((status, stopped));
            }
            match asked {
                None if stop.load(Ordering::Relaxed) => {
                    let _ = kill_process_group(group, Signal::TERM);
                    asked = Some(Instant::now());
                }
                Some(since) if since.elapsed() > STOP_TIME => {
                    let _ = kill_process_group(group, Signal::KILL);
                }
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// The record of a run that has ended, whoever notices it. Drops the files that can't be kept.
fn finish(
    mut record: RunRecord,
    dir: &Path,
    outcome: Outcome,
    ended: Option<Timestamp>,
    limits: &Limits,
) -> Result<RunRecord> {
    let mut found = Found::default();
    found.collect(&dir.join("files"), "", limits)?;
    record.files = found.kept;
    record.files_dropped = found.dropped;
    record.outcome = outcome;
    record.ended = ended;
    Ok(record)
}

#[derive(Default)]
struct Found {
    kept: Vec<RunFile>,
    dropped: Vec<RunFile>,
    bytes: u64,
}

impl Found {
    /// Lists what the app left, in order of name, and deletes what can't be kept. Links are never
    /// followed: a report must not carry files from elsewhere on this computer. A directory with a
    /// name that no report can have goes as a whole.
    fn collect(&mut self, path: &Path, name: &str, limits: &Limits) -> Result<()> {
        let meta = match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other.at(path)?,
        };
        let allowed = name.is_empty() || check_file_path(name).is_ok();
        if meta.is_dir() && allowed {
            let mut entries = Vec::new();
            for entry in fs::read_dir(path).at(path)? {
                entries.push(entry.at(path)?.file_name());
            }
            entries.sort();
            for entry in entries {
                let shown = entry.to_string_lossy();
                let name = match name {
                    "" => shown.into_owned(),
                    _ => format!("{name}/{shown}"),
                };
                self.collect(&path.join(&entry), &name, limits)?;
            }
            return Ok(());
        }
        let bytes = files::size(path);
        let fits =
            self.kept.len() < limits.files && bytes <= limits.file_bytes.saturating_sub(self.bytes);
        if meta.is_file() && allowed && fits {
            self.bytes += bytes;
            let path = name.to_owned();
            self.kept.push(RunFile { path, bytes });
            return Ok(());
        }
        // A cache can have directories that nobody may write to. The run counts all the same, and
        // what is left of them belongs to no report.
        let _ = match meta.is_dir() {
            true => fs::remove_dir_all(path),
            false => fs::remove_file(path),
        };
        let path = dropped_path(name);
        self.dropped.push(RunFile { path, bytes });
        Ok(())
    }
}

/// Keeps the first and the last part of the output within a limit. The start says what ran, the
/// end says how it died.
struct Log {
    file: File,
    head_left: usize,
    tail: VecDeque<u8>,
    tail_limit: usize,
    bytes: u64,
    error: Option<io::Error>,
    finished: bool,
}

impl Log {
    fn new(file: File, limit: usize) -> Self {
        Log {
            file,
            head_left: limit / 2,
            tail: VecDeque::new(),
            tail_limit: limit - limit / 2,
            bytes: 0,
            error: None,
            finished: false,
        }
    }

    fn write(&mut self, data: &[u8]) {
        if self.finished {
            return;
        }
        self.bytes += data.len() as u64;
        let (head, rest) = data.split_at(data.len().min(self.head_left));
        self.head_left -= head.len();
        // A full disk must not stop the app. The error is reported at the end.
        if let Err(e) = self.file.write_all(head) {
            self.error.get_or_insert(e);
        }
        self.tail.extend(rest);
        let excess = self.tail.len().saturating_sub(self.tail_limit);
        self.tail.drain(..excess);
    }

    /// Writes the tail. Returns the bytes seen and the bytes left out.
    fn finish(&mut self) -> io::Result<(u64, u64)> {
        self.finished = true;
        if let Some(error) = self.error.take() {
            return Err(error);
        }
        let head = self.file.metadata()?.len();
        let dropped = self.bytes - head - self.tail.len() as u64;
        if dropped > 0 {
            let note = format!("\n[rampe: {dropped} bytes of output left out here]\n");
            self.file.write_all(note.as_bytes())?;
        }
        self.file.write_all(self.tail.make_contiguous())?;
        self.file.sync_all()?;
        Ok((self.bytes, dropped))
    }
}

/// A run that is left out of a listing, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UnreadableRun {
    pub run: Id,
    pub reason: String,
}

/// All runs of a store, newest first.
#[derive(Clone, Debug, Default)]
pub struct RunListing {
    pub runs: Vec<RunRecord>,
    pub unreadable: Vec<UnreadableRun>,
}

impl Store {
    pub(crate) fn runs_dir(&self) -> PathBuf {
        self.root().join("runs")
    }

    /// Where a run keeps `output.log` and the app's `files`.
    pub fn run_dir(&self, run: &Id) -> PathBuf {
        self.runs_dir().join(run.as_str())
    }

    /// Replaces the record of a run that is here.
    pub(crate) fn write_run(&self, lock: &StoreLock, record: &RunRecord) -> Result<()> {
        let path = self.run_dir(&record.run).join("run.json");
        self.replace(lock, &path, &json(record)?)
    }

    fn run_ids(&self) -> Result<Vec<Id>> {
        let names = files::names(&self.runs_dir())?;
        Ok(names.iter().filter_map(|name| name.parse().ok()).collect())
    }

    /// Whether this is a report from another computer. A run of this one has a lock file from its
    /// first moment on, a report never has one. That is known without reading a record, of which
    /// there can be many and large ones.
    fn is_received(&self, run: &Id) -> bool {
        !self.run_dir(run).join("lock").exists()
    }

    pub(crate) fn received_runs(&self) -> Result<Vec<Id>> {
        let mut runs = self.run_ids()?;
        runs.retain(|run| self.is_received(run));
        Ok(runs)
    }

    /// All runs, newest first. One that can't be read doesn't hide the others.
    pub fn list_runs(&self) -> Result<RunListing> {
        let mut listing = RunListing::default();
        for run in self.run_ids()? {
            match self.read_run(&run) {
                Ok(record) => listing.runs.push(record),
                // Pushed out by a newer report since the names were read.
                Err(_) if !self.run_dir(&run).exists() => {}
                Err(e) => {
                    let reason = e.message;
                    listing.unreadable.push(UnreadableRun { run, reason });
                }
            }
        }
        let newest_first =
            |a: &RunRecord, b: &RunRecord| (b.started, &b.run).cmp(&(a.started, &a.run));
        listing.runs.sort_by(newest_first);
        Ok(listing)
    }

    /// All runs that can be read, newest first.
    pub fn runs(&self) -> Result<Vec<RunRecord>> {
        Ok(self.list_runs()?.runs)
    }

    /// Finds a run by its id or the start of it. A whole id always means that run: the ids of
    /// reports are chosen on other computers, and one of them could start with another.
    pub fn run(&self, text: &str) -> Result<RunRecord> {
        if let Ok(id) = text.parse()
            && self.run_dir(&id).is_dir()
        {
            return self.read_run(&id);
        }
        let mut found = files::names(&self.runs_dir())?;
        found.retain(|name| name.starts_with(text) && !text.is_empty());
        match found.as_slice() {
            [one] => self.read_run(&one.parse()?),
            [] => Err(Error::not_found(format!(
                "no run matches `{text}`, see `rampe runs list`"
            ))),
            many => Err(Error::invalid(format!(
                "`{text}` matches {} runs, type more of the id",
                many.len()
            ))),
        }
    }

    /// Changes what a person says about a run, once it has ended. Until then the launcher that
    /// started it would overwrite the change. The record says whether the note has to go to a
    /// build server, [`send_waiting_run`](Store::send_waiting_run) sends it.
    pub fn set_note(&self, run: &Id, note: &str) -> Result<RunRecord> {
        let note = note.trim_end();
        check_text("the note", note, NOTE_LIMIT)?;
        let lock = self.lock()?;
        if !self.run_dir(run).is_dir() {
            return Err(Error::not_found(format!("there is no run {run}")));
        }
        let mut record = self.read_run(run)?;
        if record.outcome == Outcome::Running {
            return Err(Error::busy(
                "it is still running, write the note when it has ended",
            ));
        }
        if record.received.is_some() {
            return Err(Error::invalid(
                "it happened on another computer, and the note is what somebody there wrote",
            ));
        }
        let note = (!note.is_empty()).then(|| note.to_owned());
        let changed = note != record.note;
        if changed {
            record.note = note;
            record.note_written = Some(files::now_after(record.note_written));
        }
        // Saving the same text again is a wish to try again.
        let failed = matches!(
            record.note_report,
            Sending::Failed { .. } | Sending::ServerTooOld { .. }
        );
        if changed || failed {
            let stays = record.report == Sending::Off || !self.wants_reports(&record);
            record.note_report = match stays {
                true => Sending::Off,
                false => Sending::Unsent,
            };
        }
        self.write_run(&lock, &record)?;
        Ok(record)
    }

    /// The last lines of what a run printed, also while it runs.
    pub fn log_end(&self, run: &Id, lines: usize) -> Result<String> {
        end_of_log(&self.run_dir(run).join("output.log"), lines)
    }

    pub(crate) fn read_run(&self, id: &Id) -> Result<RunRecord> {
        let dir = self.run_dir(id);
        let read = || -> Result<RunRecord> {
            let path = dir.join("run.json");
            let bytes = fs::read(&path).at(&path)?;
            let mut record: RunRecord = serde_json::from_slice(&bytes)
                .map_err(|e| Error::new(Kind::Io, format!("{}: {e}", path.display())))?;
            // An older Rampe that changed the note has dropped it.
            if record.repository.is_none() && record.received.is_none() {
                record.repository = origin_of(&dir)?;
            }
            Ok(record)
        };
        let mut record = read()?;
        if record.outcome == Outcome::Running && !files::is_locked(&dir.join("lock"))? {
            // It may have ended properly since the first look.
            record = read()?;
            if record.outcome == Outcome::Running {
                record.outcome = Outcome::Lost;
            }
        }
        record.complete_note();
        if record.is_unsettled() && !self.wants_reports(&record) {
            record.stay_here();
        }
        if record.received.is_some() {
            record.check_texts().map_err(|e| {
                Error::refused(format!(
                    "{e}. Delete `runs/{id}` in the store to get rid of it"
                ))
            })?;
        }
        Ok(record)
    }

    /// Whether a process of the run still exists. True for a while longer than its outcome says
    /// if the app left something running.
    pub(crate) fn is_live(&self, run: &Id) -> Result<bool> {
        files::is_locked(&self.run_dir(run).join("lock"))
    }

    /// The releases that have a run with a process. Reads only the records of those runs.
    pub(crate) fn live_releases(&self) -> Result<BTreeSet<ReleaseRef>> {
        let mut live = BTreeSet::new();
        for run in self.run_ids()? {
            if self.is_live(&run)? {
                live.insert(self.read_run(&run)?.release);
            }
        }
        Ok(live)
    }

    /// What was built here and has a process in it, a build or an app. `None` for one of which
    /// nobody can tell. The launcher may be gone, and the release and its source may have changed,
    /// so each run says itself which one it is.
    pub(crate) fn live_made(&self) -> Result<BTreeSet<Option<BlobId>>> {
        let mut live = BTreeSet::new();
        for run in self.run_ids()? {
            if self.is_live(&run)? {
                let path = self.run_dir(&run).join(MADE_HERE);
                match files::read_small(&path, 100) {
                    Err(_) if !path.exists() => {}
                    Err(_) => _ = live.insert(None),
                    Ok(id) => _ = live.insert(String::from_utf8_lossy(&id).trim().parse().ok()),
                }
            }
        }
        Ok(live)
    }

    /// Runs of releases from `now`, which was called `before`, get its new name. Those with another
    /// key are from another server that once had the old one, and keep it.
    pub(crate) fn rename_runs(&self, lock: &StoreLock, before: &Id, now: &Added) -> Result<()> {
        for run in self.run_ids()? {
            if self.is_received(&run) {
                continue;
            }
            // As it is written: `read_run` looks at the source, and that has no such name any more.
            let read = fs::read(self.run_dir(&run).join("run.json")).ok();
            let record = read.and_then(|bytes| serde_json::from_slice::<RunRecord>(&bytes).ok());
            let Some(mut record) = record.filter(|r| r.release.source == *before) else {
                continue;
            };
            if record.repository.is_none() {
                let Ok(origin) = origin_of(&self.run_dir(&run)) else {
                    continue;
                };
                record.repository = origin;
            }
            let is_its_key = |key: &String| now.keys().iter().any(|k| k.id() == *key);
            // A build server and a repository can have the same key.
            if record.key.as_ref().is_none_or(is_its_key)
                && record.repository.as_ref() == now.repository()
            {
                record.release.source = now.name().clone();
                self.write_run(lock, &record)?;
            }
        }
        Ok(())
    }

    /// Writes down what is known about lost runs and applies the limits to their files.
    pub(crate) fn settle_lost_runs(&self, lock: &StoreLock) -> Result<()> {
        for run in self.run_ids()? {
            if self.is_received(&run) {
                continue;
            }
            // One that can't be read is named where runs are listed.
            let Ok(mut run) = self.read_run(&run) else {
                continue;
            };
            let dir = self.run_dir(&run.run);
            if run.outcome == Outcome::Lost {
                run.output_bytes = files::size(&dir.join("output.log"));
                let run = finish(run, &dir, Outcome::Lost, None, &Limits::default())?;
                self.write_run(lock, &run)?;
            }
        }
        Ok(())
    }
}

/// The last lines of a log. Nothing if there is none.
pub fn end_of_log(path: &Path, lines: usize) -> Result<String> {
    /// As much as anybody reads in a window or a terminal.
    const BYTES: u64 = 64 * 1024;
    let mut file = match File::open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        other => other.at(path)?,
    };
    let start = file.metadata().at(path)?.len().saturating_sub(BYTES);
    file.seek(SeekFrom::Start(start)).at(path)?;
    let mut bytes = Vec::new();
    file.take(BYTES).read_to_end(&mut bytes).at(path)?;
    let text = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = text.lines().collect();
    Ok(all[all.len().saturating_sub(lines)..].join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(limit: usize, chunks: &[&str]) -> (String, u64, u64) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let mut log = Log::new(File::create(&path).unwrap(), limit);
        for chunk in chunks {
            log.write(chunk.as_bytes());
        }
        let (bytes, dropped) = log.finish().unwrap();
        (fs::read_to_string(path).unwrap(), bytes, dropped)
    }

    #[test]
    fn the_log_keeps_both_ends() {
        assert_eq!(log(10, &["01234", "56789"]), ("0123456789".into(), 10, 0));
        let (text, bytes, dropped) = log(10, &["0123456", "789abcdef"]);
        assert!(text.starts_with("01234\n[rampe: 6 bytes"), "{text}");
        assert!(text.ends_with("]\nbcdef"), "{text}");
        assert_eq!((bytes, dropped), (16, 6));
    }

    #[test]
    fn files_have_limits_and_links_are_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("secret");
        fs::create_dir(&secret).unwrap();
        fs::write(secret.join("key"), "secret").unwrap();
        let files = dir.path().join("files");
        fs::create_dir_all(files.join("sub")).unwrap();
        fs::write(files.join("a"), "12345").unwrap();
        fs::write(files.join("b"), "123456789").unwrap();
        fs::write(files.join("sub/c"), "12345").unwrap();
        std::os::unix::fs::symlink(&secret, files.join("link")).unwrap();
        let limits = Limits {
            file_bytes: 10,
            ..Limits::default()
        };
        let paths =
            |files: &[RunFile]| -> Vec<String> { files.iter().map(|f| f.path.clone()).collect() };
        let mut found = Found::default();
        found.collect(&files, "", &limits).unwrap();
        assert_eq!(paths(&found.kept), ["a", "sub/c"]);
        assert_eq!(paths(&found.dropped), ["b", "link"]);
        assert!(!files.join("b").exists());

        // The whole directory swapped for a link to somewhere else.
        fs::remove_dir_all(&files).unwrap();
        std::os::unix::fs::symlink(&secret, &files).unwrap();
        let mut found = Found::default();
        found.collect(&files, "", &limits).unwrap();
        assert!(found.kept.is_empty());
        assert_eq!(fs::read(secret.join("key")).unwrap(), b"secret");
    }

    #[test]
    fn names_that_tools_act_on_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("files");
        for made in [".git", "sub/.config/deep", "bare/objects"] {
            fs::create_dir_all(files.join(made)).unwrap();
        }
        let long = "x".repeat(200);
        let deep = format!("{long}/{long}/{long}");
        fs::create_dir_all(files.join(&deep)).unwrap();
        for (name, data) in [
            (".envrc", "1"),
            (".git/config", "123"),
            ("bare/HEAD", "1"),
            ("bare/config", "1"),
            ("head", "1"),
            ("line\nbreak", "1"),
            ("sub/.config/deep/a", "12345"),
            ("sub/HEADER.txt", "1"),
            ("sub/a.b", "1"),
            (&format!("{deep}/a"), "1"),
        ] {
            fs::write(files.join(name), data).unwrap();
        }
        let mut found = Found::default();
        found.collect(&files, "", &Limits::default()).unwrap();
        let kept: Vec<_> = found.kept.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(kept, ["bare/config", "sub/HEADER.txt", "sub/a.b"]);
        let dropped: Vec<_> = found
            .dropped
            .iter()
            .map(|f| (f.path.as_str(), f.bytes))
            .collect();
        let expected = [
            (".envrc", 1),
            (".git", 3),
            ("bare/HEAD", 1),
            ("head", 1),
            ("line\u{fffd}break", 1),
            ("sub/.config", 5),
        ];
        assert_eq!(dropped[..6], expected);
        // Cut, so that a report can carry it.
        assert_eq!(dropped[6].0.chars().count(), 512);
        assert_eq!(dropped.len(), 7);
        assert_eq!(files::names(&files).unwrap(), ["bare", "sub", &long]);
        assert_eq!(
            files::names(&files.join("sub")).unwrap(),
            ["HEADER.txt", "a.b"]
        );
    }
}
