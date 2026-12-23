//! Signed releases in a GitHub repository, read over its REST API.
//!
//! One Rampe release is one GitHub release with the tag `rampe/<app>/<release>` and the files that
//! [`export`](crate::export) writes. GitHub is trusted with nothing. Of what it answers only tags
//! and the numbers, names and sizes of files are used, and addresses are made from those. The one
//! address that is taken from an answer is where a file is handed out. It is asked once, by a
//! client that knows no token.
//!
//! The [`token`](crate::token) of a private repository is used in one place, [`GitHub::ask`], which
//! asks the API and nothing else. It is read from its file for each question, so one that somebody
//! changes or takes back counts at once, and none is kept in here.
//!
//! What GitHub promises is in <https://docs.github.com/en/rest/releases/releases>,
//! <https://docs.github.com/en/rest/releases/assets>,
//! <https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api> and
//! <https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api>.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Read;
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use ureq::http::{HeaderMap, Response, StatusCode, Uri, header};
use ureq::{Agent, Body};

use crate::error::{Error, Kind, Login, Result, TokenTrouble};
use crate::files;
use crate::link::{ServerUrl, check_no_login, is_loopback};
use crate::linked::gone;
use crate::model::{BlobId, Id, Payload, Target};
use crate::release::{RECORD_LIMIT, SIGNATURE_LIMIT, Unverified};
use crate::repositories::LinkedRepository;
use crate::server::{Patience, payload_body, read_answer};
use crate::source::{Source, TrustedSource};
use crate::store::Store;
use crate::sync::{Handle, Offered, Synced, keep_new, update_states};
use crate::token::Mark;

/// The version of the API that this was written for. GitHub keeps one for at least two years after
/// the next.
const API_VERSION: &str = "2026-03-10";

const PREFIX: &str = "rampe";
pub(crate) const RECORD: &str = "release.json";
pub(crate) const SIGNATURE: &str = "release.sig";

/// GitHub gives no more on one page.
const PER_PAGE: usize = 100;
/// So 1000 GitHub releases are read at most.
const PAGES: usize = 10;

/// The record, its signature, a build for each platform and the source.
const MOST_FILES: usize = Target::KNOWN.len() + 3;

/// A page has the texts of a hundred releases in it.
const PAGE_LIMIT: u64 = 16 * 1024 * 1024;
/// GitHub's own words about why it says no.
const REASON_LIMIT: u64 = 64 * 1024;
/// The address of a file has a signature in it and is long.
const LONGEST_ADDRESS: usize = 8 * 1024;

/// A repository on GitHub, `OWNER/REPO`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Repository(String);

impl Repository {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A name for the source: that of the repository, as far as it can be one.
    pub fn suggested_name(&self) -> Option<Id> {
        let (_, name) = self.0.split_once('/')?;
        let name = name.to_ascii_lowercase().replace(['.', '_'], "-");
        name.trim_matches('-').parse().ok()
    }
}

impl FromStr for Repository {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        check_no_login(text)?;
        let bad = |why: &str| {
            let text: String = text.chars().take(200).collect();
            let text = text.escape_debug();
            Error::invalid(format!("`{text}` is not a GitHub repository: {why}"))
        };
        let expected = || bad("expected OWNER/REPO");
        let (owner, name) = text.split_once('/').ok_or_else(expected)?;
        let plain = |more: &'static str| {
            move |c: char| c.is_ascii_alphanumeric() || c == '-' || more.contains(c)
        };
        let is_owner = (1..=39).contains(&owner.len()) && owner.chars().all(plain("_"));
        let is_name = (1..=100).contains(&name.len()) && name.chars().all(plain("._"));
        if !is_owner || !is_name || matches!(name, "." | "..") {
            return Err(expected());
        }
        if name.to_ascii_lowercase().ends_with(".git") {
            return Err(bad("leave out the `.git` at its end"));
        }
        Ok(Repository(text.to_owned()))
    }
}

impl TryFrom<String> for Repository {
    type Error = Error;
    fn try_from(text: String) -> Result<Self> {
        text.parse()
    }
}

impl From<Repository> for String {
    fn from(repository: Repository) -> String {
        repository.0
    }
}

impl fmt::Display for Repository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// The tag of a release on GitHub.
pub fn tag(app: &Id, release: &Id) -> String {
    format!("{PREFIX}/{app}/{release}")
}

/// What a tag names, if it is one of ours. Any other says nothing to Rampe.
fn named_by(tag: &str) -> Option<(Id, Id)> {
    let rest = tag.strip_prefix(PREFIX)?.strip_prefix('/')?;
    let (app, release) = rest.split_once('/')?;
    Some((app.parse().ok()?, release.parse().ok()?))
}

/// A release as GitHub lists it. Everything else in there is left alone.
#[derive(Deserialize)]
struct Entry {
    tag_name: String,
    assets: Vec<Asset>,
    /// Not published yet, so its files may not be complete. Only somebody who can write to the
    /// repository gets these.
    #[serde(default)]
    draft: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct Asset {
    /// A number, so it can't lead anywhere else as a part of an address.
    id: u64,
    name: String,
    size: u64,
}

/// What GitHub has under one of our tags.
#[derive(Clone, Debug)]
struct Files {
    assets: Vec<Asset>,
    /// Why it is no release, whatever its record says.
    problem: Option<String>,
}

impl Files {
    fn new(assets: Vec<Asset>) -> Self {
        let mut names = BTreeSet::new();
        let twice = assets.iter().find(|asset| !names.insert(&asset.name));
        let missing = [RECORD, SIGNATURE]
            .into_iter()
            .find(|name| !names.contains(&name.to_string()));
        let problem = if assets.len() > MOST_FILES {
            let count = assets.len();
            Some(format!(
                "it has {count} files on GitHub, and a release has at most {MOST_FILES}"
            ))
        } else if let Some(asset) = twice {
            // Not if it could be anything: a server can put into it what it was sent.
            let is_ours = [RECORD, SIGNATURE].contains(&asset.name.as_str())
                || asset.name.parse::<BlobId>().is_ok();
            let name = if is_ours { &asset.name } else { "…" };
            Some(format!("it has two files with the name `{name}` on GitHub"))
        } else {
            missing.map(|name| format!("it has no file `{name}` on GitHub"))
        };
        Files { assets, problem }
    }

    fn has(&self, blob: &BlobId) -> bool {
        self.assets.iter().any(|asset| asset.name == blob.as_str())
    }
}

/// When to ask again after GitHub said that it was asked too often.
fn rests_until(headers: &HeaderMap, now: Timestamp, least: Duration) -> Timestamp {
    let number =
        |name: &str| -> Option<i64> { headers.get(name)?.to_str().ok()?.trim().parse().ok() };
    let after = number("retry-after").or_else(|| {
        (number("x-ratelimit-remaining") == Some(0))
            .then(|| number("x-ratelimit-reset"))
            .flatten()
            .map(|reset| reset.saturating_sub(now.as_second()))
    });
    // A time that is over, one that is years away and one that isn't said are all possible, also
    // because a clock is wrong.
    let least = i64::try_from(least.as_secs()).unwrap_or(LONGEST_REST);
    let least = least.min(LONGEST_REST);
    let seconds = after.unwrap_or(least).clamp(least, LONGEST_REST);
    now.checked_add(SignedDuration::from_secs(seconds))
        .unwrap_or(now)
}

/// In seconds. GitHub counts by the hour.
const LONGEST_REST: i64 = 60 * 60;

/// Whether a host is an address and no name, in any way of writing that some system reads as one,
/// such as `127.1` or `0x7f000001`.
fn is_number(host: &str) -> bool {
    let last = host.trim_end_matches('.').rsplit('.').next().unwrap_or("");
    let is_hex = |text: &str| text.chars().all(|c| c.is_ascii_hexdigit());
    host.starts_with('[')
        || !last.is_empty() && last.chars().all(|c| c.is_ascii_digit())
        || last.strip_prefix("0x").is_some_and(is_hex)
}

fn is_this_computer(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    host == "localhost" || host.ends_with(".localhost")
}

/// What went wrong with a connection, without the names in a certificate. Those are from whoever
/// answered, or from the address that GitHub gave for a file.
fn own_words(error: &ureq::Error) -> String {
    let text = error.to_string();
    match text.contains("certificate") && (text.contains("valid for") || text.contains('"')) {
        true => "its certificate is for another name".into(),
        false => text,
    }
}

/// Where GitHub hands out a file, if that is an address that may be asked.
fn storage_address(location: Option<&str>, api: &ServerUrl) -> std::result::Result<Uri, String> {
    let location = location.ok_or("without an address")?;
    let plain = location.len() <= LONGEST_ADDRESS && location.chars().all(|c| c.is_ascii_graphic());
    let uri: Option<Uri> = plain.then(|| location.parse().ok()).flatten();
    let uri = uri.ok_or("to an address that can't be read")?;
    let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else {
        return Err("to an address without a host".into());
    };
    if authority.host().is_empty() || authority.as_str().contains('@') {
        return Err("to an address that can't be read".into());
    }
    let host = authority.host().to_ascii_lowercase();
    // For tests, whose GitHub is on this computer.
    let is_test = api.is_loopback() && is_loopback(&host);
    // GitHub names its storage. An address in numbers can be of something on this computer or
    // beside it. A name can still lead there, which isn't looked at: whatever answers needs a
    // certificate for that name, and its files still have to be the signed ones.
    if !is_test && (is_number(&host) || is_this_computer(&host)) {
        return Err("to an address that isn't a public name".into());
    }
    if scheme != "https" && !(scheme == "http" && is_test) {
        return Err("to an address without https".into());
    }
    let port = |uri: &Uri| match (uri.port_u16(), uri.scheme_str()) {
        (Some(port), _) => port,
        (None, Some("http")) => 80,
        _ => 443,
    };
    let own: Option<Uri> = api.as_str().parse().ok();
    if own.is_none_or(|own| own.host() == Some(&host) && port(&own) == port(&uri)) {
        return Err("back to itself".into());
    }
    Ok(uri)
}

/// GitHub as seen for one repository.
pub struct GitHub {
    linked: LinkedRepository,
    /// Has the token.
    store: Store,
    patience: Patience,
    agent: Agent,
    /// Asks for files where GitHub keeps them. Another client, so that whatever the first one
    /// learns to send never goes there.
    storage: Agent,
    /// What was listed last. A release that isn't in here is asked for by its tag.
    listed: Mutex<BTreeMap<(Id, Id), Files>>,
    /// The shortest rest after it was asked too often.
    least_rest: Duration,
}

/// One page of the list of releases.
struct Page {
    /// GitHub's mark for this answer. With it GitHub can say that nothing changed.
    mark: Option<String>,
    tags: BTreeSet<String>,
    ours: Vec<((Id, Id), Vec<Asset>)>,
    /// Whether GitHub has more after it.
    more: bool,
}

impl GitHub {
    pub(crate) fn new(store: &Store, linked: &LinkedRepository, patience: Patience) -> Self {
        GitHub {
            linked: linked.clone(),
            store: store.clone(),
            patience,
            agent: patience.agent(),
            storage: patience.agent(),
            listed: Mutex::default(),
            least_rest: LEAST_REST,
        }
    }

    fn place(&self) -> String {
        match self.linked.api == ServerUrl::github() {
            true => format!("GitHub, {}", self.linked.repository),
            false => format!("{}, {}", self.linked.api, self.linked.repository),
        }
    }

    fn failed(&self, why: impl fmt::Display) -> Error {
        Error::unreachable(format!("{}: {why}", self.place()))
    }

    /// GitHub says the same about a repository that isn't there and one that it won't show.
    fn not_there(&self, has_token: bool) -> Error {
        let name = &self.linked.name;
        match has_token {
            false => Error {
                token_trouble: Some(TokenTrouble::Missing),
                ..self.failed(format!(
                "not found, or private. Look whether the name is right. A private one needs a token, `rampe source token {name}` asks for it"
            ))},
            true => Error {
                login: Some(Login::default()),
                token_trouble: Some(TokenTrouble::NotAllowed),
                ..self.failed(format!(
                    "not found, or the token isn't allowed to read it. Look whether the name is right, and whether the token is for this repository, with the permission Contents: read-only. `rampe source token {name}` sets another one"
                ))
            },
        }
    }

    fn wrong_token(&self) -> Error {
        let name = &self.linked.name;
        Error {
            login: Some(Login::default()),
            token_trouble: Some(TokenTrouble::Refused),
            ..self.failed(format!(
                "it doesn't accept the token. That is wrong, has expired or was taken back. `rampe source token {name}` sets a new one"
            ))
        }
    }

    /// Asks for something below the repository. Returns only an answer that has it, says that it
    /// is `NOT_MODIFIED`, or leads to a file.
    fn ask(&self, path: &str, question: &Question<'_>) -> Result<Response<Body>> {
        let url = format!(
            "{}/repos/{}/{path}",
            self.linked.api, self.linked.repository
        );
        // Before anything is sent. One that can't be used is no reason to ask without it.
        let token = self.store.token_for(&self.linked).map_err(|e| Error {
            login: e.login.clone(),
            token_trouble: e.token_trouble,
            ..self.failed(format!("it wasn't asked: {e}"))
        })?;
        let has_token = token.is_some();
        let mut request = self
            .agent
            .get(url)
            .header(header::ACCEPT, question.accept)
            .header("x-github-api-version", API_VERSION);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, token.header()?);
        }
        if let Some(mark) = question.mark {
            request = request.header(header::IF_NONE_MATCH, mark);
        }
        let mut response = request
            .config()
            .timeout_global(Some(question.time))
            .timeout_recv_response(Some(self.patience.answer))
            .timeout_per_read(Some(self.patience.silence))
            .build()
            .call()
            .map_err(|e| self.failed(own_words(&e)))?;
        match response.status() {
            StatusCode::OK => Ok(response),
            StatusCode::NOT_MODIFIED if question.mark.is_some() => Ok(response),
            StatusCode::NOT_MODIFIED => {
                Err(self.failed("it says that nothing changed, and nothing was known"))
            }
            StatusCode::FOUND | StatusCode::TEMPORARY_REDIRECT if question.is_file() => {
                Ok(response)
            }
            s if s.is_redirection() => Err(self.failed(
                "the repository has another name now, or another owner. That isn't followed. Remove the source and add it again under the new name, if it is still the one that you trust",
            )),
            StatusCode::NOT_FOUND => {
                Err(Error::not_found(format!("{} doesn't have it", self.place())))
            }
            StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => {
                Err(self.said_no(&mut response, has_token))
            }
            StatusCode::UNAUTHORIZED if has_token => Err(self.wrong_token()),
            StatusCode::GONE => Err(self.failed("it answered 410 Gone. If that stays, update Rampe")),
            status => Err(self.failed(format!("it answered {status}"))),
        }
    }

    /// GitHub says with the same numbers that it was asked too often and that something isn't
    /// allowed. Its documentation tells them apart by these headers, and by its words where they
    /// are missing.
    fn said_no(&self, response: &mut Response<Body>, has_token: bool) -> Error {
        #[derive(Deserialize)]
        struct Reason {
            message: String,
        }
        let status = response.status();
        let headers = response.headers().clone();
        let is_zero = |v: &header::HeaderValue| v.as_bytes().trim_ascii() == b"0";
        let too_often = status == StatusCode::TOO_MANY_REQUESTS
            || headers.contains_key(header::RETRY_AFTER)
            || headers.get("x-ratelimit-remaining").is_some_and(is_zero)
            || read_answer(&self.place(), response, REASON_LIMIT)
                .ok()
                .and_then(|body| serde_json::from_slice::<Reason>(&body).ok())
                .is_some_and(|reason| reason.message.to_lowercase().contains("rate limit"));
        if !too_often && has_token {
            let name = &self.linked.name;
            return Error {
                login: Some(Login::default()),
                token_trouble: Some(TokenTrouble::NotAllowed),
                ..self.failed(format!(
                    "it answered {status}, so the token isn't allowed to read this repository. It needs the permission Contents: read-only for it, and an organization may have to approve the token. `rampe source token {name}` sets another one"
                ))
            };
        }
        if !too_often {
            return self.failed(format!("it answered {status}"));
        }
        let who = match has_token {
            true => "by the account of the token",
            false => "from this network",
        };
        let until = rests_until(&headers, files::now(), self.least_rest);
        Error {
            rests_until: Some(until),
            ..self.failed(format!(
                "it was asked too often {who} and wants no question before {}",
                until.strftime("%Y-%m-%d %H:%M:%S UTC")
            ))
        }
    }

    fn json<T: serde::de::DeserializeOwned>(&self, response: &mut Response<Body>) -> Result<T> {
        let bytes = read_answer(&self.place(), response, PAGE_LIMIT)?;
        // The error's own words can have a part of the answer in them.
        serde_json::from_slice(&bytes).map_err(|e| {
            let (line, column) = (e.line(), e.column());
            self.failed(format!(
                "its answer can't be read, from line {line}, column {column} on"
            ))
        })
    }

    /// One page of the list, or nothing if it is still the one with this mark.
    fn page(&self, number: usize, mark: Option<&str>) -> Result<Option<Page>> {
        let path = format!("releases?per_page={PER_PAGE}&page={number}");
        let question = Question {
            mark,
            ..Question::json(&self.patience)
        };
        let has_token = self.store.token_mark(&self.linked.name).is_some();
        let mut response = self.ask(&path, &question).map_err(|e| match e.kind {
            Kind::NotFound => self.not_there(has_token),
            _ => e,
        })?;
        if response.status() == StatusCode::NOT_MODIFIED {
            return Ok(None);
        }
        let text = |name| Some(response.headers().get(name)?.to_str().ok()?.to_owned());
        // It is sent back as it is, and most of what could be in it makes no sense.
        let mark = text(header::ETAG).filter(|mark| mark.len() <= 200);
        // Only whether there is a next page. Its address isn't used.
        let next = text(header::LINK).is_some_and(|links| links.contains("rel=\"next\""));
        let mut entries: Vec<Entry> = self.json(&mut response)?;
        if entries.len() > PER_PAGE {
            return Err(self.failed("it answers with more than was asked for"));
        }
        let is_full = entries.len() == PER_PAGE;
        entries.retain(|entry| !entry.draft);
        Ok(Some(Page {
            mark,
            // A page can have fewer than asked for and not be the last. A full one without a next
            // is the last, or something between here and GitHub has removed that header.
            more: next || is_full,
            tags: entries.iter().map(|e| e.tag_name.clone()).collect(),
            ours: entries
                .into_iter()
                .filter_map(|e| Some((named_by(&e.tag_name)?, e.assets)))
                .collect(),
        }))
    }

    /// The files of a release: as listed, or asked for by its tag.
    fn files(&self, app: &Id, release: &Id) -> Result<Files> {
        let name = (app.clone(), release.clone());
        let listed = self.listed.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(files) = listed.get(&name) {
            return Ok(files.clone());
        }
        drop(listed);
        let path = format!("releases/tags/{PREFIX}%2F{app}%2F{release}");
        match self.ask(&path, &Question::json(&self.patience)) {
            Ok(mut response) => {
                let entry: Entry = self.json(&mut response)?;
                if named_by(&entry.tag_name).as_ref() != Some(&name) {
                    return Err(Error::refused("GitHub answers with another release"));
                }
                Ok(Files::new(entry.assets))
            }
            // Gone, or the whole repository isn't there any more. GitHub's documentation doesn't
            // say either how a tag with a slash has to be written. The list knows all of that.
            Err(e) if e.kind == Kind::NotFound => {
                let mut listing = Listing::default();
                let end = listing.read(self, Instant::now() + LONGEST_LOOK, true)?.end;
                let mut found = listing.releases();
                match (found.remove(&name), end) {
                    (Some(files), _) => Ok(files),
                    (None, End::Complete) => Err(e),
                    (None, End::Stopped(why)) => {
                        let why = format!("{app}/{release} wasn't found: {why}");
                        Err(Error {
                            rests_until: why_rests(&end),
                            ..self.failed(why)
                        })
                    }
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Asks for the bytes of a file from `from` on. GitHub hands it out itself or says where it is.
    fn open(&self, asset: &Asset, from: u64, time: Duration) -> Result<Response<Body>> {
        let question = Question {
            accept: "application/octet-stream",
            mark: None,
            time,
        };
        let response = self.ask(&format!("releases/assets/{}", asset.id), &question)?;
        if response.status() == StatusCode::OK {
            return Ok(response);
        }
        let location = response.headers().get(header::LOCATION);
        let location = location.and_then(|value| value.to_str().ok());
        let address = storage_address(location, &self.linked.api)
            .map_err(|why| self.failed(format!("it sends the question for a file {why}")))?;
        let mut request = self.storage.get(address);
        if from > 0 {
            request = request.header(header::RANGE, format!("bytes={from}-"));
        }
        let response = request
            .config()
            .timeout_global(Some(time))
            .timeout_recv_response(Some(self.patience.answer))
            .timeout_per_read(Some(self.patience.silence))
            .build()
            .call()
            .map_err(|e| self.failed(format!("its storage: {}", own_words(&e))))?;
        match response.status() {
            StatusCode::OK | StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE => {
                Ok(response)
            }
            s if s.is_redirection() => {
                Err(self.failed("its storage redirects elsewhere, which is not followed"))
            }
            status => Err(self.failed(format!("its storage answered {status}"))),
        }
    }

    /// A whole small file, exactly as large as GitHub says.
    fn small(&self, files: &Files, name: &str, limit: u64) -> Result<Vec<u8>> {
        let asset = files.assets.iter().find(|asset| asset.name == name);
        let asset =
            asset.ok_or_else(|| Error::refused(format!("it has no file `{name}` on GitHub")))?;
        if asset.size > limit {
            let message = format!("its `{name}` on GitHub is larger than {limit} bytes");
            return Err(Error::refused(message));
        }
        let mut response = self.open(asset, 0, self.patience.answer)?;
        let bytes = read_answer(&self.place(), &mut response, asset.size)?;
        if response.status() != StatusCode::OK || bytes.len() as u64 != asset.size {
            let message = format!("its `{name}` has another size than GitHub says");
            return Err(Error::refused(message));
        }
        Ok(bytes)
    }
}

/// How something is asked for.
struct Question<'a> {
    accept: &'static str,
    /// Of an earlier answer.
    mark: Option<&'a str>,
    /// For all of the answer.
    time: Duration,
}

impl Question<'_> {
    fn json(patience: &Patience) -> Self {
        Question {
            accept: "application/vnd.github+json",
            mark: None,
            time: patience.answer,
        }
    }

    fn is_file(&self) -> bool {
        self.accept == "application/octet-stream"
    }
}

impl Source for Arc<GitHub> {
    fn releases(&self) -> Result<Vec<(Id, Id)>> {
        let mut listing = Listing::default();
        listing.read(self, Instant::now() + LONGEST_LOOK, true)?;
        Ok(listing.releases().into_keys().collect())
    }

    fn signed_record(&self, app: &Id, release: &Id) -> Result<Unverified> {
        let files = self.files(app, release)?;
        if let Some(problem) = files.problem {
            return Err(Error::refused(problem));
        }
        Ok(Unverified {
            record: self.small(&files, RECORD, RECORD_LIMIT)?,
            signature: self.small(&files, SIGNATURE, SIGNATURE_LIMIT)?,
        })
    }

    fn blob(&self, app: &Id, release: &Id, payload: &Payload, from: u64) -> Result<Box<dyn Read>> {
        let files = self.files(app, release)?;
        if let Some(problem) = files.problem {
            return Err(Error::refused(problem));
        }
        let mut assets = files.assets.iter();
        let asset = assets.find(|asset| asset.name == payload.sha256.as_str());
        let missing = || Error::not_found(format!("{} doesn't have it", self.place()));
        let asset = asset.ok_or_else(missing)?;
        if asset.size != payload.size {
            return Err(Error::refused(format!(
                "GitHub has a file of {} bytes, and there are {} in the signed record",
                asset.size, payload.size
            )));
        }
        let response = self.open(asset, from, self.patience.whole_download(payload.size))?;
        payload_body(&self.place(), response, payload, from)
    }
}

/// Why not everything was read or kept. That is no error: the rest comes with a later look.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "why", rename_all = "kebab-case")]
pub enum Unfinished {
    /// GitHub wants no question before that.
    AskedTooOften {
        until: Timestamp,
    },
    /// The repository has more releases than are read.
    TooMany,
    OutOfTime,
    /// The list changed while it was read, or never comes to an end.
    Unsteady,
    /// Releases are in the list, and GitHub says that their records aren't there.
    Missing,
}

impl fmt::Display for Unfinished {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unfinished::AskedTooOften { until } => write!(
                f,
                "GitHub was asked too often, from this network or by the account of the token. It rests until {}, the rest comes after that",
                until.strftime("%Y-%m-%d %H:%M:%S UTC")
            ),
            Unfinished::TooMany => write!(
                f,
                "only the first {} releases in the repository were read, so nothing counts as gone",
                PAGES * PER_PAGE
            ),
            Unfinished::OutOfTime => {
                f.write_str("it took too long, the rest comes with the next sync")
            }
            Unfinished::Missing => f.write_str(
                "GitHub lists a release and doesn't find its files. It is asked for them again later, and at once with the next `rampe sync`",
            ),
            Unfinished::Unsteady => f.write_str(
                "the list of releases changed while it was read, so nothing counts as gone this time",
            ),
        }
    }
}

/// How far the list was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Complete,
    Stopped(Unfinished),
}

impl End {
    /// Whether the rest of the list is as before if its beginning is.
    fn is_settled(&self) -> bool {
        matches!(self, End::Complete | End::Stopped(Unfinished::TooMany))
    }
}

fn why_rests(end: &End) -> Option<Timestamp> {
    match end {
        End::Stopped(Unfinished::AskedTooOften { until }) => Some(*until),
        _ => None,
    }
}

struct Look {
    end: End,
    /// Whether anything can be different from the last look.
    changed: bool,
}

/// The list of releases as it was read last, with GitHub's marks for each page of it.
#[derive(Default)]
struct Listing {
    pages: Vec<Page>,
    /// How far, if that can be built on.
    last: Option<End>,
}

impl Listing {
    /// Reads the list again. If its first page is as before, the others are only looked at when
    /// somebody wants all of it: there every new release is, and each page is a question.
    ///
    /// Fails only if GitHub can't be reached or says nothing usable.
    fn read(&mut self, github: &GitHub, deadline: Instant, all: bool) -> Result<Look> {
        let last = self.last.take();
        let mut before = std::mem::take(&mut self.pages).into_iter();
        let mut changed = !last.is_some_and(|end| end.is_settled());
        let mut unsteady = false;
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let end = loop {
            let number = self.pages.len() + 1;
            if number > PAGES {
                break End::Stopped(Unfinished::TooMany);
            }
            if Instant::now() > deadline {
                break End::Stopped(Unfinished::OutOfTime);
            }
            let old = before.next();
            let mark = old.as_ref().and_then(|page| page.mark.as_deref());
            let page = match (github.page(number, mark), old) {
                (Ok(Some(page)), _) => {
                    changed = true;
                    page
                }
                (Ok(None), Some(old)) => old,
                (Ok(None), None) => return Err(github.failed("it says that nothing changed")),
                (Err(e), old) => match e.rests_until {
                    Some(until) => {
                        // What was known of the rest is good enough to ask with next time.
                        self.pages.extend(old);
                        self.pages.extend(before);
                        return Ok(Look {
                            end: End::Stopped(Unfinished::AskedTooOften { until }),
                            changed: true,
                        });
                    }
                    None => return Err(e),
                },
            };
            let known = page.tags.iter().filter(|tag| seen.contains(*tag)).count();
            // Something new came in at the top meanwhile. Then something can also have gone, and
            // moved others to a page that was read already.
            unsteady |= known > 0;
            let repeats = known > 0 && known == page.tags.len();
            seen.extend(page.tags.iter().cloned());
            let more = page.more;
            self.pages.push(page);
            if repeats {
                break End::Stopped(Unfinished::Unsteady);
            }
            if !more {
                break End::Complete;
            }
            if let (1, false, false, Some(last)) = (number, changed, all, last) {
                self.pages.extend(before);
                break last;
            }
        };
        let end = match end {
            End::Complete if unsteady => End::Stopped(Unfinished::Unsteady),
            end => end,
        };
        if end == End::Stopped(Unfinished::Unsteady) {
            // The marks would keep it like this.
            for page in &mut self.pages {
                page.mark = None;
            }
        }
        self.last = Some(end);
        Ok(Look { end, changed })
    }

    fn releases(&self) -> BTreeMap<(Id, Id), Files> {
        let mut releases: BTreeMap<(Id, Id), Files> = BTreeMap::new();
        for (name, assets) in self.pages.iter().flat_map(|page| &page.ours) {
            match releases.get_mut(name) {
                None => {
                    releases.insert(name.clone(), Files::new(assets.clone()));
                }
                // The same one, on two pages because the list moved in between.
                Some(files) if files.assets == *assets => {}
                Some(files) => {
                    files.assets.extend(assets.iter().cloned());
                    files.problem = Some("there are two GitHub releases with its tag".into());
                }
            }
        }
        releases
    }
}

/// How long one look may take. Fewer releases than GitHub can have fit into that, and what was
/// kept stays.
const LONGEST_LOOK: Duration = Duration::from_secs(600);

/// GitHub's documentation asks for at least this if it names no time.
const LEAST_REST: Duration = Duration::from_secs(60);

/// How often GitHub is asked, and how much one look may take. Without a token it answers 60
/// questions an hour for everybody behind one address, and a new release takes two. With a token
/// there are thousands for its account. Then it doesn't count either if nothing changed, so each
/// look is at all of the list.
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    pub patience: Patience,
    /// For one look.
    pub time: Duration,
    /// Between two looks.
    pub every: Duration,
    /// Between two looks at all of the list without a token, if its beginning is as before.
    pub all: Duration,
    /// After an error. Doubles with each one, up to `every`.
    pub rest: Duration,
    /// After GitHub didn't accept the token or didn't let it read the repository, or if it can't be
    /// sent. Its documentation asks for a long one after a 404, and refuses good tokens of the same
    /// person too after several bad ones within a short time.
    pub login_rest: Duration,
    /// After GitHub was asked too often, at least. Doubles each time in a row, up to an hour.
    pub least_rest: Duration,
    /// How long a release rests that is in the list and has no files. Doubles each time, up to an
    /// hour.
    pub missing_rest: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Pace {
            patience: Patience::default(),
            time: LONGEST_LOOK,
            every: Duration::from_secs(5 * 60),
            all: Duration::from_secs(60 * 60),
            rest: Duration::from_secs(10),
            login_rest: Duration::from_secs(60 * 60),
            least_rest: LEAST_REST,
            missing_rest: Duration::from_secs(60),
        }
    }
}

/// Releases that are in the list and have no files. Each look would spend a question on each of
/// them, and GitHub counts by the hour.
#[derive(Default)]
struct Missing(BTreeMap<(Id, Id), Rest>);

struct Rest {
    /// As listed then. With other files there is a new reason to ask.
    assets: Vec<Asset>,
    length: Duration,
    until: Instant,
}

impl Missing {
    /// Forgets those that aren't listed any more, or not with the same files.
    fn keep(&mut self, listed: &BTreeMap<(Id, Id), Files>) {
        self.0.retain(|name, rest| {
            let files = listed.get(name);
            files.is_some_and(|files| files.assets == rest.assets)
        });
    }

    fn rests(&self, name: &(Id, Id), now: Instant) -> bool {
        self.0.get(name).is_some_and(|rest| now < rest.until)
    }

    /// It was asked for and isn't there.
    fn add(&mut self, name: (Id, Id), assets: Vec<Asset>, first: Duration, now: Instant) {
        let longest = Duration::from_secs(LONGEST_REST.unsigned_abs());
        let before = self.0.get(&name).map(|rest| rest.length);
        let length = before.map_or(first, |length| length * 2).min(longest);
        let until = now + length;
        let rest = Rest {
            assets,
            length,
            until,
        };
        self.0.insert(name, rest);
    }
}

/// Follows a repository, see [`sync::Follow`](crate::sync::Follow).
pub(crate) struct Follow {
    linked: LinkedRepository,
    /// From the first question on.
    online: Option<Online>,
    listing: Listing,
    pace: Pace,
    /// When the next question is due.
    due: Instant,
    /// Which token the last question was asked with. Another one is a reason to ask at once.
    asked_with: Option<Mark>,
    /// When all of the list was read last.
    all_read: Option<Instant>,
    /// Whether the last look left something for the next one.
    left: bool,
    /// How long to wait after the next error.
    rest: Duration,
    /// How often in a row GitHub said that it was asked too often.
    refusals: u32,
    /// Those that were refused, with their files then. As long as they have the same ones, there
    /// is no reason to spend two questions on each again.
    refused: BTreeMap<(Id, Id), (Vec<Asset>, String)>,
    /// Only here, so that whoever starts anew asks for all of them at once.
    missing: Missing,
    /// GitHub was asked too often and named the time in `due`.
    must_rest: bool,
    /// Somebody wants the next look now, and all of it.
    demanded: bool,
    handle: Handle,
}

struct Online {
    github: Arc<GitHub>,
    source: TrustedSource,
}

impl Follow {
    pub(crate) fn new(linked: LinkedRepository, pace: Pace) -> Self {
        Follow {
            linked,
            online: None,
            listing: Listing::default(),
            pace,
            due: Instant::now(),
            asked_with: None,
            all_read: None,
            left: false,
            rest: pace.rest,
            refusals: 0,
            refused: BTreeMap::new(),
            missing: Missing::default(),
            must_rest: false,
            demanded: false,
            handle: Handle::default(),
        }
    }

    pub(crate) fn answered(&self) -> Option<Timestamp> {
        self.handle.answered()
    }

    pub(crate) fn handle(&self) -> Handle {
        self.handle.clone()
    }

    /// Also returns when GitHub was asked too often: [`Synced::unfinished`] says until when it
    /// rests, and the next call waits for that. And after each look that somebody wanted at once,
    /// so that they hear of its end.
    pub(crate) fn next(&mut self, store: &Store) -> Result<Synced> {
        self.wait_until_due(store)?;
        let online = self.online.take().unwrap_or_else(|| {
            let github = Arc::new(GitHub {
                least_rest: self.pace.least_rest,
                ..GitHub::new(store, &self.linked, self.pace.patience)
            });
            Online {
                source: self.linked.through(&github),
                github,
            }
        });
        let mut result = self.look(store, &online);
        self.online = Some(online);
        match &mut result {
            Ok(_) => self.rest = self.pace.rest,
            Err(e) => {
                let rest = match &mut e.login {
                    // Somebody has to change something, here or on GitHub.
                    Some(login) => {
                        login.asked_with = self.asked_with;
                        self.pace.login_rest
                    }
                    None => {
                        let rest = self.rest;
                        self.rest = (rest * 2).min(self.pace.every);
                        rest
                    }
                };
                self.due = Instant::now() + rest;
                self.must_rest = false;
            }
        }
        result
    }

    /// Waits for the time of the next question, for another token than the last one had, or for
    /// somebody who wants to know now. Nobody can want that before the time that GitHub named.
    fn wait_until_due(&mut self, store: &Store) -> Result<()> {
        let added = self.linked.clone().into();
        loop {
            if self.handle.is_stopped() || !store.still_has_added(&added) {
                return Err(gone(&self.linked.name));
            }
            let token = store.token_mark(&self.linked.name);
            let left = self.due.saturating_duration_since(Instant::now());
            let is_other = token != self.asked_with;
            let may_ask = is_other || left.is_zero();
            self.demanded = self.handle.take_wish() && (may_ask || !self.must_rest);
            if may_ask || self.demanded {
                self.asked_with = token;
                return Ok(());
            }
            // Not all at once: whoever removes the source ends this.
            self.handle.wait(left.min(Duration::from_secs(1)));
        }
    }

    fn look(&mut self, store: &Store, online: &Online) -> Result<Synced> {
        loop {
            let deadline = Instant::now() + self.pace.time;
            let demanded = std::mem::take(&mut self.demanded);
            if demanded {
                self.missing = Missing::default();
            }
            let all = demanded
                || self.asked_with.is_some()
                || self.all_read.is_none_or(|at| at.elapsed() >= self.pace.all);
            let look = self.listing.read(&online.github, deadline, all)?;
            if (all || look.changed) && look.end.is_settled() {
                self.all_read = Some(Instant::now());
            }
            if why_rests(&look.end).is_none() {
                self.handle.has_answered(files::now());
            }
            self.due = Instant::now() + self.pace.every;
            self.must_rest = false;
            if !look.changed && !self.left && !demanded {
                self.refusals = 0;
                self.wait_until_due(store)?;
                continue;
            }
            // Also if that fails half way.
            self.left = true;
            let mut synced = self.keep(store, online, look.end, deadline)?;
            self.left = matches!(
                synced.unfinished,
                Some(
                    Unfinished::AskedTooOften { .. } | Unfinished::OutOfTime | Unfinished::Missing
                )
            );
            self.refusals = match &mut synced.unfinished {
                Some(Unfinished::AskedTooOften { until }) => {
                    // Longer each time if GitHub goes on saying no, as its documentation asks.
                    let now = files::now();
                    let least = self.pace.least_rest * 2u32.saturating_pow(self.refusals);
                    *until = (*until).max(rests_until(&HeaderMap::new(), now, least));
                    let rest = Duration::try_from(until.duration_since(now)).unwrap_or(least);
                    self.due = Instant::now() + rest;
                    self.must_rest = true;
                    (self.refusals + 1).min(6)
                }
                _ => 0,
            };
            return Ok(synced);
        }
    }

    fn keep(
        &mut self,
        store: &Store,
        online: &Online,
        end: End,
        deadline: Instant,
    ) -> Result<Synced> {
        let added = self.linked.clone().into();
        let there = self.listing.releases();
        self.refused.retain(|name, (assets, _)| {
            there.get(name).is_some_and(|files| files.assets == *assets)
        });
        let listed = online.github.listed.lock();
        *listed.unwrap_or_else(PoisonError::into_inner) = there.clone();
        // The documentation names no order for the list. An id starts with its time.
        let names = there.keys().cloned();
        let mut names: Vec<_> = names.collect();
        names.sort_by(|a, b| b.1.cmp(&a.1));
        let mut end = end;
        let mut is_missing = false;
        self.missing.keep(&there);
        let missing = &mut self.missing;
        let first = self.pace.missing_rest;
        let refused = &mut self.refused;
        let source = &online.source;
        let handle = &self.handle;
        let mut denied = None;
        let mut kept = keep_new(store, &added, names.into_iter(), |app, release| {
            if why_rests(&end).is_some() || denied.is_some() {
                return Ok(None);
            }
            // Nobody wants the others any more, and each is two questions.
            if handle.is_stopped() {
                denied = Some(gone(added.name()));
                return Ok(None);
            }
            if Instant::now() > deadline {
                end = End::Stopped(Unfinished::OutOfTime);
                return Ok(None);
            }
            let name = (app.clone(), release.clone());
            if let Some((_, reason)) = refused.get(&name) {
                return Err(Error::refused(reason.clone()));
            }
            if missing.rests(&name, Instant::now()) {
                is_missing = true;
                return Ok(None);
            }
            match source.verified(app, release) {
                // It is the same for all others.
                Err(e) if e.login.is_some() => {
                    denied = Some(e);
                    Ok(None)
                }
                Err(e) if e.rests_until.is_some() => {
                    let until = e.rests_until.unwrap_or_else(files::now);
                    end = End::Stopped(Unfinished::AskedTooOften { until });
                    Ok(None)
                }
                Err(e) if e.kind == Kind::Refused => {
                    if let Some(files) = there.get(&name) {
                        refused.insert(name, (files.assets.clone(), e.message.clone()));
                    }
                    Err(e)
                }
                // The list has it. So it isn't gone, and the list will say nothing new about it.
                Err(e) if e.kind == Kind::NotFound => {
                    is_missing = true;
                    let assets = there.get(&name).map(|files| files.assets.clone());
                    missing.add(name, assets.unwrap_or_default(), first, Instant::now());
                    Ok(None)
                }
                other => other.map(Some),
            }
        })?;
        kept.failed = denied.or(kept.failed);
        // Only the whole list says what isn't in it.
        update_states(
            store,
            &added,
            &kept.known,
            self.listing.last == Some(End::Complete),
            |name, blob| match there.get(name) {
                None => Offered::Nothing,
                Some(files) if blob.is_some_and(|blob| !files.has(blob)) => Offered::Record,
                Some(_) => Offered::Files,
            },
        )?;
        // One error of many. That GitHub wants to be left alone counts more, and the next look
        // meets the error again.
        let mut synced = match why_rests(&end) {
            Some(_) => kept.synced,
            None => kept.done()?,
        };
        synced.unfinished = match end {
            End::Complete => is_missing.then_some(Unfinished::Missing),
            End::Stopped(why) => Some(why),
        };
        Ok(synced)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_certificate_says_no_name() {
        let error = |text: &str| own_words(&ureq::Error::Io(std::io::Error::other(text)));
        for text in [
            "invalid peer certificate: certificate not valid for name \"secret.example.com\"; certificate is only valid for DnsName(\"x\")",
            "invalid peer certificate: certificate not valid for name \"a\"; certificate is not valid for any names (according to its subjectAltName extension) secret",
            "invalid peer certificate: Other(\"secret\")",
        ] {
            assert!(!error(text).contains("secret"), "{}", error(text));
        }
        for text in [
            "invalid peer certificate: UnknownIssuer",
            "Peer disconnected",
        ] {
            assert!(error(text).contains(text));
        }
    }

    #[test]
    fn a_file_is_only_asked_for_where_it_may_be() {
        let github = ServerUrl::github();
        let ask = |to: &str| storage_address(Some(to), &github);
        for good in [
            "https://storage.example.com/a/b?sig=x%2Fy&se=1",
            // A name can lead anywhere, and looks like this.
            "https://10.0.0.1.example.com/a",
            "https://localhost.example.com/a",
            "https://0xcafe.example.com/a",
        ] {
            assert_eq!(ask(good).unwrap().to_string(), good);
        }
        for bad in [
            "http://storage.example.com/a",
            // What a test may do, and GitHub may not.
            "http://127.0.0.1:80/a",
            "http://localhost/a",
            "http://[::1]/a",
            "https://127.0.0.1/a",
            "https://[::1]/a",
            "https://[::]/a",
            "https://[::ffff:10.0.0.1]/a",
            "https://[fe80::1]/a",
            "https://[fd00::1]/a",
            "https://0.0.0.0/a",
            "https://10.0.0.1/a",
            "https://172.16.0.1/a",
            "https://192.168.1.1/a",
            "https://169.254.169.254/a",
            "https://100.64.0.1/a",
            "https://192.168.1.1./a",
            // Other ways to write one, which some systems read.
            "https://127.1/a",
            "https://2130706433/a",
            "https://0x7f000001/a",
            "https://0177.0.0.0x1/a",
            "https://localhost/a",
            "https://LOCALHOST./a",
            "https://apps.localhost/a",
            "https://api.github.com/repos/owner/apps/releases/assets/1",
            "https://API.github.com:443/x",
            "https://api.github.com:443@storage.example.com/a",
            "https://storage.example.com/a b",
            "https://storage.example.com/\u{e4}",
            "storage.example.com",
            "/a",
        ] {
            assert!(ask(bad).is_err(), "{bad}");
        }
        assert!(storage_address(None, &github).is_err());
        let test: ServerUrl = "http://127.0.0.1:7000".parse().unwrap();
        for (to, may) in [
            ("http://127.0.0.1:7001/a", true),
            ("http://127.0.0.1:7000/a", false),
            ("https://10.0.0.1/a", false),
            ("https://[fe80::1]/a", false),
            ("http://storage.example.com/a", false),
        ] {
            assert_eq!(storage_address(Some(to), &test).is_ok(), may, "{to}");
        }
    }

    #[test]
    fn a_missing_release_rests_twice_as_long_each_time() {
        let name = |release: &str| ("demo".parse().unwrap(), release.parse().unwrap());
        let (one, two) = (name("one"), name("two"));
        let files = |size| {
            let id = 1;
            let name = RECORD.to_owned();
            Files::new(vec![Asset { id, name, size }])
        };
        let mut listed = BTreeMap::from([(one.clone(), files(1)), (two.clone(), files(1))]);
        let mut missing = Missing::default();
        let first = Duration::from_secs(60);
        let start = Instant::now();
        let mut now = start;
        assert!(!missing.rests(&one, now));
        let mut asked = 0;
        for minutes in [1, 2, 4, 8, 16, 32, 60, 60, 60] {
            missing.add(one.clone(), listed[&one].assets.clone(), first, now);
            missing.keep(&listed);
            asked += usize::from(now - start < Duration::from_secs(3600));
            // The others are none of its business.
            assert!(!missing.rests(&two, now));
            now += Duration::from_secs(minutes * 60);
            assert!(missing.rests(&one, now - Duration::from_secs(1)));
            assert!(!missing.rests(&one, now), "{minutes}");
        }
        assert_eq!(asked, 6);

        // With other files it is asked for at once, and starts from the beginning.
        missing.add(one.clone(), listed[&one].assets.clone(), first, now);
        assert!(missing.rests(&one, now));
        listed.insert(one.clone(), files(2));
        missing.keep(&listed);
        assert!(!missing.rests(&one, now));
        missing.add(one.clone(), listed[&one].assets.clone(), first, now);
        assert!(!missing.rests(&one, now + first));
        listed.clear();
        missing.keep(&listed);
        assert!(missing.0.is_empty());
    }

    #[test]
    fn a_rest_is_never_longer_than_an_hour() {
        let now = files::now();
        for (least, seconds) in [(60, 60), (1920, 1920), (3840, 3600)] {
            let until = rests_until(&HeaderMap::new(), now, Duration::from_secs(least));
            assert_eq!(until.duration_since(now).as_secs(), seconds);
        }
    }
}
