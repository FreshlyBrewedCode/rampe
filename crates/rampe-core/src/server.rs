//! The client of a build server, and what the two say to each other.
//!
//! The server is not trusted: whatever it answers is bounded in size and time here and checked
//! against pinned keys and signed hashes by the callers. `docs/server.md` lists the routes.

use std::io::{self, Read};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ureq::http::{Response, StatusCode, header};
use ureq::{Agent, Body};

use crate::error::{Error, Kind, Result};
use crate::files;
use crate::link::ServerUrl;
use crate::model::{BlobId, Id, Payload};
use crate::release::{RECORD_LIMIT, SIGNATURE_LIMIT, Unverified};
use crate::source::Source;
use crate::store::Store;

/// How long the server holds a question for changes before it answers that there were none.
pub const HOLD: Duration = Duration::from_secs(25);

/// How long a server may take.
#[derive(Clone, Copy, Debug)]
pub struct Patience {
    /// For any answer but a payload, on top of what the server may hold it.
    pub answer: Duration,
    /// Nothing at all arriving for this long ends a download. It can go on later.
    pub silence: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Patience {
            answer: Duration::from_secs(20),
            silence: Duration::from_secs(30),
        }
    }
}

/// A download slower than this on average ends too, so that a trickle can't hold it for ever.
const SLOWEST: u64 = 20_000;

const OFFER_LIMIT: u64 = 4 * 1024 * 1024;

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
        let config = Agent::config_builder()
            .user_agent("rampe")
            .http_status_as_error(false)
            // A redirect could lead anywhere, and a build server has no reason to send one.
            .max_redirects(0)
            // A tailnet can't be reached through one.
            .proxy(None)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(patience.answer))
            .build();
        let agent = config.new_agent();
        BuildServer {
            url,
            patience,
            agent,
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
            s if s.is_redirection() => self.failed("it redirects elsewhere, which is not followed"),
            _ => self.failed(format!("it answered {status}")),
        })
    }

    /// Reads a whole small answer.
    fn small(&self, response: &mut Response<Body>, limit: u64) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut body = response.body_mut().as_reader().take(limit + 1);
        body.read_to_end(&mut bytes).map_err(|e| self.failed(e))?;
        if bytes.len() as u64 > limit {
            let message = format!("{}: its answer is larger than {limit} bytes", self.url);
            return Err(Error::refused(message));
        }
        Ok(bytes)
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
            return Ok(None);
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

    fn blob(&self, payload: &Payload, from: u64) -> Result<Box<dyn Read>> {
        let Payload { sha256, size, .. } = payload;
        let mut request = self.agent.get(format!("{}/v1/blobs/{sha256}", self.url));
        if from > 0 {
            request = request.header(header::RANGE, format!("bytes={from}-"));
        }
        let response = request
            .config()
            .timeout_global(Some(Duration::from_secs(600 + size / SLOWEST)))
            .timeout_per_read(Some(self.patience.silence))
            .build()
            .call()
            .map_err(|e| self.failed(e))?;
        let good = [
            StatusCode::OK,
            StatusCode::PARTIAL_CONTENT,
            StatusCode::RANGE_NOT_SATISFIABLE,
        ];
        let response = self.expect(response, &good)?;
        let text = |name| response.headers().get(name).and_then(|v| v.to_str().ok());
        // Tells a file of another size before any of it is downloaded.
        let whole = response.status() == StatusCode::OK;
        let as_signed = match whole {
            true => text(header::CONTENT_LENGTH).is_none_or(|length| length == size.to_string()),
            false => {
                let last = size.saturating_sub(1);
                text(header::CONTENT_RANGE) == Some(&format!("bytes {from}-{last}/{size}"))
            }
        };
        if !as_signed {
            return Err(Error::new(
                Kind::Refused,
                format!(
                    "{} has a file of another size than the {size} bytes in the signed record",
                    self.url
                ),
            ));
        }
        let mut body = response.into_body().into_reader();
        if whole {
            // It doesn't know ranges. What is there already passes by unused.
            io::copy(&mut (&mut body).take(from), &mut io::sink()).map_err(|e| self.failed(e))?;
        }
        Ok(Box::new(body))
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
