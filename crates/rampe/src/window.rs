//! Opens the window when the command line has no command: `rampe`, or `rampe rampe://…` as a
//! desktop starts it for a link. And closes it for `rampe quit`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use rampe_core::store::Store;
use rampe_core::{Error, Kind, Result};
use rampe_ui::instance::Closed;
use serde_json::json;

use crate::output::Output;
use crate::version;

#[derive(Parser)]
#[command(disable_help_flag = true)]
struct Window {
    #[arg(long, env = "RAMPE_STORE")]
    store: Option<PathBuf>,
    #[arg(value_parser = link)]
    link: Option<String>,
}

/// Anything else is a command. What the link means is up to the window.
fn link(text: &str) -> std::result::Result<String, String> {
    match text.starts_with("rampe:") {
        true => Ok(text.to_owned()),
        false => Err("not a link".to_owned()),
    }
}

/// `None` if this is a command line for the CLI.
pub fn open() -> Option<ExitCode> {
    let args = Window::try_parse().ok()?;
    let root = match args.store.map_or_else(Store::default_root, Ok) {
        Ok(root) => root,
        Err(e) => {
            eprintln!("error: {e}");
            return Some(ExitCode::FAILURE);
        }
    };
    Some(rampe_ui::app::run(root, args.link, version::shown()))
}

/// Asks the window of the store in `root` to close, and waits until it is gone.
pub fn quit(root: &Path, patience: Duration) -> Result<Output> {
    let closed = rampe_ui::app::quit(root, patience)
        .map_err(|e| Error::new(Kind::Io, format!("can't ask the window to close: {e}")))?;
    match closed {
        Closed::Yes => Ok(Output::new(
            json!({"closed": true}),
            "the window is closed\n".into(),
        )),
        Closed::NoWindow => {
            let message = format!("no window is open on {}", root.display());
            Err(Error::not_found(message))
        }
        Closed::NotYet => Err(Error::new(
            Kind::Busy,
            "the window is still open. If an app is running, it asks first whether to stop that",
        )),
    }
}
