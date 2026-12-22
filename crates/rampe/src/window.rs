//! Opens the window when the command line has no command: `rampe`, or `rampe rampe://…` as a
//! desktop starts it for a link.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use rampe_core::store::Store;

#[derive(Parser)]
#[command(disable_help_flag = true)]
struct Window {
    #[arg(long, env = "RAMPE_STORE")]
    store: Option<PathBuf>,
    #[arg(value_parser = link)]
    link: Option<String>,
}

/// Anything else is a command. What the link means is up to the window.
fn link(text: &str) -> Result<String, String> {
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
    Some(rampe_ui::app::run(root, args.link))
}
