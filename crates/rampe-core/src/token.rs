//! What reads a private repository on GitHub.
//!
//! A person makes the token there and gives it to one source, and it is a file `tokens/<name>`,
//! mode 0600 in a directory with 0700. The file says for which address and which repository. The
//! token is sent only there, so another source that gets the name later has nothing from it. Its
//! only other way out of a [`Token`] is into that file.
//!
//! The file is as safe as the account: every program that runs as this person can read it, also an
//! app that Rampe starts. So the token should be able to do as little as possible.
//!
//! The text isn't wiped from memory. The client copies it for each question, where nothing could
//! wipe it, and whoever could read this memory can read the file.

use std::fmt;
use std::fs::{self, Permissions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;

use jiff::Timestamp;
use ureq::http::HeaderValue;

use crate::error::{At, Error, Kind, Login, Result, TokenTrouble};
use crate::files;
use crate::link::ServerUrl;
use crate::model::Id;
use crate::repositories::LinkedRepository;
use crate::store::{Store, StoreLock};

/// GitHub's own are shorter, and it says that their length can change.
const LONGEST: usize = 4096;

/// The token, an address and the name of a repository.
const LARGEST_FILE: u64 = 8192;

/// A secret. It can't be printed, written as JSON or compared, so that it gets nowhere by mistake.
pub struct Token(String);

/// Says nothing, so that whatever has a token in it can still have a `Debug`.
impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(hidden)")
    }
}

/// What GitHub's documentation says about a token by how it begins. It has no way to ask what a
/// fine-grained one may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenType {
    /// Can be limited to one repository and to reading. Whether it is, nobody says.
    FineGrained,
    /// A personal access token of the old kind.
    Classic,
    /// Of an app that somebody logged in with, such as `gh`.
    App,
    Unknown,
}

impl TokenType {
    /// The first characters are enough to tell.
    pub fn of(text: &str) -> Self {
        match () {
            () if text.starts_with("github_pat_") => TokenType::FineGrained,
            () if text.starts_with("ghp_") => TokenType::Classic,
            () if text.starts_with("gho_") => TokenType::App,
            () => TokenType::Unknown,
        }
    }

    /// Why somebody should think again about one like that. Nothing if it is as it should be.
    pub fn warning(self) -> Option<&'static str> {
        match self {
            TokenType::FineGrained => None,
            TokenType::Classic => Some(
                "this is a classic token. One that can read a private repository can also write to it, and to all others that you can write to. Use a fine-grained one if you can",
            ),
            TokenType::App => Some(
                "this is the token of an app that you logged in with, such as `gh`. It can do all that you allowed that app, in general more than to read one repository. Use a fine-grained one",
            ),
            TokenType::Unknown => Some(
                "this doesn't begin like a fine-grained personal access token, `github_pat_`, so it may be able to do much more than to read one repository",
            ),
        }
    }
}

/// What somebody needs to know before they give a token away, the same wherever they are asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advice {
    /// Which one it should be.
    pub which: &'static str,
    /// Where GitHub makes one like that. A test's own GitHub has no such page.
    pub page: Option<String>,
    /// Where it is kept, and who can read it there.
    pub kept: String,
}

impl Advice {
    pub fn new(store: &Store, linked: &LinkedRepository) -> Self {
        // Its parameters are in GitHub's documentation. The repository can't be one of them.
        let page = (linked.api == ServerUrl::github()).then(|| {
            let owner = linked.repository.as_str().split('/').next();
            format!(
                "https://github.com/settings/personal-access-tokens/new?name=Rampe&target_name={}&contents=read",
                owner.unwrap_or_default()
            )
        });
        Advice {
            which: "Use a fine-grained personal access token for this one repository, with the permission Contents: read-only and no other, and let it expire. Rampe can't see what a token may do.",
            page,
            kept: format!(
                "It is kept in {}. Other users can't read that. Every program that you start can, also an app that Rampe starts, so the less the token may do, the better.",
                store.token_path(&linked.name).display()
            ),
        }
    }
}

impl Token {
    /// Reads all of it, and leaves out space around the token.
    pub fn read(input: impl Read) -> Result<Self> {
        // Room for some space around it.
        const LIMIT: usize = LONGEST + 1024;
        let mut bytes = Vec::new();
        input
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Error::new(Kind::Io, format!("can't read the token: {e}")))?;
        // Whatever comes after that would be left out without a word.
        if bytes.len() > LIMIT {
            return Err(Error::invalid("that is no token: it is too long"));
        }
        Self::from_bytes(bytes.trim_ascii())
    }

    /// The errors never repeat what is wrong with it.
    fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let bad = |why: &str| Err(Error::invalid(format!("that is no token: {why}")));
        if bytes.is_empty() {
            return bad("there is nothing in it");
        }
        if bytes.len() > LONGEST {
            return bad("it is too long");
        }
        if !bytes.iter().all(u8::is_ascii_graphic) {
            return bad("it has a space in it, or a character that no token has");
        }
        Ok(Token(String::from_utf8_lossy(bytes).into_owned()))
    }

    pub fn is_of(&self) -> TokenType {
        TokenType::of(&self.0)
    }

    /// For a question to the API that the token is for. The client hides such a header where it shows
    /// a question, and what it sends is in no log, see below.
    pub(crate) fn header(&self) -> Result<HeaderValue> {
        let header = HeaderValue::from_str(&format!("Bearer {}", self.0));
        // Not the error's own words.
        let mut header = header.map_err(|_| Error::invalid("the token can't be sent"))?;
        header.set_sensitive(true);
        Ok(header)
    }
}

/// The client's library writes each request as it is into the log at the level `trace`, where no
/// mark on a header helps. Nothing in Rampe has a log. So that nobody adds one and gets tokens in
/// it, `Cargo.toml` takes this level out of every build.
const _: () = assert!(
    !matches!(log::STATIC_MAX_LEVEL, log::LevelFilter::Trace),
    "the log would have tokens in it"
);

/// Which file a token was in. Another one, also with the same token, has another mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mark {
    file: u64,
    changed: (i64, i64),
}

/// What may be said about a token.
#[derive(Clone, Debug)]
pub struct TokenState {
    /// When somebody gave it to the source, if the system knows.
    pub set: Option<Timestamp>,
    /// Why it isn't sent. Then the source isn't asked at all.
    pub problem: Option<String>,
}

impl Store {
    pub(crate) fn token_path(&self, name: &Id) -> PathBuf {
        self.root().join("tokens").join(name.as_str())
    }

    /// The token of this repository. Fails if there is one that can't be used, so that nobody is
    /// told that a repository isn't there when only its token is in the wrong hands.
    pub(crate) fn token_for(&self, linked: &LinkedRepository) -> Result<Option<Token>> {
        let name = &linked.name;
        let path = self.token_path(name);
        let wrong = |e: Error| Error {
            login: Some(Login::default()),
            token_trouble: Some(TokenTrouble::Unusable),
            ..e
        };
        // Also a link to nowhere is something that somebody put there.
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other.at(&path)?,
        };
        let bytes = files::read_private(&path, LARGEST_FILE, "token");
        let bytes = bytes.map_err(|e| match e.kind {
            // It says nothing about the token if a disk fails. That can pass by itself.
            Kind::Io => e,
            _ => wrong(e),
        })?;
        let again = format!(
            "Set one with `rampe source token {name}`, or remove it with `rampe source token {name} --remove`"
        );
        let mut lines = bytes.split(|byte| *byte == b'\n');
        let mut line = || lines.next().unwrap_or_default();
        let (api, repository) = (line(), line());
        let token = Token::from_bytes(line());
        // Whatever else a later Rampe says there could be what limits it.
        let is_all = line().is_empty() && lines.next().is_none();
        let (Ok(token), true) = (token, is_all) else {
            let message = format!("the token in {} can't be read. {again}", path.display());
            return Err(wrong(Error::refused(message)));
        };
        if api != linked.api.as_str().as_bytes()
            || repository != linked.repository.as_str().as_bytes()
        {
            return Err(wrong(Error::refused(format!(
                "the token of `{name}` is for another repository or another address than {} at {}, so it isn't sent. {again}",
                linked.repository, linked.api
            ))));
        }
        Ok(Some(token))
    }

    /// Changes whenever somebody sets a token, removes it or changes who can read it.
    pub(crate) fn token_mark(&self, name: &Id) -> Option<Mark> {
        let meta = fs::metadata(self.token_path(name)).ok()?;
        Some(Mark {
            file: meta.ino(),
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }

    /// Whether this repository has a token, and nothing that is in it.
    pub fn token_state(&self, linked: &LinkedRepository) -> Option<TokenState> {
        let meta = fs::metadata(self.token_path(&linked.name)).ok()?;
        Some(TokenState {
            set: files::modified(&meta),
            problem: self.token_for(linked).err().map(|e| e.message),
        })
    }

    /// Gives a token to a repository, in place of the one that it had. Fails if the source is
    /// another one by now. Nobody is asked whether the token is any good.
    pub fn set_token(&self, linked: &LinkedRepository, token: &Token) -> Result<()> {
        let lock = self.lock_for(&linked.clone().into())?;
        let path = self.token_path(&linked.name);
        let dir = self.root().join("tokens");
        fs::create_dir_all(&dir).at(&dir)?;
        // Also if it was here already, from a copy of the store for example.
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).at(&dir)?;
        let workspace = self.workspace(&lock)?;
        let new = workspace.path("token");
        let text = format!("{}\n{}\n{}\n", linked.api, linked.repository, token.0);
        files::write_private(&new, text.as_bytes())?;
        fs::rename(&new, &path).at(&path)?;
        files::sync_dir(&dir)
    }

    /// Takes the token away from the source with this name, also one that is left of a source that
    /// is gone. Returns whether there was one.
    pub fn remove_token(&self, name: &Id) -> Result<bool> {
        let lock = self.lock()?;
        self.finish_renames(&lock)?;
        self.forget_token(&lock, name)
    }

    pub(crate) fn forget_token(&self, lock: &StoreLock, name: &Id) -> Result<bool> {
        // Whoever crashed while setting one can have left a copy.
        self.sweep(lock)?;
        let path = self.token_path(name);
        match fs::remove_file(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e).at(&path),
            // A power cut must not bring it back.
            Ok(()) => path.parent().map_or(Ok(()), files::sync_dir).map(|()| true),
        }
    }

    /// Removes the tokens of repositories that are gone. An older Rampe removes and renames one
    /// without knowing its token.
    pub(crate) fn forget_lost_tokens(&self, lock: &StoreLock) -> Result<()> {
        // In the middle of it, a token can have its new name already.
        if self.is_renaming() {
            return Ok(());
        }
        for name in files::names(&self.root().join("tokens"))? {
            if let Ok(name) = name.parse()
                && !self.has_repository(&name)?
            {
                self.forget_token(lock, &name)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_text_is_a_token() {
        for good in ["x", " ghp_abc\n", "github_pat_11A_b\r\n", "ghs_1_a.b-c"] {
            let token = Token::read(good.as_bytes()).unwrap();
            assert_eq!(token.0, good.trim());
            assert_eq!(
                format!("{token:?} {token:#?}"),
                "Token(hidden) Token(hidden)"
            );
            let header = token.header().unwrap();
            assert!(!format!("{header:?}").contains(good.trim()));
        }
        let long = "x".repeat(LONGEST + 1);
        // More than is read.
        let hidden = format!("tok{}secret", " ".repeat(6000));
        let lines = format!("tok{}secret", "\n".repeat(6000));
        for bad in [
            "",
            " \n",
            "secret one",
            "secret\nX-More: 1",
            "secr\u{e9}t",
            "a\0b",
            "tok\nsecret",
            "tok\r\n\r\nsecret\n",
            &long,
            &hidden,
            &lines,
        ] {
            let error = Token::read(bad.as_bytes()).unwrap_err();
            assert_eq!(error.kind, Kind::Invalid);
            assert!(!error.message.contains("secr"), "{error}");
        }
    }

    #[test]
    fn a_token_is_known_by_how_it_begins() {
        for (text, is_of) in [
            ("github_pat_1", TokenType::FineGrained),
            ("ghp_1", TokenType::Classic),
            ("gho_1", TokenType::App),
            ("ghs_1", TokenType::Unknown),
            ("0123456789abcdef", TokenType::Unknown),
        ] {
            assert_eq!(Token::read(text.as_bytes()).unwrap().is_of(), is_of);
        }
    }
}
