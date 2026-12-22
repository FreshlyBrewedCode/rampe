//! The few things that may be changed over the network: reports come in, and the owner of a login
//! can pin, remove and clean up. Every change is written to `changes.log` in the store.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use hyper::body::{Body as _, Bytes, Incoming};
use hyper::{HeaderMap, Request, StatusCode, header};
use rampe_core::cleanup::Policy;
use rampe_core::model::Id;
use rampe_core::server::{
    CHANGE_HEADER, CHANGE_VALUE, CleanRequest, Done, PinRequest, REPORT_TYPE, RemoveRequest,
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

/// Nothing arriving for this long ends a report.
const SILENCE: Duration = Duration::from_secs(30);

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
    let is_report = path.iter().rev().nth(1).is_some_and(|part| part == "runs");
    let (content_type, limit) = match is_report {
        true => (REPORT_TYPE, Store::REPORT_LIMIT),
        false => ("application/json", JSON_LIMIT),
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
    let body = BodyReader {
        body,
        handle: Handle::current(),
        piece: Bytes::new(),
    };
    let apply = move || {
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
    match *path {
        ["v1", "releases", app, id, "runs", run] => {
            let (release, run) = (release(app, id)?, parse::<Id>(run)?);
            if store.has_report(&release, &run).map_err(failed)? {
                return done;
            }
            let log = ChangeLog::open(store, login.clone())?;
            let received = store.receive_report(&release, &run, login, length, body);
            received.map_err(failed)?;
            log.write(Change::Report {
                release: &release,
                run: &run,
                bytes: length,
            })?;
            done
        }
        ["v1", "releases", app, id, "pinned"] => {
            let release = release(app, id)?;
            let PinRequest { pinned } = read_json(body)?;
            let log = ChangeLog::open(store, login)?;
            store.set_pinned(&release, pinned).map_err(failed)?;
            log.write(match pinned {
                true => Change::Pin { release: &release },
                false => Change::Unpin { release: &release },
            })?;
            done
        }
        ["v1", "releases", app, id, "remove"] => {
            let release = release(app, id)?;
            let RemoveRequest {} = read_json(body)?;
            let log = ChangeLog::open(store, login)?;
            store.remove(&release).map_err(failed)?;
            log.write(Change::Remove { release: &release })?;
            done
        }
        ["v1", "storage", "clean"] => {
            let CleanRequest { dry_run } = read_json(body)?;
            let log = ChangeLog::open(store, login)?;
            let policy = Policy::read(store).map_err(failed)?;
            let cleaned = store
                .clean(&policy, jiff::Timestamp::now(), dry_run)
                .map_err(failed)?;
            if !dry_run {
                let expired = cleaned.releases.iter().filter(|d| !d.keep);
                log.write(Change::Clean {
                    expired: expired.map(|d| &d.release).collect(),
                    freed: cleaned.total_before - cleaned.total_after,
                })?;
            }
            json(&cleaned)
        }
        _ => Err(Refusal::not_found()),
    }
}

fn read_json<T: DeserializeOwned>(body: BodyReader) -> Result<T, Refusal> {
    let mut bytes = Vec::new();
    let read = body.take(JSON_LIMIT).read_to_end(&mut bytes);
    let bad = |e: String| Refusal::change(&Error::invalid(format!("can't read the request: {e}")));
    read.map_err(|e| bad(e.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|e| bad(e.to_string()))
}

/// Reads a request's body where blocking is fine.
struct BodyReader {
    body: Incoming,
    handle: Handle,
    piece: Bytes,
}

impl Read for BodyReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.piece.is_empty() {
            let body = &mut self.body;
            let next = std::future::poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx));
            match self.handle.block_on(async { timeout(SILENCE, next).await }) {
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

/// One line of `changes.log`.
#[derive(Serialize)]
struct Entry<'a> {
    time: jiff::Timestamp,
    login: Option<&'a str>,
    #[serde(flatten)]
    change: Change<'a>,
}

#[derive(Serialize)]
#[serde(tag = "change", rename_all = "kebab-case")]
enum Change<'a> {
    Report {
        #[serde(flatten)]
        release: &'a ReleaseRef,
        run: &'a Id,
        bytes: u64,
    },
    Pin {
        #[serde(flatten)]
        release: &'a ReleaseRef,
    },
    Unpin {
        #[serde(flatten)]
        release: &'a ReleaseRef,
    },
    Remove {
        #[serde(flatten)]
        release: &'a ReleaseRef,
    },
    Clean {
        expired: Vec<&'a ReleaseRef>,
        freed: u64,
    },
}

/// Opened before a change, so that nothing changes if it can't be written down.
struct ChangeLog {
    file: File,
    login: Option<String>,
}

impl ChangeLog {
    fn open(store: &Store, login: Option<String>) -> Result<Self, Refusal> {
        let path = store.root().join("changes.log");
        let file = OpenOptions::new().append(true).create(true).open(&path);
        let file = file.map_err(|e| Error::new(Kind::Io, format!("{}: {e}", path.display())))?;
        Ok(ChangeLog { file, login })
    }

    fn write(mut self, change: Change) -> Result<(), Refusal> {
        let entry = Entry {
            time: jiff::Timestamp::now(),
            login: self.login.as_deref(),
            change,
        };
        let failed = |e: String| Error::new(Kind::Io, format!("changes.log: {e}"));
        let mut line = serde_json::to_vec(&entry).map_err(|e| failed(e.to_string()))?;
        line.push(b'\n');
        // In one piece, so that lines of several requests don't mix.
        let written = self
            .file
            .write_all(&line)
            .and_then(|()| self.file.sync_all());
        Ok(written.map_err(|e| failed(e.to_string()))?)
    }
}
