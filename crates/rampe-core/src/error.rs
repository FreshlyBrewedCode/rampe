use std::fmt;
use std::path::Path;

use jiff::Timestamp;

use crate::project::Aside;
use crate::store::ReleaseRef;
use crate::token::Mark;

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
    pub(crate) token_trouble: Option<TokenTrouble>,
    pub(crate) misfit: Option<Box<Misfit>>,
    pub(crate) aside: Option<Box<Aside>>,
}

/// Why a branch could not be opened with the files of any release, for whoever asks whether to do
/// it anyway. The message names the option for a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Misfit {
    pub file: String,
    pub why: NoFit,
    /// What git calls the files that it is made from.
    pub made_from: Vec<String>,
    /// The one that it is taken from then. Without one it is opened without the file.
    pub nearest: Option<ReleaseRef>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoFit {
    /// This computer knows no release with a build for it.
    Unknown,
    /// There were some, and cleanup has removed their files.
    Expired,
    /// What the file is made from has changes here that nobody has committed.
    Changed,
    /// Each release was made from something else than what the branch has.
    Other,
}

/// What a person could change about the token of a repository after an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenTrouble {
    /// There is none, and GitHub finds no such repository, or doesn't show it.
    Missing,
    /// GitHub doesn't accept it.
    Refused,
    /// GitHub accepts it, and it isn't allowed to read this repository, if there is one.
    NotAllowed,
    /// It can't be used, so nothing was sent.
    Unusable,
}

/// Which token didn't work, for whoever follows a source. Two of these are the same if nobody has
/// changed the token in between. It has nothing of the token itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Login {
    pub(crate) asked_with: Option<Mark>,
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
            token_trouble: None,
            misfit: None,
            aside: None,
        }
    }

    /// Whether it is about the token for a private repository. Then the source isn't asked again
    /// for an hour, but at once when it gets another token.
    pub fn about_token(&self) -> Option<&Login> {
        self.login.as_ref()
    }

    /// If another token, or one at all, could help. Unlike [`about_token`](Error::about_token) this
    /// is also said of a repository without one.
    pub fn token_trouble(&self) -> Option<TokenTrouble> {
        self.token_trouble
    }

    pub fn misfit(&self) -> Option<&Misfit> {
        self.misfit.as_deref()
    }

    /// Changes of the person's that are not in their folder any more although something didn't
    /// work: they were set aside for it, now or by an earlier try. One line of the message is [`aside_text`](crate::project::aside_text) about them.
    pub fn aside(&self) -> Option<&Aside> {
        self.aside.as_deref()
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
