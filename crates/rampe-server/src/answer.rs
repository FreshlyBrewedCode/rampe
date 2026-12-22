//! Responses: bytes, a part of a file, or a refusal.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::pin::Pin;
use std::task::{Context, Poll};

use hyper::body::{Bytes, Frame, SizeHint};
use hyper::header::{self, HeaderName, HeaderValue};
use hyper::{Response, StatusCode};
use rampe_core::server::{ErrorAnswer, ErrorText};
use rampe_core::{Error, Kind};

pub type Answer = Response<Body>;

pub enum Body {
    Bytes(Bytes),
    /// What is left to send of a file, from its current position.
    File {
        file: File,
        left: u64,
    },
}

const PIECE: u64 = 64 * 1024;

impl hyper::body::Body for Body {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        Poll::Ready(match self.get_mut() {
            Body::Bytes(bytes) if bytes.is_empty() => None,
            Body::Bytes(bytes) => Some(Ok(Frame::data(std::mem::take(bytes)))),
            Body::File { left: 0, .. } => None,
            // Blocks, but for less time than handing it to another thread would take.
            Body::File { file, left } => {
                let mut piece = Vec::new();
                match file.take(PIECE.min(*left)).read_to_end(&mut piece) {
                    Ok(0) => Some(Err(io::ErrorKind::UnexpectedEof.into())),
                    Ok(read) => {
                        *left -= read as u64;
                        Some(Ok(Frame::data(piece.into())))
                    }
                    Err(e) => Some(Err(e)),
                }
            }
        })
    }

    fn is_end_stream(&self) -> bool {
        self.size_hint().exact() == Some(0)
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(match self {
            Body::Bytes(bytes) => bytes.len() as u64,
            Body::File { left, .. } => *left,
        })
    }
}

/// Browsers must not guess types, run anything, show it in a frame or give it to other sites.
const ALWAYS: [(HeaderName, &str); 6] = [
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
    ),
    (header::REFERRER_POLICY, "no-referrer"),
    (header::CACHE_CONTROL, "no-store"),
    (header::X_FRAME_OPTIONS, "DENY"),
    (
        HeaderName::from_static("cross-origin-resource-policy"),
        "same-origin",
    ),
];

pub fn answer(status: StatusCode, content_type: &'static str, body: Body) -> Answer {
    let mut answer = Response::new(body);
    *answer.status_mut() = status;
    let headers = answer.headers_mut();
    for (name, value) in ALWAYS {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    answer
}

pub fn ok(content_type: &'static str, bytes: impl Into<Bytes>) -> Answer {
    answer(StatusCode::OK, content_type, Body::Bytes(bytes.into()))
}

pub fn json(value: &impl serde::Serialize) -> Result<Answer, Refusal> {
    let bytes = serde_json::to_vec(value).map_err(|_| Refusal::broken())?;
    Ok(ok("application/json", bytes))
}

/// A request that isn't answered as wished, and what to say.
#[derive(Debug)]
pub struct Refusal {
    status: StatusCode,
    message: String,
    /// Said as JSON, for launchers.
    kind: Option<Kind>,
}

impl Refusal {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        let message = message.into();
        let kind = None;
        Refusal {
            status,
            message,
            kind,
        }
    }

    /// Why something wasn't changed.
    pub fn change(error: &Error) -> Self {
        let status = match error.kind {
            Kind::NotFound => StatusCode::NOT_FOUND,
            Kind::Busy => StatusCode::CONFLICT,
            Kind::Invalid | Kind::Refused => StatusCode::BAD_REQUEST,
            _ => {
                eprintln!("error: {error}");
                return Self::broken();
            }
        };
        Refusal {
            status,
            message: error.message.clone(),
            kind: Some(error.kind),
        }
    }

    pub fn forbidden(why: String) -> Self {
        Self::new(StatusCode::FORBIDDEN, why)
    }

    /// A change that this server knows and that its owner didn't allow. As JSON, unlike what a
    /// server says that doesn't know the change, or that doesn't answer the login.
    pub fn not_allowed(why: &str) -> Self {
        let kind = Some(Kind::Refused);
        Refusal {
            kind,
            ..Self::new(StatusCode::FORBIDDEN, why)
        }
    }

    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "There is nothing here.")
    }

    pub fn broken() -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "The server failed.")
    }

    pub fn into_answer(self) -> Answer {
        if let Some(kind) = self.kind {
            let kind = kind.name().to_owned();
            let message = self.message;
            let error = ErrorText { kind, message };
            return match json(&ErrorAnswer { error }) {
                Ok(mut answer) => {
                    *answer.status_mut() = self.status;
                    answer
                }
                Err(broken) => broken.into_answer(),
            };
        }
        let text = self.message + "\n";
        let mut answer = answer(
            self.status,
            "text/plain; charset=utf-8",
            Body::Bytes(text.into()),
        );
        if self.status == StatusCode::METHOD_NOT_ALLOWED {
            let methods = HeaderValue::from_static("GET, HEAD, POST");
            answer.headers_mut().insert(header::ALLOW, methods);
        }
        answer
    }
}

impl From<Error> for Refusal {
    fn from(error: Error) -> Self {
        if error.kind == Kind::NotFound {
            return Self::not_found();
        }
        // The details name paths of this machine, so they stay here.
        eprintln!("error: {error}");
        Self::broken()
    }
}

/// What a `Range` header asks of a file.
#[derive(Debug, PartialEq, Eq)]
enum Range {
    Whole,
    /// The first and the last byte.
    Part(u64, u64),
    Outside,
}

/// Understands one range. Anything else gets the whole file, which the standard allows.
fn parse_range(range: Option<&HeaderValue>, size: u64) -> Range {
    let range = range.and_then(|range| range.to_str().ok()?.strip_prefix("bytes="));
    let Some((first, last)) = range.and_then(|range| range.split_once('-')) else {
        return Range::Whole;
    };
    // `parse` alone would take a `+` too.
    let number = |text: &str| match text.bytes().all(|b| b.is_ascii_digit()) {
        true => text.parse::<u64>().ok(),
        false => None,
    };
    let (first, last) = match (first, last, number(first), number(last)) {
        ("", _, _, Some(length)) => (size.saturating_sub(length), u64::MAX),
        (_, "", Some(first), _) => (first, u64::MAX),
        (_, _, Some(first), Some(last)) if first <= last => (first, last),
        _ => return Range::Whole,
    };
    match first < size {
        true => Range::Part(first, last.min(size - 1)),
        false => Range::Outside,
    }
}

/// A payload file, or the part of it that was asked for.
pub fn file(mut file: File, range: Option<&HeaderValue>) -> Result<Answer, Refusal> {
    let broken = |_: io::Error| Refusal::broken();
    let size = file.metadata().map_err(broken)?.len();
    let (status, first, left) = match parse_range(range, size) {
        Range::Whole => (StatusCode::OK, 0, size),
        Range::Part(first, last) => (StatusCode::PARTIAL_CONTENT, first, last - first + 1),
        Range::Outside => (StatusCode::RANGE_NOT_SATISFIABLE, 0, 0),
    };
    file.seek(SeekFrom::Start(first)).map_err(broken)?;
    let body = Body::File { file, left };
    let mut answer = answer(status, "application/octet-stream", body);
    let part = match status {
        StatusCode::PARTIAL_CONTENT => Some(format!("bytes {first}-{}/{size}", first + left - 1)),
        StatusCode::RANGE_NOT_SATISFIABLE => Some(format!("bytes */{size}")),
        _ => None,
    };
    let headers = answer.headers_mut();
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(part) = part.and_then(|part| part.parse().ok()) {
        headers.insert(header::CONTENT_RANGE, part);
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        let parse =
            |text: &'static str, size| parse_range(Some(&HeaderValue::from_static(text)), size);
        use Range::*;
        assert_eq!(parse_range(None, 10), Whole);
        for (text, expected) in [
            ("bytes=0-", Part(0, 9)),
            ("bytes=3-", Part(3, 9)),
            ("bytes=3-5", Part(3, 5)),
            ("bytes=3-9999999999999", Part(3, 9)),
            ("bytes=9-9", Part(9, 9)),
            ("bytes=-3", Part(7, 9)),
            ("bytes=-30", Part(0, 9)),
            ("bytes=10-", Outside),
            ("bytes=-0", Outside),
            // Not understood, so the whole file.
            ("bytes=0-1,4-5", Whole),
            ("bytes=5-3", Whole),
            ("bytes=a-b", Whole),
            ("bytes=3-b", Whole),
            ("bytes=+3-", Whole),
            ("bytes=-", Whole),
            ("bytes=99999999999999999999-", Whole),
            ("lines=1-2", Whole),
            ("", Whole),
        ] {
            assert_eq!(parse(text, 10), expected, "{text}");
        }
        assert_eq!(parse("bytes=0-", 0), Outside);
    }
}
