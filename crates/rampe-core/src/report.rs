//! Reports: what a run left, on its way back to the build server that its release came from.
//!
//! On the wire a report is one line of JSON, the run record and the length of the log, then the
//! log and the files one after another. Every length is known from the first line, so nothing has
//! to be unpacked and the receiver knows all names and sizes before it writes anything.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::model::{Id, RelativePath, check_text};
use crate::run::{Limits, Outcome, RunFile, RunRecord};
use crate::store::{ReleaseRef, Store};

/// The first line: a record that names a thousand files with long paths.
const HEAD_LIMIT: u64 = 4 * 1024 * 1024;

/// A full log and the line that says what was left out of it.
const LOG_LIMIT: u64 = 8 * 1024 * 1024 + 1024;

/// How often a waiting command looks for new reports.
const LOOK: Duration = Duration::from_millis(300);

/// Whether the report of a run went back to where its release came from.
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
}

impl Sending {
    /// Whether it still has to go, and will by itself.
    pub fn is_waiting(&self) -> bool {
        matches!(self, Sending::Unsent | Sending::Failed { retry: true, .. })
    }
}

/// On the build server: this run happened on another computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Received {
    pub at: Timestamp,
    /// Who sent it. Absent if the server doesn't ask for logins.
    pub login: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    log: u64,
    run: RunRecord,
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
        if let Some(note) = &record.note {
            check_text("the note", note, 64 * 1024)?;
        }
        let limits = Limits::default();
        if self.log > LOG_LIMIT || record.files.len() > limits.files {
            return bad("is larger than allowed");
        }
        let mut paths = BTreeSet::new();
        let mut bytes = 0u64;
        for file in &record.files {
            let path: RelativePath = file.path.parse()?;
            if !paths.insert(Path::new(path.as_str()).to_owned()) {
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
        // The server's own name for what it published. What this computer calls it stays here.
        run.release.source = Store::LOCAL.parse()?;
        let mut parts = Vec::new();
        // An app that never started has none.
        let log = files::size(&root.join("output.log"));
        if log > 0 {
            parts.push((root.join("output.log"), log));
        }
        run.files.clear();
        for RunFile { path, bytes } in &record.files {
            let file = root.join("files").join(path);
            // Looked at again: something that the app left running may have put a link there.
            let same = path.parse::<RelativePath>().is_ok()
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

    /// Keeps a report from another computer, `length` bytes of `body`, as a run of `release`.
    /// Nothing of it is ever run or unpacked. Receiving it again changes nothing.
    pub fn receive_report(
        &self,
        release: &ReleaseRef,
        run: &Id,
        login: Option<String>,
        length: u64,
        body: impl Read,
    ) -> Result<RunRecord> {
        self.existing_dir(release)?;
        if self.has_report(release, run)? {
            return self.read_run(run);
        }
        let mut body = BufReader::new(body.take(length));
        let mut head = Vec::new();
        (&mut body)
            .take(HEAD_LIMIT)
            .read_until(b'\n', &mut head)
            .map_err(|e| Error::new(Kind::Io, format!("the report broke off: {e}")))?;
        let rest = length.saturating_sub(head.len() as u64);
        let head: Head = serde_json::from_slice(&head)
            .map_err(|e| Error::invalid(format!("the report can't be read: {e}")))?;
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
        record.release = release.clone();
        record.report = Sending::Off;
        record.received = Some(Received {
            at: files::now(),
            login,
        });
        crate::run::write_record(&new, &record)?;

        let _lock = self.lock()?;
        // The same report may have come twice at once, and the release may be gone by now.
        self.existing_dir(release)?;
        if self.has_report(release, run)? {
            return self.read_run(run);
        }
        let dir = self.run_dir(run);
        fs::rename(&new, &dir).at(&dir)?;
        files::sync_dir(&self.runs_dir())?;
        Ok(record)
    }

    fn settle(&self) -> Result<()> {
        let _lock = self.lock()?;
        self.settle_lost_runs()
    }

    fn set_sending(&self, run: &Id, sending: Sending) -> Result<RunRecord> {
        let _lock = self.lock()?;
        let mut record = self.read_run(run)?;
        // Another process may have been faster, and sent stays sent.
        if !matches!(record.report, Sending::Sent { .. }) {
            record.report = sending;
            crate::run::write_record(&self.run_dir(run), &record)?;
        }
        Ok(record)
    }

    /// Sends the report of one run to the build server of its release, also if it was not going to
    /// be sent. The returned record says whether that worked.
    pub fn send_report(&self, run: &Id) -> Result<RunRecord> {
        self.settle()?;
        let record = self.read_run(run)?;
        if record.outcome == Outcome::Running {
            return Err(Error::busy(format!("{run} is still running")));
        }
        if record.received.is_some() || record.release.source.as_str() == Store::LOCAL {
            return Err(Error::invalid(format!(
                "{run} is a run of a release that was published here, so there is nowhere to send it"
            )));
        }
        let send = || {
            let linked = self.source(&record.release.source)?;
            // Another server may have got the name since.
            if !linked.keys.iter().any(|key| Some(key.id()) == record.key) {
                return Err(Error::refused(format!(
                    "`{}` is not the server any more that the release came from",
                    linked.name
                )));
            }
            linked.server().send(self.report(&record)?)
        };
        let sent = send();
        let at = files::now();
        self.set_sending(
            run,
            match sent {
                Ok(()) => Sending::Sent { at },
                Err(e) => Sending::Failed {
                    at,
                    retry: matches!(e.kind, Kind::Unreachable | Kind::Io),
                    reason: match e.kind {
                        Kind::NotFound => "the release or the source is gone".to_owned(),
                        _ => e.message,
                    },
                },
            },
        )
    }

    /// Sends what is waiting for a source, newest first. Stops at the first one that fails for a
    /// reason that will fail the others too.
    pub fn send_waiting(&self, source: &Id) -> Result<Vec<RunRecord>> {
        self.settle()?;
        let mut tried = Vec::new();
        for run in self.runs()? {
            let ended = run.outcome != Outcome::Running;
            if run.release.source != *source || !ended || !run.report.is_waiting() {
                continue;
            }
            let run = self.send_report(&run.run)?;
            let stop = matches!(run.report, Sending::Failed { retry: true, .. });
            tried.push(run);
            if stop {
                break;
            }
        }
        Ok(tried)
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
