//! `rampe server offer`, `offers` and `withdraw`: files that the build server hands out besides
//! releases.

use std::path::PathBuf;

use clap::Subcommand;
use rampe_core::Result;
use rampe_core::downloads::{Download, DownloadName};
use rampe_core::link::ServerUrl;
use rampe_core::model::size_text;
use rampe_core::store::Store;
use rampe_server::ConfigFile;
use serde_json::{Value, json};

use crate::output::Output;

#[derive(Subcommand)]
pub enum Downloads {
    /// Hand out a file besides the releases, such as the launcher's own app. It isn't signed.
    Offer {
        file: PathBuf,
        /// Default: the name of the file. Replaces a download of the same name.
        #[arg(long)]
        name: Option<DownloadName>,
    },
    /// List what is handed out besides the releases.
    Offers,
    /// No longer hand out a file.
    Withdraw { name: DownloadName },
}

pub fn run(store: &Store, command: Downloads) -> Result<Output> {
    match command {
        Downloads::Offer { file, name } => {
            // Read first, so that a mistake in it shows before anything is offered.
            let server = ConfigFile::read(store)?.public_url;
            offered(&store.offer(&file, name)?, server.as_ref())
        }
        Downloads::Offers => offers(&store.downloads()?),
        Downloads::Withdraw { name } => {
            store.withdraw(&name)?;
            let json = json!({"name": name, "done": "withdrawn"});
            Ok(Output::new(json, format!("withdrawn {name}\n")))
        }
    }
}

fn describe(download: &Download) -> Result<(Value, String)> {
    let Download { name, size, .. } = download;
    let sha256 = download.sha256()?;
    let text = format!(
        "{name}\n  {}, {}\n  SHA-256 {sha256}\n",
        size_text(*size),
        download.offered.strftime("%Y-%m-%d %H:%M UTC"),
    );
    let json = json!({
        "name": name, "path": name.path(), "size": size,
        "offered": download.offered, "sha256": sha256,
    });
    Ok((json, text))
}

fn offered(download: &Download, server: Option<&ServerUrl>) -> Result<Output> {
    let (json, mut text) = describe(download)?;
    let (address, hint) = match server {
        Some(server) => (server.as_str(), ""),
        None => ("https://BUILD-SERVER", ", with the address of this server"),
    };
    if let Some(line) = download.name.install_line(address) {
        text.push_str(&format!("install it on a Mac{hint}:\n  {line}\n"));
    }
    Ok(Output::new(json, text))
}

fn offers(downloads: &[Download]) -> Result<Output> {
    let described: Vec<_> = downloads.iter().map(describe).collect::<Result<_>>()?;
    let (json, text): (Vec<_>, Vec<_>) = described.into_iter().unzip();
    let text = match text.is_empty() {
        true => "nothing is offered, add a file with `rampe server offer FILE`\n".to_owned(),
        false => text.concat(),
    };
    Ok(Output::new(json!({"downloads": json}), text))
}
