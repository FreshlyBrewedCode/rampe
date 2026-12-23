//! Asking for the token of a private repository, so that nobody sees it: neither in an argument nor
//! in the environment nor on the screen.

use std::io::{BufRead, IsTerminal, Write};

use clap::Args;
use rampe_core::link::ServerUrl;
use rampe_core::model::Id;
use rampe_core::repositories::{Added, LinkedRepository};
use rampe_core::store::Store;
use rampe_core::token::{Token as Secret, TokenType};
use rampe_core::{Error, Kind, Result};
use rustix::termios::{LocalModes, OptionalActions, SpecialCodeIndex, Termios};
use rustix::termios::{tcgetattr, tcsetattr};
use serde_json::json;
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::github;
use crate::output::{self, Output};

#[derive(Args)]
pub struct Token {
    /// Read here and not by clap, which would repeat a token that somebody gives in its place.
    #[arg(help = "What the source is called on this computer")]
    name: String,
    /// Forget the token that it has. That doesn't take it back on GitHub.
    #[arg(long)]
    remove: bool,
    /// Taken only to say what is wrong with that. Otherwise the error would repeat it.
    #[arg(hide = true)]
    never: Vec<String>,
}

/// For whoever gives something else than the name of a source. It can be a token, so it is never
/// repeated.
const NEVER: &str = "A token is never an argument: other programs can see those, and the shell writes them down. If that was one, take it back on GitHub and make another. `rampe source token NAME` asks for it, or reads it from standard input";

/// The source with this name. The error doesn't repeat the name: an old token can look like one.
fn added(store: &Store, name: &Id) -> Result<Added> {
    store.added(name).map_err(|e| match e.kind {
        Kind::NotFound => Error::not_found(format!(
            "there is no source with that name, see `rampe source list`. {NEVER}"
        )),
        _ => e,
    })
}

pub fn token(store: &Store, args: Token) -> Result<Output> {
    if !args.never.is_empty() {
        return Err(Error::invalid(format!(
            "that is more than the name of a source. {NEVER}"
        )));
    }
    let Ok(name) = &args.name.parse::<Id>() else {
        return Err(Error::invalid(format!(
            "that is no name of a source, see `rampe source list`. {NEVER}"
        )));
    };
    if args.remove {
        return remove(store, name);
    }
    let linked = match added(store, name)? {
        Added::GitHub(linked) => linked,
        Added::Server(_) => {
            return Err(Error::invalid(format!(
                "`{name}` is a build server, and only a repository on GitHub has a token"
            )));
        }
    };
    eprint!("{}", output::printable(&explained(store, &linked)));
    let stdin = std::io::stdin();
    let token = match stdin.is_terminal() {
        true => ask()?,
        false => Secret::read(stdin.lock())?,
    };
    if let Some(warning) = warning(token.is_of()) {
        eprintln!("warning: {warning}");
    }
    store.set_token(&linked, &token)?;
    let text = format!(
        "the token of `{name}` is set. `rampe sync {name}` shows whether GitHub accepts it\n"
    );
    done(store, &Added::GitHub(linked), "set", text)
}

fn remove(store: &Store, name: &Id) -> Result<Output> {
    let was = store.remove_token(name)?;
    let (what, text) = match was {
        true => (
            "removed",
            format!(
                "removed the token of `{name}` here. On GitHub it goes on until you delete it there\n"
            ),
        ),
        false => ("unchanged", format!("`{name}` had no token\n")),
    };
    match added(store, name) {
        Ok(source) => done(store, &source, what, text),
        // It was left of a source that is gone, or whose file can't be read.
        Err(_) if was => Ok(Output::new(
            json!({"source": {"name": name}, "done": what}),
            text,
        )),
        Err(e) => Err(e),
    }
}

fn done(store: &Store, source: &Added, what: &str, text: String) -> Result<Output> {
    let source = output::source_json(store, source)?;
    Ok(Output::new(json!({"source": source, "done": what}), text))
}

/// What somebody needs to know before they give it away.
fn explained(store: &Store, linked: &LinkedRepository) -> String {
    let LinkedRepository {
        name, repository, ..
    } = linked;
    let place = github::place(linked);
    let mut text = format!(
        "This token lets Rampe read {place}, and is sent nowhere else.\n\
         Use a fine-grained personal access token for this one repository, with the permission Contents: read-only and no other, and let it expire. Rampe can't see what a token may do.\n"
    );
    if linked.api == ServerUrl::github() {
        let owner = repository.as_str().split('/').next().unwrap_or_default();
        // Its parameters are in GitHub's documentation. The repository can't be one of them.
        text += &format!(
            "GitHub makes one here, after you choose {repository} under \"Only select repositories\":\n  https://github.com/settings/personal-access-tokens/new?name=Rampe&target_name={owner}&contents=read\n"
        );
    }
    let file = store.root().join("tokens").join(name.as_str());
    text += &format!(
        "It is kept in {}. Other users can't read that. Every program that you start can, also an app that Rampe starts, so the less the token may do, the better.\n",
        file.display()
    );
    text
}

/// What can be told from the token itself. Nobody is asked.
fn warning(is_of: TokenType) -> Option<&'static str> {
    match is_of {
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

/// The terminal as it was, again at the end of this.
struct Hidden(Termios);

/// A signal that ends Rampe while it asks would leave the terminal without echo.
fn show_again_on_signals(before: &Termios) -> std::io::Result<()> {
    let mut signals = Signals::new([SIGHUP, SIGINT, SIGQUIT, SIGTERM])?;
    let before = before.clone();
    // Until the end of the process: nobody else in this command listens for these.
    std::thread::spawn(move || {
        for signal in signals.forever() {
            let _ = tcsetattr(std::io::stdin(), OptionalActions::Now, &before);
            let _ = signal_hook::low_level::emulate_default_handler(signal);
        }
    });
    Ok(())
}

impl Hidden {
    /// Shows nothing of what is typed, and hands over each key, also Ctrl-C: a signal would end
    /// Rampe and leave the terminal like this.
    fn start() -> std::io::Result<Self> {
        let before = tcgetattr(std::io::stdin())?;
        show_again_on_signals(&before)?;
        let mut hidden = before.clone();
        hidden.local_modes -= LocalModes::ECHO
            | LocalModes::ECHONL
            | LocalModes::ICANON
            | LocalModes::ISIG
            | LocalModes::IEXTEN;
        hidden.special_codes[SpecialCodeIndex::VMIN] = 1;
        hidden.special_codes[SpecialCodeIndex::VTIME] = 0;
        tcsetattr(std::io::stdin(), OptionalActions::Flush, &hidden)?;
        Ok(Hidden(before))
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        let _ = tcsetattr(std::io::stdin(), OptionalActions::Flush, &self.0);
    }
}

fn ask() -> Result<Secret> {
    let failed = |e: std::io::Error| Error::new(Kind::Io, format!("can't hide what is typed: {e}"));
    let hidden = Hidden::start().map_err(failed)?;
    eprint!("Token, not shown while you type or paste it: ");
    let _ = std::io::stderr().flush();
    let typed = typed(std::io::stdin().lock());
    drop(hidden);
    eprintln!();
    Secret::read(typed?.as_slice())
}

/// Reads until Enter.
fn typed(input: impl BufRead) -> Result<Vec<u8>> {
    const CTRL_C: u8 = 3;
    const CTRL_D: u8 = 4;
    const CTRL_U: u8 = 21;
    const BACKSPACE: [u8; 2] = [8, 127];
    let mut typed = Vec::new();
    for byte in input.bytes() {
        match byte.map_err(|e| Error::new(Kind::Io, format!("can't read the token: {e}")))? {
            CTRL_C => return Err(Error::invalid("stopped, nothing was changed")),
            b'\r' | b'\n' | CTRL_D => break,
            CTRL_U => typed.clear(),
            byte if BACKSPACE.contains(&byte) => {
                typed.pop();
            }
            byte => typed.push(byte),
        }
    }
    Ok(typed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_do_what_they_do_elsewhere() {
        for (keys, text) in [
            (&b"abc\rnext"[..], &b"abc"[..]),
            (b"abc\n", b"abc"),
            (b"abc", b"abc"),
            (b"abx\x7fc\x04", b"abc"),
            (b"\x08wrong\x15abc\n", b"abc"),
        ] {
            assert_eq!(typed(keys).unwrap(), text);
        }
        assert_eq!(typed(&b"abc\x03\n"[..]).unwrap_err().kind, Kind::Invalid);
    }
}
