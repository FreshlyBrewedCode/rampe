//! Where the repository of a project is.

use std::fmt;
use std::fs;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{At, Error, Result};
use crate::model::{Id, is_deceptive};

/// The address of a git repository: `https`, `ssh` in both spellings, or a directory on this
/// computer. Git knows more, and some of those are commands that it runs: `ext::sh -c …` is one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Address(String);

/// For `GIT_ALLOW_PROTOCOL`. The person's own configuration can turn an address into another one,
/// and that one doesn't start a program either.
pub(super) const PROTOCOLS: &str = "https:ssh:file";

const LONGEST: usize = 2000;

impl Address {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// What to call a project from there if nobody says.
    pub fn name(&self) -> Result<Id> {
        let last = self.0.trim_end_matches('/');
        let last = last.rsplit(['/', ':']).next().unwrap_or_default();
        let last = last.strip_suffix(".git").unwrap_or(last);
        let name = last.to_ascii_lowercase().replace(['.', '_', ' '], "-");
        name.trim_matches('-').parse().map_err(|_| {
            Error::invalid("the last part of the address is no name for a project, choose one with --name: 1 to 64 of `a-z`, `0-9` and `-`")
        })
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<Address> for String {
    fn from(address: Address) -> Self {
        address.0
    }
}

impl TryFrom<String> for Address {
    type Error = Error;
    fn try_from(text: String) -> Result<Self> {
        text.parse()
    }
}

/// None of these repeats the address. It can have a password in it.
fn bad(what: &str) -> Error {
    Error::invalid(format!(
        "{what}. It is `https://…`, `ssh://…` or `git@host:path`, or a directory on this computer"
    ))
}

fn is_host(host: &str) -> bool {
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let allowed = |c: char| c.is_ascii_alphanumeric() || "-._:%".contains(c);
    // One that starts with `-` would be an option for ssh.
    !host.is_empty() && !host.starts_with('-') && host.chars().all(allowed)
}

fn is_user(user: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "-._".contains(c);
    !user.is_empty() && !user.starts_with('-') && user.chars().all(allowed)
}

fn has_password(login: &str) -> bool {
    login.contains(':') || login.to_ascii_lowercase().contains("%3a")
}

const PASSWORD: &str = "there is a password in this address, and Rampe keeps none. Leave it out, git asks what you have set up for it, such as the keychain";

impl FromStr for Address {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        if text.is_empty() || text.len() > LONGEST {
            return Err(bad("this is no address of a git repository"));
        }
        if text.starts_with('-') {
            return Err(bad("an address can't start with `-`"));
        }
        if text.chars().any(is_deceptive) {
            return Err(bad(
                "this address has characters that change how text is shown",
            ));
        }
        if text.starts_with('/') {
            return Ok(Address(text.to_owned()));
        }
        if text.chars().any(char::is_whitespace) {
            return Err(bad("this address has a space in it"));
        }
        let Some((scheme, rest)) = text.split_once("://") else {
            // `ext::command` has nothing in front of its second colon.
            let (host, path) = text.split_once(':').ok_or_else(|| {
                bad("this is no address of a git repository, and no directory on this computer")
            })?;
            let (user, host) = match host.rsplit_once('@') {
                Some((user, host)) => (Some(user), host),
                None => (None, host),
            };
            if path.starts_with(':') {
                return Err(bad("this address would start a program"));
            }
            // An address of IPv6 has colons too, and works in the other spelling.
            if !is_host(host)
                || user.is_some_and(|user| !is_user(user))
                || path.is_empty()
                || path.starts_with('-')
            {
                return Err(bad("this is no address of a git repository"));
            }
            return Ok(Address(text.to_owned()));
        };
        if scheme.contains(':') {
            return Err(bad("this address would start a program"));
        }
        let (place, path) = rest.split_once('/').unwrap_or((rest, ""));
        let (login, host) = match place.rsplit_once('@') {
            Some((login, host)) => (Some(login), host),
            None => (None, place),
        };
        match scheme {
            // A name alone can be a token as well.
            "https" if login.is_some_and(has_password) => return Err(bad(PASSWORD)),
            "https" if login.is_some() => {
                return Err(bad(
                    "there is a login in this address, which can be a token. Leave it out, git asks what you have set up for it, such as the keychain",
                ));
            }
            "ssh" if login.is_some_and(has_password) => return Err(bad(PASSWORD)),
            "https" | "ssh" => {}
            "http" | "git" => {
                return Err(bad(
                    "whoever is on the way could change what comes from this address, and it would run here",
                ));
            }
            _ => return Err(bad("this is an address of a kind that Rampe doesn't take")),
        }
        if !is_host(host) || login.is_some_and(|user| !is_user(user)) || path.is_empty() {
            return Err(bad("this is no address of a git repository"));
        }
        Ok(Address(text.to_owned()))
    }
}

impl Address {
    /// The address that somebody typed. A directory can be given from the current one.
    pub fn typed(text: &str) -> Result<Self> {
        let path = Path::new(text);
        // Never one that starts like an option, whatever is there.
        if text.starts_with('-') || !path.is_dir() {
            return text.parse();
        }
        let path = fs::canonicalize(path).at(path)?;
        let path = path.to_str();
        path.ok_or_else(|| bad("the name of this directory is no text"))?
            .parse()
    }
}

/// Git's words, without the login of any address in them.
pub(super) fn masked(text: &str) -> String {
    let mut masked = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("://") {
        let (before, after) = rest.split_at(start + 3);
        masked.push_str(before);
        let ends = |c: char| c.is_whitespace() || "/'\"?#<>`".contains(c);
        let place = &after[..after.find(ends).unwrap_or(after.len())];
        let is_ssh = before.ends_with("ssh://");
        rest = after;
        if let Some((login, _)) = place.rsplit_once('@')
            && !(is_ssh && !has_password(login))
        {
            masked.push('…');
            rest = &after[login.len()..];
        }
    }
    masked + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_what_people_have() {
        for (text, name) in [
            ("https://github.com/someone/Some.Game.git", "some-game"),
            ("https://git.example.com:8443/a/b/", "b"),
            ("ssh://git@example.com:2222/a/b.git", "b"),
            ("ssh://example.com/~/b", "b"),
            ("git@example.com:someone/game.git", "game"),
            ("example.com:game", "game"),
            ("/srv/git/my_game.git", "my-game"),
            ("/srv/with space/game", "game"),
        ] {
            let address: Address = text.parse().unwrap();
            assert_eq!(address.as_str(), text);
            assert_eq!(address.name().unwrap().as_str(), name, "{text}");
        }
        assert!(
            "https://example.com/ü"
                .parse::<Address>()
                .unwrap()
                .name()
                .is_err()
        );
    }

    #[test]
    fn refuses_what_starts_a_program_or_could() {
        for text in [
            "ext::sh -c touch% /tmp/x",
            "ext::sh",
            "ext::https://example.com/x",
            "fd::17",
            "https::https://example.com/x",
            "helper::x",
            "git@ext::x",
            "-u",
            "--upload-pack=touch /tmp/x",
            "-oProxyCommand=x:y",
            "ssh://-oProxyCommand=x/y",
            "ssh://git@-oProxyCommand=x/y",
            "ssh://-x@example.com/y",
            "git@-oProxyCommand=x:y",
            "-x@example.com:y",
            "example.com:-x",
            "http://example.com/x",
            "git://example.com/x",
            "file:///srv/git",
            "ftp://example.com/x",
            "HTTPS://example.com/x",
            "https://example.com",
            "https:///x",
            "ssh:///x",
            "https://exa mple.com/x",
            "https://example.com/x\n",
            "https://example.com/\u{202e}x",
            "example.com",
            "relative/path",
            "example.com:",
            ":x",
            "",
        ] {
            let error = text.parse::<Address>().expect_err(text);
            assert_eq!(error.kind, crate::Kind::Invalid);
        }
        assert!("x".repeat(3000).parse::<Address>().is_err());
    }

    #[test]
    fn a_login_is_refused_and_not_repeated() {
        for text in [
            "https://me:hunter2@example.com/x",
            "https://hunter2@example.com/x",
            "https://me%3Ahunter2@example.com/x",
            "ssh://me:hunter2@example.com/x",
            "http://me:hunter2@example.com/x",
            "ftp://me:hunter2@example.com/x",
            "me:hunter2@example.com:x y",
        ] {
            let error = text.parse::<Address>().expect_err(text);
            assert!(!error.message.contains("hunter2"), "{error}");
        }
    }

    #[test]
    fn logins_in_what_git_says_are_masked() {
        for (text, expected) in [
            (
                "fatal: unable to access 'https://me:hunter2@example.com/x/': no",
                "fatal: unable to access 'https://…@example.com/x/': no",
            ),
            (
                "https://hunter2@a.example https://b.example/@x http://a:b@c:d@e",
                "https://…@a.example https://b.example/@x http://…@e",
            ),
            ("ssh://git@example.com/x", "ssh://git@example.com/x"),
            ("ssh://git:pw@example.com/x", "ssh://…@example.com/x"),
            ("git@example.com: denied", "git@example.com: denied"),
            ("://", "://"),
        ] {
            assert_eq!(masked(text), expected);
        }
    }
}
