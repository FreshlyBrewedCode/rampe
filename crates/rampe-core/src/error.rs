use std::fmt;
use std::path::Path;

use jiff::Timestamp;

pub type Result<T> = std::result::Result<T, Error>;

/// What went wrong, coarse enough to act on. The CLI maps each kind to an exit code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The manifest or an argument is wrong.
    Invalid,
    /// No such app, release, run, action, variant or key.
    NotFound,
    /// A signature, hash or archive failed its check.
    Refused,
    /// Genuine, but it can't run here: no build for this platform, or its files expired.
    Unavailable,
    /// Something is using it right now, or it is pinned.
    Busy,
    /// A build command failed.
    BuildFailed,
    /// A build server didn't answer, or not in a usable way.
    Unreachable,
    /// What was waited for didn't happen in time.
    Timeout,
    /// The operating system said no.
    Io,
}

impl Kind {
    const ALL: [Kind; 9] = [
        Kind::Invalid,
        Kind::NotFound,
        Kind::Refused,
        Kind::Unavailable,
        Kind::Busy,
        Kind::BuildFailed,
        Kind::Unreachable,
        Kind::Timeout,
        Kind::Io,
    ];

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Invalid => "invalid",
            Kind::NotFound => "not-found",
            Kind::Refused => "refused",
            Kind::Unavailable => "unavailable",
            Kind::Busy => "busy",
            Kind::BuildFailed => "build-failed",
            Kind::Unreachable => "unreachable",
            Kind::Timeout => "timeout",
            Kind::Io => "io",
        }
    }
}

/// An error whose message says what to do about it.
#[derive(Clone, Debug)]
pub struct Error {
    pub kind: Kind,
    pub message: String,
    /// A build server is there and only this one request went wrong in it. So this says nothing
    /// about the next request.
    pub(crate) answered: bool,
    /// GitHub was asked too often, and wants to be left alone until then.
    pub(crate) rests_until: Option<Timestamp>,
    /// GitHub doesn't let this token in, or it can't be sent at all.
    pub(crate) login: Option<Login>,
}

/// What asking again can change about a login that didn't work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Login {
    /// Nothing, until there is another token.
    Wrong,
    /// Somebody may let the token in later. GitHub doesn't say which it is.
    NotAllowed,
}

impl Error {
    pub fn new(kind: Kind, message: impl Into<String>) -> Self {
        let message = message.into();
        Error {
            kind,
            message,
            answered: false,
            rests_until: None,
            login: None,
        }
    }

    /// Whether it is about the token for a private repository. Then the source isn't asked again
    /// for a long time, but at once when it gets another token.
    pub fn is_about_token(&self) -> bool {
        self.login.is_some()
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(Kind::Invalid, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(Kind::NotFound, message)
    }

    pub fn refused(message: impl Into<String>) -> Self {
        Self::new(Kind::Refused, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(Kind::Unavailable, message)
    }

    pub fn unreachable(message: impl Into<String>) -> Self {
        Self::new(Kind::Unreachable, message)
    }

    pub fn busy(message: impl Into<String>) -> Self {
        Self::new(Kind::Busy, message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// Names the file in an I/O error, which `std` doesn't.
pub(crate) trait At<T> {
    fn at(self, path: &Path) -> Result<T>;
}

impl<T> At<T> for std::io::Result<T> {
    fn at(self, path: &Path) -> Result<T> {
        self.map_err(|e| Error::new(Kind::Io, format!("{}: {e}", path.display())))
    }
}
