//! Addresses: where a server is, and the `rampe://` links that lead into the launcher.
//!
//! A link never starts anything. The most it can do is ask a person something.

use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;

use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use ureq::http::Uri;

use crate::error::{Error, Result};
use crate::github::Repository;
use crate::keys::PublicKey;
use crate::model::Id;

/// The address of a build server: `https://host` or `https://host:port`, and nothing after it.
/// Plain `http` only on this computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServerUrl(String);

impl ServerUrl {
    /// No host name is longer, see RFC 1035.
    pub const LONGEST_HOST: usize = 253;

    /// Where GitHub answers programs.
    pub fn github() -> Self {
        ServerUrl("https://api.github.com".into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The host, and the port if one was given.
    pub fn authority(&self) -> &str {
        self.0.split_once("://").map_or("", |(_, rest)| rest)
    }

    pub fn is_https(&self) -> bool {
        self.0.starts_with("https:")
    }

    /// Whether it leads to the computer that asks, whichever that is.
    pub fn is_loopback(&self) -> bool {
        let authority = self.authority();
        let port = authority
            .rfind(':')
            .filter(|at| !authority[*at..].contains(']'));
        is_loopback(&authority[..port.unwrap_or(authority.len())])
    }

    /// A name for the source: the first part of the host name, if that is one.
    pub fn suggested_name(&self) -> Option<Id> {
        let label = self.authority().split([':', '.']).next()?;
        // An IP address starts with a number, and says nothing about whose it is.
        label.parse().ok().filter(|_| label.parse::<u8>().is_err())
    }
}

pub(crate) fn is_loopback(host: &str) -> bool {
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>();
    host == "localhost" || ip.is_ok_and(|ip| ip.is_loopback())
}

/// Refuses an address with a login in it, such as `https://name:token@host`, without a word of it.
pub(crate) fn check_no_login(text: &str) -> Result<()> {
    match text.contains('@') || text.contains("%40") {
        false => Ok(()),
        true => Err(Error::invalid(
            "there is a login in that address, so it isn't repeated here. Rampe takes none. If there was a token or a password in it, take that back: other programs could see it, and the shell writes it down",
        )),
    }
}

impl FromStr for ServerUrl {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        check_no_login(text)?;
        let bad = |why: &str| {
            let text = text.escape_debug();
            Error::invalid(format!("`{text}` is not the address of a server: {why}"))
        };
        // Nor is an address with one, its scheme and its port. The error leaves it out: it would
        // fill the screen of whoever has to decide about it.
        let too_long = || {
            let most = Self::LONGEST_HOST;
            Error::invalid(format!(
                "the address of the server is too long: a host name has at most {most} characters"
            ))
        };
        if text.len() > Self::LONGEST_HOST + "https://:65535/".len() {
            return Err(too_long());
        }
        let plain = |c: char| c.is_ascii_alphanumeric() || ".-:[]/".contains(c);
        let uri: Uri = match text.chars().all(plain) {
            true => text.parse().map_err(|_| bad("it can't be read"))?,
            false => return Err(bad("expected https://host or https://host:port")),
        };
        let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else {
            return Err(bad("it must start with https://"));
        };
        if authority.host().is_empty() || !matches!(uri.path(), "" | "/") {
            return Err(bad("expected https://host or https://host:port"));
        }
        let (host, port) = authority.as_str().split_at(authority.host().len());
        if host.len() > Self::LONGEST_HOST {
            return Err(too_long());
        }
        let host = host.to_ascii_lowercase();
        let is_port = |port: &str| port.parse::<u16>().is_ok_and(|port| port > 0);
        if !port.is_empty() && !port.strip_prefix(':').is_some_and(is_port) {
            return Err(bad("the port is not one"));
        }
        match scheme {
            "https" => {}
            "http" if is_loopback(&host) => {}
            _ => return Err(bad("only https is accepted, except on this computer")),
        }
        Ok(ServerUrl(format!("{scheme}://{host}{port}")))
    }
}

impl TryFrom<String> for ServerUrl {
    type Error = Error;
    fn try_from(text: String) -> Result<Self> {
        text.parse()
    }
}

impl From<ServerUrl> for String {
    fn from(url: ServerUrl) -> String {
        url.0
    }
}

impl fmt::Display for ServerUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a `rampe://` link says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// `rampe://source?url=…&key=…&name=…` invites to add a build server. It carries the whole
    /// key, so the key never comes from the server it is meant to check.
    Source {
        url: ServerUrl,
        key: PublicKey,
        name: Id,
    },
    /// `rampe://source?repository=OWNER/REPO&key=…&name=…` invites to trust the signed releases in
    /// a GitHub repository.
    Repository {
        repository: Repository,
        key: PublicKey,
        name: Id,
    },
    /// `rampe://release?key=…&app=…&release=…` shows a release. The key's fingerprint says which
    /// source it is from, because every launcher names its sources itself.
    Release { key: String, app: Id, release: Id },
}

/// Room for the longest host name, a key and a name, even if each character is encoded.
const LONGEST_LINK: usize = 2000;

/// Leaves `:` and `/` alone, so that people can still read an address.
const ENCODED: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'&')
    .add(b'\'')
    .add(b'+')
    .add(b'<')
    .add(b'=')
    .add(b'>')
    .add(b'?')
    .add(b'`');

impl fmt::Display for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let encode = |text: &str| utf8_percent_encode(text, ENCODED).to_string();
        match self {
            Link::Source { url, key, name } => {
                let (url, key) = (encode(url.as_str()), encode(&key.to_string()));
                write!(f, "rampe://source?url={url}&key={key}&name={name}")
            }
            Link::Repository {
                repository,
                key,
                name,
            } => {
                let (repository, key) = (encode(repository.as_str()), encode(&key.to_string()));
                write!(
                    f,
                    "rampe://source?repository={repository}&key={key}&name={name}"
                )
            }
            Link::Release { key, app, release } => {
                let key = encode(key);
                write!(f, "rampe://release?key={key}&app={app}&release={release}")
            }
        }
    }
}

fn has_part(query: &str, name: &str) -> bool {
    let mut names = query.split('&').map(|pair| pair.split('=').next());
    names.any(|part| part == Some(name))
}

/// The values of exactly the parameters `names`, each given once.
fn parameters<const N: usize>(query: &str, names: [&str; N]) -> Result<[String; N]> {
    let mut found = [const { None }; N];
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let shown = name.escape_debug();
        let Some(index) = names.iter().position(|n| *n == name) else {
            return Err(Error::invalid(format!(
                "the link has the unknown part `{shown}`. If it is genuine, update Rampe"
            )));
        };
        let value = percent_decode_str(value).decode_utf8();
        let value = value.map_err(|_| Error::invalid(format!("`{shown}` in the link is no text")));
        if found[index].replace(value?.into_owned()).is_some() {
            return Err(Error::invalid(format!("the link has `{shown}` twice")));
        }
    }
    for (value, name) in found.iter().zip(names) {
        if value.is_none() {
            return Err(Error::invalid(format!("the link lacks `{name}`")));
        }
    }
    Ok(found.map(Option::unwrap_or_default))
}

impl FromStr for Link {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        // The error would repeat what is wrong with it, in front of somebody who has to decide.
        if text.len() > LONGEST_LINK {
            return Err(Error::invalid(format!(
                "the link is too long, no Rampe link has more than {LONGEST_LINK} characters"
            )));
        }
        let unknown = || {
            Error::invalid("not a Rampe link, expected `rampe://source?…` or `rampe://release?…`")
        };
        let rest = text.strip_prefix("rampe://").ok_or_else(unknown)?;
        let (what, query) = rest.split_once('?').ok_or_else(unknown)?;
        // Some systems add a slash after the host when they pass a link on.
        match what.strip_suffix('/').unwrap_or(what) {
            "source" if has_part(query, "repository") => {
                if has_part(query, "url") {
                    return Err(Error::invalid(
                        "the link names a build server and a GitHub repository, and can only mean one",
                    ));
                }
                let [repository, key, name] = parameters(query, ["repository", "key", "name"])?;
                Ok(Link::Repository {
                    repository: repository.parse()?,
                    key: key.parse()?,
                    name: name.parse()?,
                })
            }
            "source" => {
                let [url, key, name] = parameters(query, ["url", "key", "name"])?;
                Ok(Link::Source {
                    url: url.parse()?,
                    key: key.parse()?,
                    name: name.parse()?,
                })
            }
            "release" => {
                let [key, app, release] = parameters(query, ["key", "app", "release"])?;
                if key.len() != 32 || !key.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(Error::invalid("the link's key is not a fingerprint"));
                }
                Ok(Link::Release {
                    key,
                    app: app.parse()?,
                    release: release.parse()?,
                })
            }
            _ => Err(unknown()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::SecretKey;

    /// Somebody can have copied it from where git keeps it, with a token in it.
    #[test]
    fn an_address_with_a_login_is_not_repeated() {
        for text in [
            "https://x:SECRET@example.com/o/r",
            "https://SECRET@example.com",
            "x:SECRET@example.com:o/r",
        ] {
            let errors = [
                text.parse::<ServerUrl>().unwrap_err(),
                text.parse::<Repository>().unwrap_err(),
                format!("rampe://source?repository={text}&key=a&name=b")
                    .parse::<Link>()
                    .unwrap_err(),
                format!(
                    "rampe://source?url={}&key=a&name=b",
                    text.replace('@', "%40")
                )
                .parse::<Link>()
                .unwrap_err(),
            ];
            for error in errors {
                assert!(!error.message.contains("SECRET"), "{error}");
                assert!(error.message.contains("take that back"), "{error}");
            }
        }
    }

    #[test]
    fn server_addresses() {
        for (text, normal) in [
            ("https://build.example.com", "https://build.example.com"),
            (
                "https://Build.Example.com:8449/",
                "https://build.example.com:8449",
            ),
            ("http://127.0.0.1:7960", "http://127.0.0.1:7960"),
            ("http://[::1]:7960", "http://[::1]:7960"),
            ("http://localhost", "http://localhost"),
        ] {
            assert_eq!(text.parse::<ServerUrl>().unwrap().as_str(), normal);
        }
        for bad in [
            "",
            "build.example.com",
            "http://build.example.com",
            "http://127.0.0.1.example.com",
            "http://localhost.example.com",
            "http://user@127.0.0.1",
            "https://user:password@build.example.com",
            "https://build.example.com/path",
            "https://build.example.com?query",
            "https://build.example.com#part",
            "https://build.example.com:",
            "https://build.example.com:0",
            "https://build.example.com:99999",
            "https://",
            "file:///etc/passwd",
            "https://build.example.com\n",
            "https://bücher.example",
        ] {
            assert!(bad.parse::<ServerUrl>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_host_name_has_a_limit() {
        let host = |length: usize| "a.".repeat(length / 2) + &"b".repeat(length % 2);
        for url in [
            format!("https://{}", host(253)),
            format!("https://{}:65535/", host(253)),
        ] {
            assert!(url.parse::<ServerUrl>().is_ok(), "{url}");
        }
        for (length, end) in [(254, ""), (255, ":8449"), (10_000, ""), (10_000, "/path")] {
            let url = format!("https://{}{end}", host(length));
            let error = url.parse::<ServerUrl>().unwrap_err();
            assert!(error.message.contains("too long"), "{length}: {error}");
            assert!(error.message.len() < 200);
            let key = SecretKey::generate().unwrap().public();
            let link = format!("rampe://source?url={url}&key={key}&name=lab");
            let error = link.parse::<Link>().unwrap_err();
            assert!(error.message.contains("too long"), "{length}: {error}");
            let link = format!(
                "rampe://source?url=https://lab&key={key}&name={}",
                host(length)
            );
            let error = link.parse::<Link>().unwrap_err();
            assert!(error.message.len() < 500, "{length}: {error}");
        }
    }

    #[test]
    fn a_name_comes_from_the_host() {
        for (url, name) in [
            ("https://forge.example.com:8449", Some("forge")),
            ("http://127.0.0.1:1", None),
            ("http://[::1]:1", None),
            ("https://-x.example.com", None),
        ] {
            let url: ServerUrl = url.parse().unwrap();
            assert_eq!(url.suggested_name().as_ref().map(Id::as_str), name);
        }
    }

    #[test]
    fn links_survive_text() {
        let key = SecretKey::generate().unwrap().public();
        let source = Link::Source {
            url: "https://build.example.com:8449".parse().unwrap(),
            key: key.clone(),
            name: "lab".parse().unwrap(),
        };
        let release = Link::Release {
            key: key.id(),
            app: "demo".parse().unwrap(),
            release: "r1".parse().unwrap(),
        };
        let repository = Link::Repository {
            repository: "Some-One/games.v2".parse().unwrap(),
            key: key.clone(),
            name: "games".parse().unwrap(),
        };
        for link in [source, repository, release] {
            let text = link.to_string();
            assert_eq!(text.parse::<Link>().unwrap(), link, "{text}");
            let slash = text.replacen('?', "/?", 1);
            assert_eq!(slash.parse::<Link>().unwrap(), link, "{slash}");
        }
    }

    #[test]
    fn odd_links_are_refused() {
        let key = SecretKey::generate().unwrap().public();
        let good = format!("rampe://source?url=http%3A%2F%2F127.0.0.1&key={key}&name=lab");
        good.parse::<Link>().unwrap();
        for bad in [
            good.replace("rampe:", "https:"),
            good.replace("source", "run"),
            good.replace("&name=lab", ""),
            good.replace("name=lab", "name=../lab"),
            good.replace("name=lab", "name=%2e%2e"),
            good.replace("name=lab", "name=%ff"),
            good.replace("key=ed25519:", "key=ed25519:00"),
            good.replace("127.0.0.1", "example.com"),
            format!("{good}&name=other"),
            format!("{good}&run=now"),
            "rampe://source".into(),
            "rampe://release?key=abc&app=demo&release=r1".into(),
        ] {
            assert!(bad.parse::<Link>().is_err(), "{bad}");
        }
    }

    #[test]
    fn odd_links_to_a_repository_are_refused() {
        let key = SecretKey::generate().unwrap().public();
        let good = format!("rampe://source?repository=someone/games&key={key}&name=games");
        good.parse::<Link>().unwrap();
        good.replace("someone/games", "someone%2Fgames")
            .parse::<Link>()
            .unwrap();
        for (bad, says) in [
            (good.replace("&name=games", ""), "lacks `name`"),
            (good.replace("repository=someone/games&", ""), "lacks `url`"),
            (good.replace(&format!("&key={key}"), ""), "lacks `key`"),
            (format!("{good}&repository=someone/else"), "twice"),
            (format!("{good}&name=other"), "twice"),
            (
                format!("{good}&url=https://build.example.com"),
                "only mean one",
            ),
            (format!("{good}&token=secret"), "unknown part `token`"),
            (
                format!("{good}&api=https://example.com"),
                "unknown part `api`",
            ),
            (good.replace("someone/games", "someone"), "OWNER/REPO"),
            (good.replace("someone/games", ""), "OWNER/REPO"),
            (
                good.replace("someone/games", "someone/../games"),
                "OWNER/REPO",
            ),
            (
                good.replace("someone/games", "someone/%2e%2e"),
                "OWNER/REPO",
            ),
            (good.replace("name=games", "name=Games"), "not a valid id"),
            (good.replace("ed25519:", "ed25519:00"), "not a public key"),
            (good.replace("source?", "release?"), "unknown part"),
        ] {
            let error = bad.parse::<Link>().unwrap_err();
            assert!(error.message.contains(says), "{bad}: {error}");
        }
    }

    #[test]
    fn addresses_of_this_computer() {
        for (url, authority, loopback) in [
            ("https://build.example.com", "build.example.com", false),
            (
                "https://build.example.com:8449",
                "build.example.com:8449",
                false,
            ),
            ("http://127.0.0.1:7960", "127.0.0.1:7960", true),
            ("http://[::1]", "[::1]", true),
            ("https://[::1]:1", "[::1]:1", true),
            ("http://localhost", "localhost", true),
        ] {
            let url: ServerUrl = url.parse().unwrap();
            assert_eq!((url.authority(), url.is_loopback()), (authority, loopback));
        }
    }
}
