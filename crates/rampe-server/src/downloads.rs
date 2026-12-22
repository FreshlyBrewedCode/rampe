//! Files besides the releases: handing them out, and listing them on the first page.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use hyper::HeaderMap;
use hyper::header::{self, HeaderValue};
use rampe_core::Result;
use rampe_core::downloads::{Download, DownloadName};
use rampe_core::link::ServerUrl;
use rampe_core::model::size_text;
use rampe_core::store::Store;

use crate::answer::{Answer, Refusal, file};
use crate::page::{Escaped, list};
use crate::routes::parse;

/// Hashes of the downloads that are there, so that not every look at the page reads them all.
#[derive(Default)]
pub struct Sums(Mutex<HashMap<(u64, u64, i64, i64), String>>);

impl Sums {
    fn of(&self, downloads: &[Download]) -> Result<Vec<String>> {
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut sums = Vec::new();
        for download in downloads {
            sums.push(match known.get(&download.version) {
                Some(sum) => sum.clone(),
                None => download.sha256()?,
            });
        }
        let versions = downloads.iter().map(|d| d.version);
        *known = versions.zip(sums.iter().cloned()).collect();
        Ok(sums)
    }
}

pub fn download(
    store: &Store,
    name: &str,
    range: Option<&HeaderValue>,
) -> std::result::Result<Answer, Refusal> {
    let name: DownloadName = parse(name)?;
    let mut answer = file(store.offered(&name)?.file, range)?;
    let save = format!("attachment; filename=\"{name}\"");
    let save = save.parse().map_err(|_| Refusal::broken())?;
    let headers = answer.headers_mut();
    headers.insert(header::CONTENT_DISPOSITION, save);
    Ok(answer)
}

/// How the reader of a page reached this server. Only good for showing it to them again.
/// `ServerUrl` lets nothing through that means something to a shell.
fn address(headers: &HeaderMap) -> Option<ServerUrl> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    // Plain `http` is an address only on this computer.
    let mut schemes = ["http", "https"].into_iter();
    schemes.find_map(|scheme| format!("{scheme}://{host}").parse().ok())
}

/// The part of the first page about downloads. Trouble with them doesn't hide the releases.
pub fn section(store: &Store, sums: &Sums, headers: &HeaderMap) -> String {
    let read = || {
        let downloads = store.downloads()?;
        let sums = sums.of(&downloads)?;
        Ok(downloads.into_iter().zip(sums).collect::<Vec<_>>())
    };
    let downloads = read().unwrap_or_else(|e: rampe_core::Error| {
        eprintln!("error: {e}");
        Vec::new()
    });
    if downloads.is_empty() {
        return String::new();
    }
    let address = address(headers);
    let items = downloads.iter().map(|(download, sum)| {
        let name = &download.name;
        let install = address.as_ref().and_then(|a| name.install_line(a.as_str()));
        let install = install.map_or_else(String::new, |line| {
            let line = Escaped(line);
            format!("<small>Install it in a terminal on the Mac:</small><pre>{line}</pre>")
        });
        format!(
            "<li><a href=\"{}\">{name}</a><small>{} · {}</small><small>SHA-256 {sum}</small>{install}</li>",
            name.path(),
            size_text(download.size),
            download.offered.strftime("%Y-%m-%d %H:%M UTC"),
        )
    });
    let note = "<p class=\"soft\">Rampe's signatures don't cover downloads. To check one, compare its SHA-256 with <code>rampe server offers</code> on the build machine.</p>\n";
    list("Downloads", items.collect()) + note
}
