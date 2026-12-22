//! Where to listen and whom to answer.

use std::net::SocketAddr;

use hyper::HeaderMap;
use rampe_core::store::Store;
use rampe_core::{Error, Kind, Result};
use serde::Deserialize;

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

/// `server.toml` in the store, for what should not be on a command line. The command line wins.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ConfigFile {
    pub listen: Option<SocketAddr>,
    pub allow_logins: Vec<String>,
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
