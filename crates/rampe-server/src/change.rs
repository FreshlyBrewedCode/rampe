//! The few things that may be changed over the network: reports and their notes come in, and the
//! owner of a login can pin, remove, clean up and, where that is allowed, change the cleanup policy.
//! Every change is written to `changes.log` in the store, before and after it happens.

use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use hyper::body::{Body as _, Bytes, Incoming};
use hyper::{HeaderMap, Request, StatusCode, header};
use jiff::Timestamp;
use rampe_core::cleanup::{Cleaned, Settings};
use rampe_core::model::Id;
use rampe_core::server::{
    CHANGE_HEADER, CHANGE_VALUE, CleanRequest, Done, NOTE_TYPE, NoteRequest, PinRequest,
    PolicyAnswer, PolicyRequest, REPORT_TYPE, RemoveRequest, ReportAnswer,
};
use rampe_core::store::{ReleaseRef, Store};
use rampe_core::{Error, Kind};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::runtime::Handle;
use tokio::time::timeout;

use crate::Shared;
use crate::answer::{Answer, Refusal, json};
use crate::routes::parse;

const JSON_LIMIT: u64 = 4096;

/// A web page of another site can make the user's browser send requests, and Tailscale would add
/// the user's login to them. But it can't make it send this header or these content types without
/// asking the server first, and the server never answers such a question. Browsers also say where
/// a request comes from, and launchers don't.
fn check_origin(headers: &HeaderMap, content_type: &str) -> Result<(), Refusal> {
    let only = |name: &str, value: &str| {
        let mut given = headers.get_all(name).iter();
        given.next().is_some_and(|v| v == value) && given.next().is_none()
    };
    if headers.contains_key(header::ORIGIN)
        || headers.contains_key("sec-fetch-site")
        || !only(CHANGE_HEADER, CHANGE_VALUE)
    {
        let why = "Only Rampe itself can change something here.";
        return Err(Refusal::forbidden(why.to_owned()));
    }
    if !only("content-type", content_type) {
        let why = format!("Expected the content type {content_type}.");
        return Err(Refusal::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, why));
    }
    Ok(())
}

pub async fn change(
    shared: Arc<Shared>,
    login: Option<String>,
    request: Request<Incoming>,
) -> Result<Answer, Refusal> {
    let (parts, body) = request.into_parts();
    let path: Vec<String> = parts
        .uri
        .path()
        .split('/')
        .skip(1)
        .map(str::to_owned)
        .collect();
    let report = (true, REPORT_TYPE, Store::REPORT_LIMIT);
    let (is_report, content_type, limit) =
        match path.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            // An app, a release or a run can have the id `runs` or `note`.
            ["v1", "releases", _, _, "runs", _] => report,
            [.., "runs", _, "note"] => (false, NOTE_TYPE, NoteRequest::LIMIT),
            [.., "runs", _] => report,
            _ => (false, "application/json", JSON_LIMIT),
        };
    check_origin(&parts.headers, content_type)?;
    let length = parts.headers.get(header::CONTENT_LENGTH);
    let length = length.and_then(|l| l.to_str().ok()?.parse::<u64>().ok());
    let Some(length) = length else {
        let why = "How long is it?";
        return Err(Refusal::new(StatusCode::LENGTH_REQUIRED, why));
    };
    if length > limit {
        return Err(Refusal::change(&Error::invalid(format!(
            "{length} bytes are more than the {limit} that are allowed"
        ))));
    }
    // Each one takes space before it is complete and counts. Launchers try again later.
    let turn = match is_report {
        false => None,
        true => Some(shared.reports.clone().try_acquire_owned().map_err(|_| {
            let why = "Too many reports arrive at once.";
            Refusal::new(StatusCode::SERVICE_UNAVAILABLE, why)
        })?),
    };
    let mut body = BodyReader {
        body,
        silence: shared.silence,
        handle: Handle::current(),
        piece: Bytes::new(),
        is_open: false,
    };
    let apply = move || {
        let _turn = turn;
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        let answer = apply(&shared, login, &path, length, &mut body);
        if answer.is_err() {
            body.finish();
        }
        answer
    };
    let done = tokio::task::spawn_blocking(apply).await;
    done.unwrap_or_else(|_| Err(Refusal::broken()))
}

fn apply(
    shared: &Shared,
    login: Option<String>,
    path: &[&str],
    length: u64,
    body: &mut BodyReader,
) -> Result<Answer, Refusal> {
    let store = &shared.store;
    let failed = |e: Error| Refusal::change(&e);
    let release = |app: &str, release: &str| -> Result<ReleaseRef, Refusal> {
        Ok(ReleaseRef {
            source: Store::LOCAL.parse()?,
            app: parse(app)?,
            release: parse(release)?,
        })
    };
    let done = json(&Done { done: true });
    let reported = |new| {
        json(&ReportAnswer {
            done: true,
            new: Some(new),
        })
    };
    match *path {
        ["v1", "releases", app, id, "runs", run] => {
            let (release, run) = (release(app, id)?, parse::<Id>(run)?);
            if store.has_report(&release, &run).map_err(failed)? {
                return reported(false);
            }
            let change = Change {
                run: Some(run.clone()),
                bytes: Some(length),
                ..Change::new("report", &release)
            };
            let receive = |change: &mut Change| {
                let kept = store.receive_report(&release, &run, login.clone(), length, body)?;
                change.pushed_out = kept.pushed_out;
                Ok(kept.new)
            };
            reported(logged(store, login.as_deref(), change, receive)?)
        }
        ["v1", "releases", app, id, "runs", run, "note"] => {
            let (release, run) = (release(app, id)?, parse::<Id>(run)?);
            let note: NoteRequest = read_json(body, NoteRequest::LIMIT)?;
            if store.has_note(&release, &run, &note).map_err(failed)? {
                return done;
            }
            let change = Change {
                run: Some(run.clone()),
                bytes: Some(length),
                ..Change::new("note", &release)
            };
            let receive = |_: &mut Change| store.receive_note(&release, &run, login.clone(), &note);
            logged(store, login.as_deref(), change, receive)?;
            done
        }
        ["v1", "releases", app, id, "pinned"] => {
            let release = release(app, id)?;
            let PinRequest { pinned } = read_json(body, JSON_LIMIT)?;
            let change = Change::new(if pinned { "pin" } else { "unpin" }, &release);
            let pin = |_: &mut Change| store.set_pinned(&release, pinned);
            logged(store, login.as_deref(), change, pin)?;
            done
        }
        ["v1", "releases", app, id, "remove"] => {
            let release = release(app, id)?;
            let RemoveRequest {} = read_json(body, JSON_LIMIT)?;
            let change = Change::new("remove", &release);
            let remove = |_: &mut Change| store.remove(&release);
            logged(store, login.as_deref(), change, remove)?;
            done
        }
        ["v1", "storage", "clean"] => {
            let CleanRequest { dry_run } = read_json(body, JSON_LIMIT)?;
            let clean = || store.clean_by_policy(Timestamp::now(), dry_run);
            if dry_run {
                return json(&clean().map_err(failed)?);
            }
            let change = Change {
                change: "clean",
                ..Change::default()
            };
            json(&logged(store, login.as_deref(), change, |change| {
                let cleaned = clean()?;
                change.removes(&cleaned);
                Ok(cleaned)
            })?)
        }
        ["v1", "storage", "policy"] if !shared.remote_policy => Err(Refusal::not_allowed(
            "it doesn't let launchers change its cleanup. `remote_policy = true` in `server.toml` there allows it",
        )),
        ["v1", "storage", "policy"] => {
            let request: PolicyRequest = read_json(body, JSON_LIMIT)?;
            set_policy(store, login.as_deref(), &request)
        }
        _ => Err(Refusal::not_found()),
    }
}

fn set_policy(
    store: &Store,
    login: Option<&str>,
    request: &PolicyRequest,
) -> Result<Answer, Refusal> {
    let failed = |e: Error| Refusal::change(&e);
    // First, so that nothing is changed if this can't be answered.
    let planned = Settings::read(store).and_then(|old| {
        request.check(&old)?;
        let policy = request.applied_to(&old).policy;
        store.clean(&policy, Timestamp::now(), true)
    });
    let planned = planned.map_err(failed)?;
    let mut change = Change {
        change: "policy",
        ..Change::default()
    };
    let mut begun = None;
    // Written down while nobody else can change the policy, so the old values are those that
    // really were there. Asking for what is there already is no change.
    let result = store.change_settings(|old| {
        // Again, because a value that has changed since is no longer one that stays.
        request.check(old)?;
        let new = request.applied_to(old);
        if new != *old {
            change.old = Some(old.into());
            change.new = Some(*request);
            begun = Some(begin(store, login, &change)?);
        }
        Ok(new)
    });
    if let Some(begun) = begun {
        end(store, login, begun, &change, result.as_ref().err());
    }
    let settings = result.map_err(failed)?;
    json(&PolicyAnswer { settings, planned })
}

fn read_json<T: DeserializeOwned>(body: &mut BodyReader, limit: u64) -> Result<T, Refusal> {
    let mut bytes = Vec::new();
    let read = body.take(limit).read_to_end(&mut bytes);
    let bad = |e: String| Refusal::change(&Error::invalid(format!("can't read the request: {e}")));
    read.map_err(|e| bad(e.to_string()))?;
    // A list with the right values in the right order would do for serde.
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(bad("it is not a JSON object".to_owned()));
    }
    serde_json::from_slice(&bytes).map_err(|e| bad(e.to_string()))
}

/// Reads a request's body where blocking is fine.
struct BodyReader {
    body: Incoming,
    silence: Duration,
    handle: Handle,
    piece: Bytes,
    /// Whether some of it was read and more can follow.
    is_open: bool,
}

impl BodyReader {
    /// Reads what is left for nothing. Whoever is in the middle of sending would see a connection
    /// that breaks instead of an answer, and not learn why the server doesn't want it. That is no
    /// more than its length, which was allowed. A body that nobody has begun to read stays where it
    /// is: launchers wait before they send it.
    fn finish(&mut self) {
        if self.is_open {
            let _ = io::copy(self, &mut io::sink());
        }
    }
}

impl Read for BodyReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.piece.is_empty() {
            self.is_open = false;
            let body = &mut self.body;
            let next = std::future::poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx));
            let silence = self.silence;
            match self.handle.block_on(async { timeout(silence, next).await }) {
                Err(_) => return Err(io::ErrorKind::TimedOut.into()),
                Ok(None) => return Ok(0),
                Ok(Some(Err(e))) => return Err(io::Error::other(e)),
                Ok(Some(Ok(frame))) => self.piece = frame.into_data().unwrap_or_default(),
            }
            self.is_open = true;
        }
        let read = buffer.len().min(self.piece.len());
        buffer[..read].copy_from_slice(&self.piece.split_to(read));
        Ok(read)
    }
}

/// What `changes.log` says about a change. What came out of it is only known at the end.
#[derive(Default, Serialize)]
pub struct Change {
    change: &'static str,
    /// Who did it if nobody asked for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<&'static str>,
    #[serde(flatten)]
    release: Option<ReleaseRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run: Option<Id>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    /// Older reports that went for this one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pushed_out: Vec<Id>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expired: Option<Vec<ReleaseRef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    freed: Option<u64>,
    /// The cleanup policy before and after.
    #[serde(skip_serializing_if = "Option::is_none")]
    old: Option<PolicyRequest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new: Option<PolicyRequest>,
}

impl Change {
    fn new(change: &'static str, release: &ReleaseRef) -> Self {
        Change {
            change,
            release: Some(release.clone()),
            ..Change::default()
        }
    }

    /// One that the server makes by itself.
    pub fn unasked(change: &'static str) -> Self {
        Change {
            change,
            by: Some("server"),
            ..Change::default()
        }
    }

    pub fn removes(&mut self, cleaned: &Cleaned) {
        self.expired = Some(cleaned.expired().cloned().collect());
        self.freed = Some(cleaned.freed());
    }
}

/// One line of `changes.log`.
#[derive(Serialize)]
struct Entry<'a> {
    time: Timestamp,
    login: Option<&'a str>,
    state: &'static str,
    /// In a second line: the time in the first one.
    #[serde(skip_serializing_if = "Option::is_none")]
    begun: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(flatten)]
    change: &'a Change,
}

/// Changes something between two lines in the log, one that says what is about to happen and one
/// with the result. If the first can't be written, on a full disk for example, nothing changes.
fn logged<T>(
    store: &Store,
    login: Option<&str>,
    mut change: Change,
    act: impl FnOnce(&mut Change) -> rampe_core::Result<T>,
) -> Result<T, Refusal> {
    let begun = begin(store, login, &change)?;
    let result = act(&mut change);
    end(store, login, begun, &change, result.as_ref().err());
    result.map_err(|e| Refusal::change(&e))
}

/// Writes the first line, which says what is about to happen, and returns its time.
pub fn begin(store: &Store, login: Option<&str>, change: &Change) -> rampe_core::Result<Timestamp> {
    let time = Timestamp::now();
    let entry = Entry {
        time,
        login,
        state: "begun",
        begun: None,
        error: None,
        change,
    };
    write_line(store, &entry)?;
    Ok(time)
}

/// Writes the second line, with what came of it.
pub fn end(
    store: &Store,
    login: Option<&str>,
    begun: Timestamp,
    change: &Change,
    error: Option<&Error>,
) {
    let entry = Entry {
        time: Timestamp::now(),
        login,
        state: if error.is_some() { "failed" } else { "done" },
        begun: Some(begun),
        // Can repeat a part of what the client sent.
        error: error.map(|e| e.message.chars().take(1000).collect()),
        change,
    };
    // The change stands, and the first line tells of it.
    if let Err(e) = write_line(store, &entry) {
        eprintln!("error: {e}");
    }
}

fn write_line(store: &Store, entry: &Entry) -> rampe_core::Result<()> {
    let path = store.root().join("changes.log");
    let failed = |e: io::Error| Error::new(Kind::Io, format!("{}: {e}", path.display()));
    let mut line = serde_json::to_vec(entry).map_err(|e| failed(e.into()))?;
    line.push(b'\n');
    let file = OpenOptions::new().append(true).create(true).open(&path);
    let mut file = file.map_err(failed)?;
    file.lock().map_err(failed)?;
    let before = file.metadata().map_err(failed)?.len();
    let written = file.write_all(&line).and_then(|()| file.sync_all());
    if written.is_err() {
        // Half a line would spoil the next one.
        let _ = file.set_len(before);
    }
    written.map_err(failed)
}
