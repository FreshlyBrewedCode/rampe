//! Reports: what a run left, on its way back to the build server that its release came from.
//!
//! On the wire a report is one line of JSON, the run record and the length of the log, then the
//! log and the files one after another. Every length is known from the first line, so nothing has
//! to be unpacked and the receiver knows all names and sizes before it writes anything.
//!
//! The report goes once, when the run has ended. The note follows it as often as it changes.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::cleanup::Policy;
use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::model::{Id, RelativePath, check_text, shortened};
use crate::run::{Limits, MadeHere, NOTE_LIMIT, Outcome, RunFile, RunRecord, check_args};
use crate::server::{BuildServer, NoteRequest};
use crate::store::{ReleaseRef, Store};

/// The first line: a record that names a thousand files with long paths.
const HEAD_LIMIT: u64 = 4 * 1024 * 1024;

/// A full log and the line that says what was left out of it.
const LOG_LIMIT: u64 = 8 * 1024 * 1024 + 1024;

/// Characters in the path of a file.
const PATH_LIMIT: usize = 512;

/// Characters in the reason why an app never started.
const ERROR_LIMIT: usize = 4096;

/// How often a waiting command looks for new reports.
const LOOK: Duration = Duration::from_millis(300);

/// How often one attempt sends what was written while it was sending.
const ROUNDS: usize = 5;

/// How far the clock of the computer that a note is from may be ahead of the one here.
const AHEAD: Duration = Duration::from_secs(5 * 60);

/// Whether the report of a run, or its note, went back to where its release came from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Sending {
    /// It stays here: the release is not from a build server, or somebody said so.
    #[default]
    Off,
    Unsent,
    Sent {
        at: Timestamp,
    },
    Failed {
        at: Timestamp,
        reason: String,
        /// The next run or sync tries again by itself. Otherwise the server doesn't want it.
        retry: bool,
    },
    /// Only of a note: the build server is from before notes could follow. That ends when it is
    /// updated, so each sync and each new window tries again, and nothing else does by itself.
    ServerTooOld {
        at: Timestamp,
        reason: String,
    },
}

/// What to send, from what goes by itself all the time to what somebody asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Effort {
    /// What [is waiting](RunRecord::is_waiting).
    Waiting,
    /// Also notes that the server was too old for the last time.
    TooOldToo,
    /// Also what was not going to be sent. If the server has the report, only the note.
    Asked,
}

/// What came of sending something about a run.
#[derive(Clone, Debug)]
pub struct Attempt {
    pub run: RunRecord,
    /// Whether it makes sense to go on with the next run. A server that can't be reached is away
    /// for all of them.
    pub reached: bool,
}

/// When a note was written, as far as that can be believed when it arrives. A time that is too far
/// ahead counts as now. Otherwise one wrong clock would decide for ever which note is the latest.
fn believable(written: Option<Timestamp>, now: Timestamp) -> Option<Timestamp> {
    let latest = now.checked_add(AHEAD).unwrap_or(now);
    written.map(|written| if written > latest { now } else { written })
}

fn is_away(e: &Error) -> bool {
    e.kind == Kind::Unreachable && !e.answered
}

impl Sending {
    /// Whether it still has to go, and will by itself.
    pub fn is_waiting(&self) -> bool {
        matches!(self, Sending::Unsent | Sending::Failed { retry: true, .. })
    }

    fn is_too_old(&self) -> bool {
        matches!(self, Sending::ServerTooOld { .. })
    }

    /// When the last attempt was, if it failed.
    fn failed_at(&self) -> Option<Timestamp> {
        match self {
            Sending::Failed { at, .. } | Sending::ServerTooOld { at, .. } => Some(*at),
            _ => None,
        }
    }

    fn failed(reason: String, retry: bool) -> Self {
        let at = files::now();
        Sending::Failed { at, reason, retry }
    }
}

/// On the build server: this run happened on another computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Received {
    pub at: Timestamp,
    /// Who sent it. Absent if the server doesn't ask for logins.
    pub login: Option<String>,
    /// When the note last changed here, also by being removed. Absent if there never was one.
    #[serde(default)]
    pub note: Option<NoteReceived>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteReceived {
    pub at: Timestamp,
    pub login: Option<String>,
}

/// A report that arrived.
#[derive(Clone, Debug)]
pub struct Kept {
    pub run: RunRecord,
    /// Not if it was here already.
    pub new: bool,
    /// Older reports that had to go for it.
    pub pushed_out: Vec<Id>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    log: u64,
    run: RunRecord,
}

/// What came of sending a note.
enum NoteAnswer {
    Taken,
    /// The server doesn't have the report any more.
    NoReport,
    /// `away` if the server can't be reached.
    Failed {
        away: bool,
    },
}

/// A report ready to be read into a request.
pub(crate) struct Outgoing {
    pub length: u64,
    pub release: ReleaseRef,
    pub run: Id,
    head: io::Cursor<Vec<u8>>,
    /// Opened one after another, there may be many.
    files: std::vec::IntoIter<(PathBuf, u64)>,
    current: Option<io::Take<File>>,
}

impl Read for Outgoing {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.head.read(buffer)?;
        if read > 0 || buffer.is_empty() {
            return Ok(read);
        }
        loop {
            if let Some(file) = &mut self.current {
                match file.read(buffer)? {
                    0 if file.limit() > 0 => {
                        return Err(io::Error::other("a file of the run became shorter"));
                    }
                    0 => self.current = None,
                    read => return Ok(read),
                }
            }
            let Some((path, bytes)) = self.files.next() else {
                return Ok(0);
            };
            self.current = Some(File::open(path)?.take(bytes));
        }
    }
}

/// Reads exactly `length` bytes into a new file.
fn write_part(from: &mut impl Read, path: &Path, length: u64) -> Result<()> {
    let bad = |e| Error::invalid(format!("the report has an unusable file: {e}"));
    let mut file = File::create_new(path).map_err(bad)?;
    let copied = io::copy(&mut from.take(length), &mut file)
        .map_err(|e| Error::new(Kind::Io, format!("the report broke off: {e}")))?;
    if copied != length {
        return Err(Error::invalid("the report ends too early"));
    }
    file.sync_all().at(path)
}

/// Whether a file with this path may be in a report. Files of a report lie on another computer, in
/// the way of tools that people and agents use there, and some names make a tool do something by
/// itself. git runs programs that a `.git/config` names, and takes any directory with a `HEAD` for
/// a repository too. Shells, editors and direnv read files that start with a dot.
pub(crate) fn check_file_path(path: &str) -> Result<()> {
    path.parse::<RelativePath>()?;
    check_text("a file's path", path, PATH_LIMIT)?;
    let acts = |part: &str| part.starts_with('.') || part.eq_ignore_ascii_case("HEAD");
    if path.split('/').any(acts) {
        return Err(Error::invalid(format!(
            "`{path}` can't be in a report: tools such as git act on names that start with a dot, and on `HEAD`"
        )));
    }
    Ok(())
}

/// The path of a file that isn't kept, as text that a report can carry.
pub(crate) fn dropped_path(path: &str) -> String {
    let line = path.replace(['\n', '\t'], "\u{fffd}");
    shortened(&line, PATH_LIMIT)
}

impl RunRecord {
    /// Whether something of it still has to go to the build server, and will by itself.
    pub fn is_waiting(&self) -> bool {
        self.outcome != Outcome::Running
            && self.received.is_none()
            && (self.report.is_waiting() || self.is_sent() && self.note_report.is_waiting())
    }

    /// Why nothing about it can go anywhere, also if somebody asks for that: because of where its
    /// release is from, or because it was a build that went well.
    pub fn why_it_stays(&self) -> Option<String> {
        if self.made_here == Some(MadeHere::Build)
            && self.outcome.is_success()
            && self.received.is_none()
        {
            return Some(
                "it was a build on this computer, and that went well. There, it would pass for somebody who tried the app".to_owned(),
            );
        }
        let repository = self.repository.as_ref()?;
        Some(format!(
            "its release is from GitHub ({repository}), where nobody takes reports. So it stays on this computer"
        ))
    }

    fn is_sent(&self) -> bool {
        matches!(self.report, Sending::Sent { .. })
    }

    /// Whether it says that something will be sent by itself.
    pub(crate) fn is_unsettled(&self) -> bool {
        self.received.is_none()
            && [&self.report, &self.note_report]
                .iter()
                .any(|sending| sending.is_waiting() || sending.is_too_old())
    }

    /// Nothing that waits will be sent, because the source is gone or gets no reports.
    pub(crate) fn stay_here(&mut self) {
        for sending in [&mut self.report, &mut self.note_report] {
            if sending.is_waiting() || sending.is_too_old() {
                *sending = Sending::Off;
            }
        }
    }

    /// Whether `effort` has something to send without being asked for this run.
    fn is_due(&self, effort: Effort) -> bool {
        let again = effort >= Effort::TooOldToo && self.is_sent() && self.note_report.is_too_old();
        self.is_waiting() || again
    }

    /// Whether there is or was a note that somebody may want to hear of.
    fn has_had_note(&self) -> bool {
        self.note.is_some() || self.note_written.is_some()
    }

    /// Fills in what a record from before notes could follow doesn't say.
    pub(crate) fn complete_note(&mut self) {
        if self.note.is_none() {
            return;
        }
        if let Some(received) = &mut self.received {
            received.note.get_or_insert_with(|| NoteReceived {
                at: received.at,
                login: received.login.clone(),
            });
        } else if self.note_written.is_none()
            && self.note_report == Sending::Off
            && self.report != Sending::Off
        {
            // It may have been written after the report had gone.
            self.note_report = Sending::Unsent;
        }
    }

    /// The limits for what another computer wrote. They hold when a report arrives and each time
    /// it is read, so that a bad one can't spoil the reading of the others.
    pub(crate) fn check_texts(&self) -> Result<()> {
        if let Some(note) = &self.note {
            check_text("the note", note, NOTE_LIMIT)?;
        }
        check_args(&self.args)?;
        if let Outcome::Failed { error } = &self.outcome {
            check_text("the error", error, ERROR_LIMIT)?;
        }
        let digit = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
        let is_key = |key: &String| key.len() == 32 && key.bytes().all(digit);
        if !self.key.as_ref().is_none_or(is_key) {
            return Err(Error::invalid("the key of the report is no fingerprint"));
        }
        let most = Limits::default().files;
        if self.files.len() > most || self.files_dropped.len() > most {
            let message = format!("the report is larger than allowed, it names over {most} files");
            return Err(Error::invalid(message));
        }
        for file in self.files.iter().chain(&self.files_dropped) {
            file.path.parse::<RelativePath>()?;
            check_text("a file's path", &file.path, PATH_LIMIT)?;
        }
        Ok(())
    }
}

impl Head {
    /// Everything that can be wrong with a report before its files are read.
    fn check(&self, run: &Id, body: u64) -> Result<()> {
        let record = &self.run;
        let bad = |what: &str| Err(Error::invalid(format!("the report {what}")));
        if record.run != *run {
            return bad("is about another run than the request");
        }
        if record.outcome == Outcome::Running {
            return bad("is about a run that hasn't ended");
        }
        record.check_texts()?;
        let limits = Limits::default();
        if self.log > LOG_LIMIT {
            return bad("is larger than allowed");
        }
        let mut paths = BTreeSet::new();
        let mut bytes = 0u64;
        for file in &record.files {
            check_file_path(&file.path)?;
            // As a path, because `a/b` and `a//b` are the same file.
            if !paths.insert(Path::new(&file.path)) {
                return bad("has two files with one path");
            }
            bytes = bytes.saturating_add(file.bytes);
        }
        if bytes > limits.file_bytes {
            return bad("is larger than allowed");
        }
        if self.log + bytes != body {
            return bad("doesn't have the length that it states");
        }
        Ok(())
    }
}

impl Store {
    /// The largest report that is worth reading.
    pub const REPORT_LIMIT: u64 = HEAD_LIMIT + LOG_LIMIT + 256 * 1024 * 1024;

    pub(crate) fn report(&self, record: &RunRecord) -> Result<Outgoing> {
        let dir = self.run_dir(&record.run);
        let root = fs::canonicalize(&dir).at(&dir)?;
        let mut run = record.clone();
        run.report = Sending::Off;
        run.note_report = Sending::Off;
        // The server's own name for what it published. What this computer calls it stays here.
        run.release.source = Store::LOCAL.parse()?;
        let mut parts = Vec::new();
        // An app that never started has none.
        let log = files::size(&root.join("output.log"));
        if log > 0 {
            parts.push((root.join("output.log"), log));
        }
        run.files.clear();
        if let Outcome::Failed { error } = &mut run.outcome {
            *error = shortened(error, ERROR_LIMIT);
        }
        for RunFile { path, bytes } in &record.files {
            let file = root.join("files").join(path);
            // Looked at again: something that the app left running may have put a link there.
            let same = check_file_path(path).is_ok()
                && fs::canonicalize(&file).is_ok_and(|real| real == file && real.is_file());
            let list = match same {
                true => &mut run.files,
                false => &mut run.files_dropped,
            };
            let bytes = if same { files::size(&file) } else { *bytes };
            list.push(RunFile {
                path: path.clone(),
                bytes,
            });
            if same {
                parts.push((file, bytes));
            }
        }
        run.files_dropped.truncate(Limits::default().files);
        for file in &mut run.files_dropped {
            file.path = dropped_path(&file.path);
        }
        let release = record.release.clone();
        let mut head = serde_json::to_vec(&Head { log, run })
            .map_err(|e| Error::invalid(format!("can't write the report: {e}")))?;
        head.push(b'\n');
        Ok(Outgoing {
            length: head.len() as u64 + parts.iter().map(|(_, bytes)| bytes).sum::<u64>(),
            release,
            run: record.run.clone(),
            head: io::Cursor::new(head),
            files: parts.into_iter(),
            current: None,
        })
    }

    /// Whether the report of this run is here already. Fails if the id belongs to a run of this
    /// computer or of another release.
    pub fn has_report(&self, release: &ReleaseRef, run: &Id) -> Result<bool> {
        if !self.run_dir(run).exists() {
            return Ok(false);
        }
        let known = self.read_run(run)?;
        match known.received.is_some() && known.release == *release {
            true => Ok(true),
            false => Err(Error::refused(format!("there is another run {run}"))),
        }
    }

    /// Which reports have to go so that one of `length` bytes fits into the policy: the oldest,
    /// but none of a pinned release. Fails if that isn't enough.
    fn room_for_report(&self, length: u64) -> Result<Vec<Id>> {
        let policy = Policy::read(self)?;
        let mut reports = Vec::new();
        for run in self.received_runs()? {
            let bytes = files::size(&self.run_dir(&run));
            reports.push((run, bytes));
        }
        let mut count = reports.len() + 1;
        let mut total = length + reports.iter().map(|(_, bytes)| bytes).sum::<u64>();
        let fits = |count: usize, total: u64| {
            count <= policy.max_reports && total <= policy.max_report_bytes()
        };
        if fits(count, total) {
            return Ok(Vec::new());
        }
        let mut old = Vec::new();
        for (run, bytes) in reports {
            // One that can't be read is of no use to anybody and goes first.
            let record = self.read_run(&run).ok();
            if !record.as_ref().is_some_and(|r| self.is_pinned(&r.release)) {
                old.push((record.map(|r| r.arrival()), run, bytes));
            }
        }
        old.sort();
        let mut gone = Vec::new();
        for (_, run, bytes) in old {
            if fits(count, total) {
                break;
            }
            count -= 1;
            total -= bytes;
            gone.push(run);
        }
        match fits(count, total) {
            true => Ok(gone),
            false => Err(Error::refused(
                "there is no room for this report, see `max_reports` and `max_reports_mb` in policy.toml",
            )),
        }
    }

    /// Keeps a report from another computer, `length` bytes of `body`, as a run of `release`.
    /// Nothing of it is ever run or unpacked. Receiving it again changes nothing.
    pub fn receive_report(
        &self,
        release: &ReleaseRef,
        run: &Id,
        login: Option<String>,
        length: u64,
        body: impl Read,
    ) -> Result<Kept> {
        self.existing_dir(release)?;
        let known = || -> Result<Kept> {
            let run = self.read_run(run)?;
            Ok(Kept {
                run,
                new: false,
                pushed_out: Vec::new(),
            })
        };
        if self.has_report(release, run)? {
            return known();
        }
        // Before anything of it is read.
        self.room_for_report(length)?;
        let mut body = BufReader::new(body.take(length));
        let mut head = Vec::new();
        (&mut body)
            .take(HEAD_LIMIT)
            .read_until(b'\n', &mut head)
            .map_err(|e| Error::new(Kind::Io, format!("the report broke off: {e}")))?;
        let rest = length.saturating_sub(head.len() as u64);
        let head: Head = serde_json::from_slice(&head).map_err(|e| {
            Error::invalid(format!(
                "the report can't be read: {}",
                shortened(&e.to_string(), 200)
            ))
        })?;
        head.check(run, rest)?;

        let workspace = self.workspace(&self.lock()?)?;
        let new = workspace.path("run");
        let files_dir = new.join("files");
        fs::create_dir_all(&files_dir).at(&files_dir)?;
        write_part(&mut body, &new.join("output.log"), head.log)?;
        for file in &head.run.files {
            let path = files_dir.join(&file.path);
            let parent = path.parent().unwrap_or(&files_dir);
            fs::create_dir_all(parent)
                .map_err(|e| Error::invalid(format!("the report has an unusable path: {e}")))?;
            write_part(&mut body, &path, file.bytes)?;
        }
        let mut record = head.run;
        record.note_written = believable(record.note_written, files::now());
        record.release = release.clone();
        record.report = Sending::Off;
        record.note_report = Sending::Off;
        // It is one of a release that was published here, whatever the sender says.
        record.repository = None;
        record.received = Some(Received {
            at: files::now(),
            login,
            note: None,
        });
        record.complete_note();
        files::write_synced(&new.join("run.json"), &crate::run::json(&record)?)?;

        // Looks at many files, so not while everybody else waits for the lock. Two reports that
        // arrive at the same time may go over the limit together. The next one makes up for it.
        let pushed_out = self.room_for_report(length)?;
        let _lock = self.lock()?;
        // The same report may have come twice at once, and the release may be gone by now.
        self.existing_dir(release)?;
        if self.has_report(release, run)? {
            return known();
        }
        let dir = self.run_dir(run);
        fs::rename(&new, &dir).at(&dir)?;
        files::sync_dir(&self.runs_dir())?;
        for run in &pushed_out {
            workspace.discard(&self.run_dir(run))?;
        }
        Ok(Kept {
            run: record,
            new: true,
            pushed_out,
        })
    }

    fn settle(&self) -> Result<()> {
        self.settle_lost_runs(&self.lock()?)
    }

    /// The report that a note is for, with that note. `None` if it has exactly that already.
    fn with_note(
        &self,
        release: &ReleaseRef,
        run: &Id,
        login: Option<String>,
        request: &NoteRequest,
    ) -> Result<Option<RunRecord>> {
        if !self.has_report(release, run)? {
            return Err(Error::not_found(format!("there is no report of run {run}")));
        }
        let note = request.note.trim_end();
        check_text("the note", note, NOTE_LIMIT)?;
        let note = (!note.is_empty()).then(|| note.to_owned());
        let mut record = self.read_run(run)?;
        let now = files::now();
        // A time that this clock says is far ahead orders nothing. It is from before the clock
        // was corrected.
        let known = record.note_written;
        let known = known.filter(|_| believable(known, now) == known);
        let written = believable(request.written, now);
        if written < known {
            let message = format!("there is a later note about run {run} already");
            return Err(Error::refused(message));
        }
        let same = record.note == note;
        if same && request.written == record.note_written {
            return Ok(None);
        }
        if !same && let Some(received) = &mut record.received {
            let before = received.note.as_ref().map(|note| note.at);
            let at = files::now_after(before);
            received.note = Some(NoteReceived { at, login });
        }
        record.note = note;
        record.note_written = written;
        Ok(Some(record))
    }

    /// Whether [`receive_note`](Store::receive_note) would change nothing. Fails for the same
    /// reasons.
    pub fn has_note(&self, release: &ReleaseRef, run: &Id, note: &NoteRequest) -> Result<bool> {
        Ok(self.with_note(release, run, None, note)?.is_none())
    }

    /// Changes the note of a report from another computer, and nothing else of it. The release may
    /// be gone, as long as the report is here.
    pub fn receive_note(
        &self,
        release: &ReleaseRef,
        run: &Id,
        login: Option<String>,
        note: &NoteRequest,
    ) -> Result<()> {
        let lock = self.lock()?;
        match self.with_note(release, run, login, note)? {
            Some(record) => self.write_run(&lock, &record),
            None => Ok(()),
        }
    }

    /// Changes the record of a run that has ended.
    fn update_run(&self, run: &Id, change: impl FnOnce(&mut RunRecord)) -> Result<RunRecord> {
        let lock = self.lock()?;
        let mut record = self.read_run(run)?;
        change(&mut record);
        self.write_run(&lock, &record)?;
        Ok(record)
    }

    /// Whether something about this run may go to its build server without somebody asking for it.
    pub fn wants_reports(&self, run: &RunRecord) -> bool {
        if run.repository.is_some() {
            return false;
        }
        match self.source(&run.release.source) {
            Ok(linked) => linked.reports,
            // One that can't be read is for the attempt to complain about.
            Err(e) => e.kind != Kind::NotFound,
        }
    }

    /// The server that a run's release came from.
    fn server_of(&self, run: &RunRecord) -> Result<BuildServer> {
        let linked = self.source(&run.release.source)?;
        // Another server may have got the name since.
        if !linked.keys.iter().any(|key| Some(key.id()) == run.key) {
            return Err(Error::refused(format!(
                "`{}` is not the server any more that the release came from",
                linked.name
            )));
        }
        Ok(linked.server())
    }

    /// Sends the report of one run to the build server of its release, also if it was not going to
    /// be sent. If the server has the report, sends only the note. The returned record says whether
    /// that worked.
    pub fn send_report(&self, run: &Id) -> Result<RunRecord> {
        Ok(self.send_run(run, Effort::Asked)?.run)
    }

    /// The same for what [is waiting](RunRecord::is_waiting) of one run, and nothing else.
    pub fn send_waiting_run(&self, run: &Id) -> Result<RunRecord> {
        Ok(self.send_run(run, Effort::Waiting)?.run)
    }

    pub fn send_run(&self, run: &Id, effort: Effort) -> Result<Attempt> {
        self.settle()?;
        let mut record = self.read_run(run)?;
        if record.outcome == Outcome::Running {
            return Err(Error::busy(format!("{run} is still running")));
        }
        if record.received.is_some() || record.release.source.as_str() == Store::LOCAL {
            return Err(Error::invalid(format!(
                "{run} is a run of a release that was published here, so there is nowhere to send it"
            )));
        }
        if let Some(why) = record.why_it_stays() {
            return Err(Error::invalid(format!("{run} can't be sent: {why}")));
        }
        let source = &record.release.source;
        if !self.has_source(source)? && self.has_repository(source)? {
            return Err(Error::invalid(format!(
                "{run} can't be sent: `{source}` is a repository on GitHub, where nobody takes reports"
            )));
        }
        let asked = effort == Effort::Asked;
        let mut whole = asked && !(record.is_sent() && record.has_had_note());
        let mut note = !whole && (asked || record.is_due(effort) && !record.is_waiting());
        let mut reached = true;
        // The note may change while something is on its way.
        for _ in 0..ROUNDS {
            if whole || record.report.is_waiting() {
                (record, reached) = self.send_whole(&record)?;
                (whole, note) = (false, false);
            } else if note || record.is_sent() && record.note_report.is_waiting() {
                let answer;
                (record, answer) = self.send_note(&record)?;
                note = false;
                match answer {
                    NoteAnswer::Taken => {}
                    NoteAnswer::NoReport if asked => whole = true,
                    NoteAnswer::NoReport => break,
                    NoteAnswer::Failed { away } => {
                        reached = !away;
                        break;
                    }
                }
            } else {
                break;
            }
            if record.report.is_waiting() {
                break;
            }
        }
        let run = record;
        Ok(Attempt { run, reached })
    }

    /// Also returns whether the server could be reached.
    fn send_whole(&self, sent: &RunRecord) -> Result<(RunRecord, bool)> {
        let answer = self
            .server_of(sent)
            .and_then(|server| server.send(self.report(sent)?));
        let new = match answer {
            Ok(new) => new,
            // Sent stays sent, so the record can't tell.
            Err(e) if sent.is_sent() => return Err(e),
            Err(e) => {
                let retry = self.tries_again(sent, &e);
                let reached = !is_away(&e);
                let reason = match e.kind {
                    Kind::NotFound => "the release or the source is gone".to_owned(),
                    _ => e.message,
                };
                let tried = self.update_run(&sent.run, |run| {
                    // Another process may have been faster.
                    if !run.is_sent() {
                        run.report = Sending::failed(reason, retry);
                    }
                });
                return Ok((tried?, reached));
            }
        };
        let record = self.update_run(&sent.run, |run| {
            let at = files::now();
            if !run.is_sent() {
                run.report = Sending::Sent { at };
            }
            if !run.has_had_note() {
                return;
            }
            // The server keeps the first report. An attempt that seemed to fail may have brought
            // it, with the note of that time.
            run.note_report = match new != Some(false) && run.note == sent.note {
                true => Sending::Sent { at },
                false => Sending::Unsent,
            };
        })?;
        Ok((record, true))
    }

    /// Whether what failed goes again by itself.
    fn tries_again(&self, run: &RunRecord, e: &Error) -> bool {
        matches!(e.kind, Kind::Unreachable | Kind::Io) && self.wants_reports(run)
    }

    fn send_note(&self, sent: &RunRecord) -> Result<(RunRecord, NoteAnswer)> {
        let ReleaseRef { app, release, .. } = &sent.release;
        let request = NoteRequest {
            note: sent.note.clone().unwrap_or_default(),
            written: sent.note_written,
        };
        let server = self.server_of(sent);
        let known = server.is_ok();
        let answer = server.and_then(|s| s.send_note(app, release, &sent.run, &request));
        let outcome = match &answer {
            Ok(()) => NoteAnswer::Taken,
            Err(e) if known && e.kind == Kind::NotFound => NoteAnswer::NoReport,
            Err(e) => NoteAnswer::Failed { away: is_away(e) },
        };
        let state = match answer {
            Ok(()) => Sending::Sent { at: files::now() },
            Err(e) if e.kind == Kind::Unavailable && self.wants_reports(sent) => {
                Sending::ServerTooOld {
                    at: files::now(),
                    reason: e.message,
                }
            }
            Err(e) => {
                let retry = self.tries_again(sent, &e);
                let reason = match e.kind {
                    Kind::NotFound if known => {
                        "the report is not there any more. Sending it again brings both".to_owned()
                    }
                    Kind::NotFound => "the source is gone".to_owned(),
                    _ => e.message,
                };
                Sending::failed(reason, retry)
            }
        };
        let record = self.update_run(&sent.run, |run| {
            // Otherwise this says nothing about the note as it is now.
            if run.note_written == sent.note_written {
                run.note_report = state;
            }
        })?;
        Ok((record, outcome))
    }

    /// The runs of a source that have something to send without being asked. What failed the last
    /// time comes last, so that it never keeps the others from going. Otherwise the newest is first.
    pub fn runs_to_send(&self, source: &Id, effort: Effort) -> Result<Vec<RunRecord>> {
        self.settle()?;
        let mut runs = self.runs()?;
        runs.retain(|run| run.release.source == *source && run.is_due(effort));
        runs.sort_by_key(|run| run.report.failed_at().max(run.note_report.failed_at()));
        Ok(runs)
    }

    /// Sends what is waiting for a source. One that the server fails with doesn't stop the others,
    /// but one that finds nobody there does.
    pub fn send_waiting(&self, source: &Id) -> Result<Vec<RunRecord>> {
        self.send_all(source, Effort::Waiting)
    }

    /// The same with as much `effort` as somebody wants.
    pub fn send_all(&self, source: &Id, effort: Effort) -> Result<Vec<RunRecord>> {
        let mut tried = Vec::new();
        for run in self.runs_to_send(source, effort)? {
            let attempt = self.send_run(&run.run, effort)?;
            tried.push(attempt.run);
            if !attempt.reached {
                break;
            }
        }
        Ok(tried)
    }

    /// Waits until a report from another computer has a note. With `since`, until its note has
    /// changed after that time, also by being removed.
    pub fn wait_for_note(
        &self,
        run: &Id,
        since: Option<Timestamp>,
        timeout: Option<Duration>,
    ) -> Result<RunRecord> {
        let start = Instant::now();
        loop {
            let record = self.read_run(run)?;
            let Some(received) = &record.received else {
                return Err(Error::invalid(format!(
                    "{run} happened on this computer. Only a report from another one gets a note over the network"
                )));
            };
            let at = received.note.as_ref().map(|note| note.at);
            let met = match since {
                None => record.note.is_some(),
                Some(since) => at.is_some_and(|at| at > since),
            };
            if met {
                return Ok(record);
            }
            if timeout.is_some_and(|timeout| start.elapsed() >= timeout) {
                return Err(Error::new(Kind::Timeout, "no note arrived in time"));
            }
            std::thread::sleep(LOOK);
        }
    }

    /// Waits for a report from another computer.
    pub fn wait_for_report(&self, wanted: &Wanted, timeout: Option<Duration>) -> Result<RunRecord> {
        let start = Instant::now();
        let reports = || -> Result<Vec<RunRecord>> {
            let mut reports = self.runs()?;
            reports.retain(|r| wanted.is_met_by(r));
            reports.sort_by_key(RunRecord::arrival);
            Ok(reports)
        };
        // Those that nobody can be waiting for.
        let old: BTreeSet<Id> = match wanted.release.is_some() || wanted.after.is_some() {
            true => BTreeSet::new(),
            false => reports()?.into_iter().map(|r| r.run).collect(),
        };
        loop {
            if let Some(new) = reports()?.into_iter().find(|r| !old.contains(&r.run)) {
                return Ok(new);
            }
            if timeout.is_some_and(|timeout| start.elapsed() >= timeout) {
                return Err(Error::new(Kind::Timeout, "no report arrived in time"));
            }
            std::thread::sleep(LOOK);
        }
    }
}

/// Which report somebody waits for. With a release or an earlier report given, one that is here
/// already counts too. Otherwise only one that arrives from now on.
#[derive(Clone, Debug, Default)]
pub struct Wanted {
    pub app: Option<Id>,
    pub release: Option<ReleaseRef>,
    /// Only what arrived later than this run.
    pub after: Option<RunRecord>,
}

impl Wanted {
    fn is_met_by(&self, run: &RunRecord) -> bool {
        run.received.is_some()
            && self.app.as_ref().is_none_or(|app| run.release.app == *app)
            && self.release.as_ref().is_none_or(|r| run.release == *r)
            && self
                .after
                .as_ref()
                .is_none_or(|after| run.arrival() > after.arrival())
    }
}

impl RunRecord {
    fn arrival(&self) -> (Timestamp, Id) {
        let at = self.received.as_ref().map_or(self.started, |r| r.at);
        (at, self.run.clone())
    }
}
