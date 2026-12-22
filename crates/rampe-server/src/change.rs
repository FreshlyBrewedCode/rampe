//! The few things that may be changed over the network: reports and their notes come in, and the
//! owner of a login can pin, remove and clean up. Every change is written to `changes.log` in the
//! store, before and after it happens.

use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use hyper::body::{Body as _, Bytes, Incoming};
use hyper::{HeaderMap, Request, StatusCode, header};
use jiff::Timestamp;
use rampe_core::cleanup::Policy;
use rampe_core::model::Id;
use rampe_core::server::{
    CHANGE_HEADER, CHANGE_VALUE, CleanRequest, Done, NOTE_TYPE, NoteRequest, PinRequest,
    REPORT_TYPE, RemoveRequest, ReportAnswer,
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
    let body = BodyReader {
        body,
        silence: shared.silence,
        handle: Handle::current(),
        piece: Bytes::new(),
    };
    let apply = move || {
        let _turn = turn;
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        apply(&shared.store, login, &path, length, body)
    };
    let done = tokio::task::spawn_blocking(apply).await;
    done.unwrap_or_else(|_| Err(Refusal::broken()))
}

fn apply(
    store: &Store,
    login: Option<String>,
    path: &[&str],
    length: u64,
    body: BodyReader,
) -> Result<Answer, Refusal> {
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
            let clean = || {
                let policy = Policy::read(store)?;
                store.clean(&policy, Timestamp::now(), dry_run)
            };
            if dry_run {
                return json(&clean().map_err(failed)?);
            }
            let change = Change {
                change: "clean",
                ..Change::default()
            };
            json(&logged(store, login.as_deref(), change, |change| {
                let cleaned = clean()?;
                let expired = cleaned.releases.iter().filter(|d| !d.keep);
                change.expired = Some(expired.map(|d| d.release.clone()).collect());
                change.freed = Some(cleaned.total_before - cleaned.total_after);
                Ok(cleaned)
            })?)
        }
        _ => Err(Refusal::not_found()),
    }
}

fn read_json<T: DeserializeOwned>(body: BodyReader, limit: u64) -> Result<T, Refusal> {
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
}

impl Read for BodyReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.piece.is_empty() {
            let body = &mut self.body;
            let next = std::future::poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx));
            let silence = self.silence;
            match self.handle.block_on(async { timeout(silence, next).await }) {
                Err(_) => return Err(io::ErrorKind::TimedOut.into()),
                Ok(None) => return Ok(0),
                Ok(Some(Err(e))) => return Err(io::Error::other(e)),
                Ok(Some(Ok(frame))) => self.piece = frame.into_data().unwrap_or_default(),
            }
        }
        let read = buffer.len().min(self.piece.len());
        buffer[..read].copy_from_slice(&self.piece.split_to(read));
        Ok(read)
    }
}

/// What `changes.log` says about a change. What came out of it is only known at the end.
#[derive(Default, Serialize)]
struct Change {
    change: &'static str,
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
}

impl Change {
    fn new(change: &'static str, release: &ReleaseRef) -> Self {
        Change {
            change,
            release: Some(release.clone()),
            ..Change::default()
        }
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
    let time = Timestamp::now();
    let begin = Entry {
        time,
        login,
        state: "begun",
        begun: None,
        error: None,
        change: &change,
    };
    write_line(store, &begin)?;
    let result = act(&mut change);
    let error = result.as_ref().err();
    let end = Entry {
        time: Timestamp::now(),
        login,
        state: if error.is_some() { "failed" } else { "done" },
        begun: Some(time),
        // Can repeat a part of what the client sent.
        error: error.map(|e| e.message.chars().take(1000).collect()),
        change: &change,
    };
    // The change stands, and the first line tells of it.
    if let Err(e) = write_line(store, &end) {
        eprintln!("error: {e}");
    }
    result.map_err(|e| Refusal::change(&e))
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
