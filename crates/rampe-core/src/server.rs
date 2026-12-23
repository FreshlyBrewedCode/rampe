//! The client of a build server, and what the two say to each other.
//!
//! The server is not trusted: whatever it answers is bounded in size and time here and checked
//! against pinned keys and signed hashes by the callers. `docs/server.md` lists the routes.

use std::fmt::Display;
use std::io::{self, Read};
use std::ops::RangeInclusive;
use std::time::Duration;

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ureq::http::{Response, StatusCode, header};
use ureq::{Agent, Body, SendBody};

use crate::cleanup::{Cleaned, Policy, Settings, Usage};
use crate::error::{Error, Kind, Result};
use crate::files;
use crate::link::ServerUrl;
use crate::model::{BlobId, Id, Payload};
use crate::release::{RECORD_LIMIT, SIGNATURE_LIMIT, Unverified};
use crate::report::Outgoing;
use crate::run::NOTE_LIMIT;
use crate::source::Source;
use crate::store::{ReleaseRef, Store};

/// How long the server holds a question for changes before it answers that there were none.
pub const HOLD: Duration = Duration::from_secs(25);

/// How long a server may take.
#[derive(Clone, Copy, Debug)]
pub struct Patience {
    /// For any answer but a payload, on top of what the server may hold it.
    pub answer: Duration,
    /// Nothing at all arriving for this long ends a download. It can go on later.
    pub silence: Duration,
    /// For a whole download, on top of what its size takes at [`SLOWEST`].
    pub download: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Patience {
            answer: Duration::from_secs(20),
            silence: Duration::from_secs(30),
            download: Duration::from_secs(600),
        }
    }
}

/// A download slower than this on average ends too, so that a trickle can't hold it for ever.
const SLOWEST: u64 = 20_000;

impl Patience {
    /// For all of a download of this many bytes.
    pub(crate) fn whole_download(&self, size: u64) -> Duration {
        self.download + Duration::from_secs(size / SLOWEST)
    }

    /// A client that follows no redirect, uses no proxy and gives up in time.
    pub(crate) fn agent(&self) -> Agent {
        let config = Agent::config_builder()
            .user_agent("rampe")
            .http_status_as_error(false)
            // A redirect could lead anywhere, and a build server has no reason to send one. Where
            // GitHub has one, it is read and checked.
            .max_redirects(0)
            // A tailnet can't be reached through one.
            .proxy(None)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(self.answer))
            .build();
        config.new_agent()
    }
}

/// Reads a whole small answer. `place` says whose it is.
pub(crate) fn read_answer(
    place: &impl Display,
    response: &mut Response<Body>,
    limit: u64,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut body = response.body_mut().as_reader().take(limit + 1);
    body.read_to_end(&mut bytes)
        .map_err(|e| Error::unreachable(format!("{place}: {e}")))?;
    if bytes.len() as u64 > limit {
        let message = format!("{place}: its answer is larger than {limit} bytes");
        return Err(Error::refused(message));
    }
    Ok(bytes)
}

/// The bytes of a payload from `from` on, out of the answer to a request for that part. Tells a
/// file of another size before any of it is downloaded.
pub(crate) fn payload_body(
    place: &impl Display,
    response: Response<Body>,
    payload: &Payload,
    from: u64,
) -> Result<Box<dyn Read>> {
    let size = payload.size;
    let text = |name| response.headers().get(name).and_then(|v| v.to_str().ok());
    let whole = response.status() == StatusCode::OK;
    let as_signed = match whole {
        true => text(header::CONTENT_LENGTH).is_none_or(|length| length == size.to_string()),
        false => {
            let last = size.saturating_sub(1);
            text(header::CONTENT_RANGE) == Some(&format!("bytes {from}-{last}/{size}"))
        }
    };
    if !as_signed {
        return Err(Error::refused(format!(
            "{place} has a file of another size than the {size} bytes in the signed record"
        )));
    }
    let mut body = response.into_body().into_reader();
    if whole {
        // It doesn't know ranges. What is there already passes by unused.
        io::copy(&mut (&mut body).take(from), &mut io::sink())
            .map_err(|e| Error::unreachable(format!("{place}: {e}")))?;
    }
    Ok(Box::new(body))
}

const OFFER_LIMIT: u64 = 4 * 1024 * 1024;

/// The answer to a change, or a list of everything in a store.
const ANSWER_LIMIT: u64 = 16 * 1024 * 1024;

/// Every request that changes something carries this.
pub const CHANGE_HEADER: &str = "rampe-request";
pub const CHANGE_VALUE: &str = "1";

/// The content type of a report.
pub const REPORT_TYPE: &str = "application/x-rampe-report";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanRequest {
    pub dry_run: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinRequest {
    pub pinned: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveRequest {}

/// The content type of a [`NoteRequest`]. Its own, because a server that doesn't know notes says so
/// to this one before it looks at anything else of the request.
pub const NOTE_TYPE: &str = "application/x-rampe-note+json";

/// A note about a run whose report the server has.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteRequest {
    /// Empty to remove it.
    pub note: String,
    /// When it was written, so that a later note wins whatever arrives first. Absent for one from
    /// before this was recorded.
    #[serde(default)]
    pub written: Option<Timestamp>,
}

impl NoteRequest {
    /// Bytes of a request with the longest note. No character needs more than four in JSON, except
    /// those that a note can't have.
    pub const LIMIT: u64 = NOTE_LIMIT as u64 * 4 + 1024;
}

/// The answer to a report.
#[derive(Debug, Serialize, Deserialize)]
pub struct ReportAnswer {
    pub done: bool,
    /// Whether this request brought it. If not, the server has the report from an earlier one, and
    /// maybe with another note. Older servers don't say.
    #[serde(default)]
    pub new: Option<bool>,
}

/// The part of a server's cleanup policy that a launcher can change, always all of it. The limits
/// for reports aren't in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyRequest {
    pub keep_newest: usize,
    pub keep_days: u32,
    pub max_total_mb: u64,
    pub automatic: bool,
}

impl PolicyRequest {
    // A wrong number deletes work, so what comes over the network can neither make a server keep
    // next to nothing nor, with a few digits too many, everything until its disk is full. On the
    // machine itself these don't count.
    pub const KEEP_NEWEST: RangeInclusive<usize> = 1..=1000;
    pub const KEEP_DAYS: RangeInclusive<u32> = 1..=3650;
    /// 1 GB to 10 TB. So 20 for somebody who meant GB is refused.
    pub const MAX_TOTAL_MB: RangeInclusive<u64> = 1000..=10_000_000;

    /// Whether a server that has `now` accepts these numbers. One that stays as it is always
    /// passes: whoever runs the server may have set it beyond the limits, and it says nothing
    /// about the numbers that somebody wants to change.
    pub fn check(&self, now: &Settings) -> Result<()> {
        fn within<T: PartialOrd + Display>(
            name: &str,
            now: T,
            value: T,
            allowed: RangeInclusive<T>,
        ) -> Result<()> {
            if value == now || allowed.contains(&value) {
                return Ok(());
            }
            let (least, most) = allowed.into_inner();
            Err(Error::invalid(format!(
                "`{name}` can be {least} to {most} when it is changed from another computer, not {value}"
            )))
        }
        let now = PolicyRequest::from(now);
        let (newest, days, mb) = (now.keep_newest, now.keep_days, now.max_total_mb);
        within("keep_newest", newest, self.keep_newest, Self::KEEP_NEWEST)?;
        within("keep_days", days, self.keep_days, Self::KEEP_DAYS)?;
        within("max_total_mb", mb, self.max_total_mb, Self::MAX_TOTAL_MB)
    }

    /// `settings` with this in it.
    pub fn applied_to(&self, settings: &Settings) -> Settings {
        Settings {
            policy: Policy {
                keep_newest: self.keep_newest,
                keep_days: self.keep_days,
                max_total_mb: self.max_total_mb,
                ..settings.policy
            },
            automatic: self.automatic,
        }
    }
}

impl From<&Settings> for PolicyRequest {
    fn from(settings: &Settings) -> Self {
        PolicyRequest {
            keep_newest: settings.policy.keep_newest,
            keep_days: settings.policy.keep_days,
            max_total_mb: settings.policy.max_total_mb,
            automatic: settings.automatic,
        }
    }
}

/// The answer to a [`PolicyRequest`]. Nothing was removed yet.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PolicyAnswer {
    /// What counts from now on.
    #[serde(flatten)]
    pub settings: Settings,
    /// A dry run: what a cleanup under the new policy would remove now.
    pub planned: Cleaned,
}

/// The answer when there is nothing else to say.
#[derive(Debug, Serialize, Deserialize)]
pub struct Done {
    pub done: bool,
}

/// Why something wasn't changed, the same that the command prints with `--json`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ErrorAnswer {
    pub error: ErrorText,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ErrorText {
    pub kind: String,
    pub message: String,
}

/// What a build server has. Only names, nothing in it is trusted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    /// Changes when anything below does.
    pub token: String,
    pub releases: Vec<Offered>,
    /// The payload files that are there. A release whose files are missing has expired.
    pub payloads: Vec<BlobId>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Offered {
    pub app: Id,
    pub release: Id,
}

impl Offer {
    /// What was published into this store. Reads only names, so it is cheap to ask often.
    pub fn of(store: &Store) -> Result<Self> {
        let mut releases = Vec::new();
        for release in store.release_refs()? {
            if release.source.as_str() == Store::LOCAL {
                releases.push(Offered {
                    app: release.app,
                    release: release.release,
                });
            }
        }
        let names = files::names(&store.root().join("blobs"))?;
        let payloads: Vec<BlobId> = names.iter().filter_map(|n| n.parse().ok()).collect();
        let mut hash = Sha256::new();
        for Offered { app, release } in &releases {
            hash.update(format!("{app}/{release}\n"));
        }
        for payload in &payloads {
            hash.update(format!("{payload}\n"));
        }
        Ok(Offer {
            token: hex::encode(&hash.finalize()[..16]),
            releases,
            payloads,
        })
    }
}

/// A build server as seen from a launcher.
#[derive(Clone)]
pub struct BuildServer {
    url: ServerUrl,
    patience: Patience,
    agent: Agent,
}

impl BuildServer {
    pub fn new(url: ServerUrl) -> Self {
        Self::with_patience(url, Patience::default())
    }

    pub fn with_patience(url: ServerUrl, patience: Patience) -> Self {
        BuildServer {
            url,
            patience,
            agent: patience.agent(),
        }
    }

    pub fn url(&self) -> &ServerUrl {
        &self.url
    }

    fn failed(&self, why: impl std::fmt::Display) -> Error {
        Error::unreachable(format!("{}: {why}", self.url))
    }

    /// Turns every status but the ones asked for into an error.
    fn expect(&self, response: Response<Body>, good: &[StatusCode]) -> Result<Response<Body>> {
        let status = response.status();
        if good.contains(&status) {
            return Ok(response);
        }
        Err(match status {
            StatusCode::NOT_FOUND => Error::not_found(format!("{} doesn't have it", self.url)),
            StatusCode::FORBIDDEN => self.failed(
                "it doesn't accept your login. It must be one of those that `rampe serve` was started with",
            ),
            StatusCode::MISDIRECTED_REQUEST => self.failed(
                "it doesn't go by this name. Start `rampe serve` there with this address as --public-url",
            ),
            s if s.is_redirection() => self.failed("it redirects elsewhere, which is not followed"),
            // These say that nobody has the time, or that `tailscale serve` finds no server.
            s if s.is_server_error() && !matches!(s.as_u16(), 502..=504) => Error {
                answered: true,
                ..self.failed(format!("it answered {status}"))
            },
            _ => self.failed(format!("it answered {status}")),
        })
    }

    /// Reads a whole small answer.
    fn small(&self, response: &mut Response<Body>, limit: u64) -> Result<Vec<u8>> {
        read_answer(&self.url, response, limit)
    }

    /// Asks the server to change something. The header can't come from a web page of another site,
    /// not even with the login that the browser's own connection would have.
    fn change(
        &self,
        path: &str,
        content_type: &str,
        length: u64,
        body: SendBody,
    ) -> Result<Vec<u8>> {
        let time = self.patience.answer + Duration::from_secs(600 + length / SLOWEST);
        let mut response = self
            .agent
            .post(format!("{}{path}", self.url))
            .header(CHANGE_HEADER, CHANGE_VALUE)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::CONTENT_LENGTH, length)
            // The server can say no before a large report is on its way.
            .header(header::EXPECT, "100-continue")
            .config()
            .timeout_global(Some(time))
            .timeout_recv_response(Some(self.patience.answer * 3))
            .timeout_per_write(Some(self.patience.silence))
            .build()
            .send(body)
            .map_err(|e| self.failed(e))?;
        if response.status().is_success() {
            return self.small(&mut response, ANSWER_LIMIT);
        }
        let status = response.status();
        if status.is_client_error()
            && let Ok(answer) = self.small(&mut response, ANSWER_LIMIT)
            && let Ok(answer) = serde_json::from_slice::<ErrorAnswer>(&answer)
            && let Some(kind) = Kind::from_name(&answer.error.kind)
        {
            let why: String = answer.error.message.chars().take(1000).collect();
            let message = format!("{}: {why}", self.url);
            return Err(Error::new(kind, message));
        }
        // A server gives reasons for what it knows and doesn't want.
        if matches!(
            status,
            StatusCode::NOT_FOUND | StatusCode::UNSUPPORTED_MEDIA_TYPE
        ) {
            return Err(Error::unavailable(format!(
                "{}: the Rampe there is older and can't do this yet. Update it there first",
                self.url
            )));
        }
        self.expect(response, &[]).map(|_| Vec::new())
    }

    fn change_json<T: DeserializeOwned>(&self, path: &str, body: &impl Serialize) -> Result<T> {
        self.change_as("application/json", path, body)
    }

    fn change_as<T: DeserializeOwned>(
        &self,
        content_type: &str,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T> {
        let body = serde_json::to_vec(body)
            .map_err(|e| Error::invalid(format!("can't write the request: {e}")))?;
        let length = body.len() as u64;
        let mut body = &body[..];
        let body = SendBody::from_reader(&mut body);
        self.read(&self.change(path, content_type, length, body)?)
    }

    fn read<T: DeserializeOwned>(&self, answer: &[u8]) -> Result<T> {
        serde_json::from_slice(answer)
            .map_err(|e| self.failed(format!("its answer can't be read: {e}")))
    }

    /// Sends a report. Says whether the server keeps this one, or has an earlier one already.
    pub(crate) fn send(&self, mut report: Outgoing) -> Result<Option<bool>> {
        let ReleaseRef { app, release, .. } = &report.release;
        let path = format!("/v1/releases/{app}/{release}/runs/{}", report.run);
        let length = report.length;
        let body = SendBody::from_reader(&mut report);
        let answer = self.change(&path, REPORT_TYPE, length, body)?;
        Ok(self.read::<ReportAnswer>(&answer)?.new)
    }

    /// Changes the note of a report that the server has.
    pub fn send_note(&self, app: &Id, release: &Id, run: &Id, note: &NoteRequest) -> Result<()> {
        let path = format!("/v1/releases/{app}/{release}/runs/{run}/note");
        self.change_as::<Done>(NOTE_TYPE, &path, note).map(|_| ())
    }

    /// What takes space on the server.
    pub fn usage(&self) -> Result<Usage> {
        self.read(&self.get_small("/v1/storage", ANSWER_LIMIT)?)
    }

    /// Applies the server's own cleanup policy there, or says what that would do.
    pub fn clean(&self, dry_run: bool) -> Result<Cleaned> {
        self.change_json("/v1/storage/clean", &CleanRequest { dry_run })
    }

    /// Changes how the server cleans up. That removes nothing by itself. [`Usage::remote_policy`]
    /// says beforehand whether the server allows it. The error is of the kind
    ///
    /// - `Refused` if it doesn't,
    /// - `Unavailable` if its Rampe is too old to know this,
    /// - `Invalid` if a number is out of [range](PolicyRequest::check).
    pub fn set_policy(&self, policy: &PolicyRequest) -> Result<PolicyAnswer> {
        self.change_json("/v1/storage/policy", policy)
    }

    pub fn set_pinned(&self, app: &Id, release: &Id, pinned: bool) -> Result<()> {
        let path = format!("/v1/releases/{app}/{release}/pinned");
        self.change_json::<Done>(&path, &PinRequest { pinned })
            .map(|_| ())
    }

    /// Removes a release from the server, for everybody.
    pub fn remove(&self, app: &Id, release: &Id) -> Result<()> {
        let path = format!("/v1/releases/{app}/{release}/remove");
        self.change_json::<Done>(&path, &RemoveRequest {})
            .map(|_| ())
    }

    fn get_small(&self, path: &str, limit: u64) -> Result<Vec<u8>> {
        let request = self.agent.get(format!("{}{path}", self.url));
        let response = request.call().map_err(|e| self.failed(e))?;
        self.small(&mut self.expect(response, &[StatusCode::OK])?, limit)
    }

    /// What the server has now, or `None` if that is still what `known`, the token of an earlier
    /// offer, stands for. With a token the server holds its answer until something changes.
    pub fn offer(&self, known: Option<&str>) -> Result<Option<Offer>> {
        let mut request = self.agent.get(format!("{}/v1/releases", self.url));
        if let Some(token) = known {
            request = request.query("after", token);
        }
        let response = request
            .config()
            .timeout_global(Some(HOLD + self.patience.answer))
            .build()
            .call()
            .map_err(|e| self.failed(e))?;
        let mut response = self.expect(response, &[StatusCode::OK, StatusCode::NO_CONTENT])?;
        if response.status() == StatusCode::NO_CONTENT {
            return match known {
                Some(_) => Ok(None),
                // Asking again would go on for ever.
                None => Err(self.failed("it says that nothing changed, and nothing was known")),
            };
        }
        let offer = self.small(&mut response, OFFER_LIMIT)?;
        serde_json::from_slice(&offer)
            .map(Some)
            .map_err(|e| self.failed(format!("its list of releases can't be read: {e}")))
    }
}

impl Source for BuildServer {
    fn releases(&self) -> Result<Vec<(Id, Id)>> {
        let releases = self.offer(None)?.map(|offer| offer.releases);
        let releases = releases.unwrap_or_default().into_iter();
        Ok(releases.map(|r| (r.app, r.release)).collect())
    }

    fn signed_record(&self, app: &Id, release: &Id) -> Result<Unverified> {
        let file = |name| format!("/v1/releases/{app}/{release}/{name}");
        Ok(Unverified {
            record: self.get_small(&file("release.json"), RECORD_LIMIT)?,
            signature: self.get_small(&file("release.sig"), SIGNATURE_LIMIT)?,
        })
    }

    fn blob(&self, _: &Id, _: &Id, payload: &Payload, from: u64) -> Result<Box<dyn Read>> {
        let Payload { sha256, size, .. } = payload;
        let mut request = self.agent.get(format!("{}/v1/blobs/{sha256}", self.url));
        if from > 0 {
            request = request.header(header::RANGE, format!("bytes={from}-"));
        }
        let response = request
            .config()
            .timeout_global(Some(self.patience.whole_download(*size)))
            .timeout_per_read(Some(self.patience.silence))
            .build()
            .call()
            .map_err(|e| self.failed(e))?;
        let good = [
            StatusCode::OK,
            StatusCode::PARTIAL_CONTENT,
            StatusCode::RANGE_NOT_SATISFIABLE,
        ];
        payload_body(&self.url, self.expect(response, &good)?, payload, from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_is_really_spoken() {
        // A server without TLS. The client must fail to agree on a connection, not fall back.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut first = [0; 3];
            stream.read_exact(&mut first).unwrap();
            io::Write::write_all(&mut stream, b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
            first
        });
        let error = BuildServer::new(url.parse().unwrap())
            .offer(None)
            .unwrap_err();
        assert_eq!(error.kind, Kind::Unreachable);
        // A TLS handshake record, version 3.
        assert_eq!(server.join().unwrap()[..2], [0x16, 3]);
    }
}
