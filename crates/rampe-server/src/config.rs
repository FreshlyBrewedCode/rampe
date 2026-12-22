//! Where to listen and whom to answer.

use std::net::SocketAddr;

use hyper::{HeaderMap, Request, StatusCode, header};
use rampe_core::link::ServerUrl;
use rampe_core::store::Store;
use rampe_core::{Error, Kind, Result};
use serde::Deserialize;

use crate::answer::Refusal;

/// Set by `tailscale serve`, which also removes what a client sends under this name.
pub const LOGIN: &str = "tailscale-user-login";

pub struct Config {
    pub listen: SocketAddr,
    pub access: Access,
}

/// Whose requests are answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    /// Only those of these Tailscale logins.
    Logins(Vec<String>),
    /// Everybody's. For development.
    Unauthenticated,
}

impl Access {
    pub fn logins(logins: Vec<String>) -> Result<Self> {
        if logins.is_empty() {
            return Err(Error::invalid(
                "whom should the server answer? Name at least one Tailscale login with --allow-login or in `server.toml` in the store",
            ));
        }
        let odd = |login: &&String| {
            login.is_empty() || !login.chars().all(|c| c.is_ascii_graphic() && c != ',')
        };
        if let Some(bad) = logins.iter().find(odd) {
            let bad = bad.escape_debug();
            return Err(Error::invalid(format!("`{bad}` is not a Tailscale login")));
        }
        Ok(Access::Logins(logins))
    }

    /// Who is asking, or nobody in particular if anybody may. Fails with a reason unless exactly
    /// one login is given and it is an allowed one.
    pub(crate) fn check(&self, headers: &HeaderMap) -> std::result::Result<Option<String>, String> {
        let Access::Logins(allowed) = self else {
            return Ok(None);
        };
        let mut given = headers.get_all(LOGIN).iter();
        let (Some(login), None) = (given.next(), given.next()) else {
            return Err("This server answers only signed-in users of its tailnet.".to_owned());
        };
        if let Some(known) = allowed.iter().find(|a| a.as_bytes() == login.as_bytes()) {
            return Ok(Some(known.clone()));
        }
        let login = String::from_utf8_lossy(login.as_bytes());
        let login = login.escape_debug();
        Err(format!("This server doesn't answer the login `{login}`."))
    }
}

/// The names that this server answers to. A page in a browser on this machine can have a name of
/// its own that suddenly leads here ("DNS rebinding"). For the browser that page and this server
/// are then one site, so it may read answers and claim any login. But it can't hide its name.
pub(crate) struct Names(Vec<String>);

impl Names {
    /// What programs on this machine call it.
    pub fn local(address: SocketAddr) -> Self {
        let port = address.port();
        let hosts = ["localhost", "127.0.0.1", "[::1]"];
        let mut names: Vec<_> = hosts.iter().map(|host| format!("{host}:{port}")).collect();
        names.push(address.to_string());
        Names(names)
    }

    pub fn add(&mut self, url: &ServerUrl) {
        let name = url.authority();
        // Clients leave out the usual port, whoever wrote the address may not have.
        let usual = if url.is_https() { ":443" } else { ":80" };
        let short = name.strip_suffix(usual).unwrap_or(name);
        self.0.push(name.to_owned());
        self.0.push(short.to_owned());
        if !short
            .trim_end_matches(|c: char| c.is_ascii_digit())
            .ends_with(':')
        {
            self.0.push(format!("{short}{usual}"));
        }
    }

    pub fn check<B>(&self, request: &Request<B>) -> std::result::Result<(), Refusal> {
        let known = |name: &[u8]| {
            self.0
                .iter()
                .any(|n| n.as_bytes().eq_ignore_ascii_case(name))
        };
        let mut given = request.headers().get_all(header::HOST).iter();
        let is_known = given.next().is_some_and(|host| known(host.as_bytes()));
        // A whole address in the first line counts more than the header.
        let first_line = request.uri().authority();
        if is_known
            && given.next().is_none()
            && first_line.is_none_or(|a| known(a.as_str().as_bytes()))
        {
            return Ok(());
        }
        let why =
            "This server doesn't go by that name. `rampe serve --public-url` tells it another one.";
        Err(Refusal::new(StatusCode::MISDIRECTED_REQUEST, why))
    }
}

/// `server.toml` in the store, for what should not be on a command line. The command line wins.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ConfigFile {
    pub listen: Option<SocketAddr>,
    pub allow_logins: Vec<String>,
    /// How other computers reach this server. `rampe server invite` puts it into the link.
    pub public_url: Option<ServerUrl>,
    /// Whether launchers may change how this server cleans up.
    pub remote_policy: bool,
}

impl ConfigFile {
    pub fn read(store: &Store) -> Result<Self> {
        let path = store.root().join("server.toml");
        let failed = |kind, e: String| Error::new(kind, format!("{}: {e}", path.display()));
        match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(failed(Kind::Io, e.to_string())),
            Ok(text) => toml::from_str(&text).map_err(|e| failed(Kind::Invalid, e.to_string())),
        }
    }
}
