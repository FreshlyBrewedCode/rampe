//! What each path answers. Everything here only reads, `change.rs` has the rest.

use std::sync::Arc;
use std::time::Duration;

use hyper::body::Incoming;
use hyper::{Method, Request, StatusCode, header};
use rampe_core::cleanup::Usage;
use rampe_core::model::{BlobId, Id};
use rampe_core::server::{HOLD, Offer};
use rampe_core::source::{Directory, Source, TrustedSource};
use rampe_core::store::Store;
use tokio::time::{Instant, sleep};

use crate::Shared;
use crate::answer::{Answer, Body, Refusal, answer, file, json, ok};
use crate::change::change;
use crate::downloads;
use crate::page;

const HTML: &str = "text/html; charset=utf-8";

/// How often the store is looked at while somebody waits for a change.
const LOOK: Duration = Duration::from_millis(500);

pub async fn route(
    shared: Arc<Shared>,
    login: Option<String>,
    request: Request<Incoming>,
) -> Result<Answer, Refusal> {
    check_site(&request)?;
    match *request.method() {
        Method::GET | Method::HEAD => {}
        Method::POST => return change(shared, login, request).await,
        // That includes the question of a browser whether another site may ask for something.
        _ => {
            let message = "This server doesn't do that.";
            return Err(Refusal::new(StatusCode::METHOD_NOT_ALLOWED, message));
        }
    }
    if request.uri().path() == "/v1/releases" {
        return offer(shared, request.uri().query()).await;
    }
    // Everything else reads files and is done quickly.
    let asked = Instant::now();
    let read = move || read(&shared, asked.into_std(), &request);
    let done = tokio::task::spawn_blocking(read).await;
    done.unwrap_or_else(|_| Err(Refusal::broken()))
}

/// `/v1/` is for launchers. Any web page can have the user's browser ask for an address, with an
/// image for example, and Tailscale adds the user's login to that. The page can't read the answer,
/// but the work is done. Browsers say where such a request comes from. `none` means the user, who
/// typed the address. `/downloads/` is for people too, who click on a link on the first page.
fn check_site(request: &Request<Incoming>) -> Result<(), Refusal> {
    let path = request.uri().path();
    let (allowed, why): (&[&str], _) = if path.starts_with("/v1/") {
        let why = "This address is for Rampe itself, not for web pages.";
        (&["none"], why)
    } else if path.starts_with("/downloads/") {
        let why =
            "Other pages can't start this download. The first page of this server links to it.";
        (&["none", "same-origin"], why)
    } else {
        return Ok(());
    };
    let mut sites = request.headers().get_all("sec-fetch-site").iter();
    match sites.all(|site| allowed.iter().any(|a| site == a)) {
        true => Ok(()),
        false => Err(Refusal::forbidden(why.to_owned())),
    }
}

/// Nothing in a path is ever decoded: what needs an escape is no id and no hash.
pub fn parse<T: std::str::FromStr>(text: &str) -> Result<T, Refusal> {
    text.parse().map_err(|_| Refusal::not_found())
}

fn read(
    shared: &Shared,
    asked: std::time::Instant,
    request: &Request<Incoming>,
) -> Result<Answer, Refusal> {
    let store = &shared.store;
    let local: Id = Store::LOCAL.parse()?;
    let published = Directory::new(store.root(), local);
    let path: Vec<&str> = request.uri().path().split('/').skip(1).collect();
    match path[..] {
        ["health"] => json(&serde_json::json!({"ok": true})),
        [
            "v1",
            "releases",
            app,
            release,
            name @ ("release.json" | "release.sig"),
        ] => {
            let signed = published.signed_record(&parse(app)?, &parse(release)?)?;
            Ok(match name {
                "release.json" => ok("application/json", signed.record),
                _ => ok("application/json", signed.signature),
            })
        }
        ["v1", "storage"] => json(&Usage {
            remote_policy: Some(shared.remote_policy),
            ..shared.usage.get(asked, || store.usage())?
        }),
        ["v1", "blobs", hash] => {
            let blob = published.file(&parse::<BlobId>(hash)?)?;
            file(blob, request.headers().get(header::RANGE))
        }
        [""] => {
            let index = || {
                let releases = TrustedSource::local(store)?.releases()?;
                let downloads = downloads::section(store, &shared.sums, &shared.address);
                Ok(page::index(&releases, &downloads))
            };
            Ok(ok(HTML, shared.index.get(asked, index)?))
        }
        ["downloads", name] => {
            downloads::download(store, name, request.headers().get(header::RANGE))
        }
        ["releases", app, release] => {
            let (app, release) = (parse(app)?, parse(release)?);
            let release = TrustedSource::local(store)?.release(&app, &release);
            Ok(match release {
                Ok(release) => ok(HTML, page::release(store, &release)),
                Err(e) if e.kind == rampe_core::Kind::Refused => {
                    let page = Body::Bytes(page::refused(&e).into());
                    answer(StatusCode::INTERNAL_SERVER_ERROR, HTML, page)
                }
                Err(e) => return Err(e.into()),
            })
        }
        _ => Err(Refusal::not_found()),
    }
}

/// The names of everything there is. With `?after=TOKEN` it waits until that differs from what
/// the token stands for, and says "no content" if it doesn't for a while.
async fn offer(shared: Arc<Shared>, query: Option<&str>) -> Result<Answer, Refusal> {
    let known = match query {
        None => None,
        Some(query) => match query.strip_prefix("after=") {
            Some(token) if token.bytes().all(|b| b.is_ascii_hexdigit()) => Some(token),
            _ => {
                let message = "The only thing to ask here is `after=TOKEN`.";
                return Err(Refusal::new(StatusCode::BAD_REQUEST, message));
            }
        },
    };
    let start = Instant::now();
    let mut since = start;
    loop {
        let shared = shared.clone();
        let look = tokio::task::spawn_blocking(move || {
            let find = || Offer::of(&shared.store);
            shared.offer.get(since.into_std(), find)
        });
        let offer = look.await.map_err(|_| Refusal::broken())??;
        if known != Some(offer.token.as_str()) {
            return json(&offer);
        }
        if start.elapsed() > HOLD {
            let nothing = Body::Bytes(Default::default());
            return Ok(answer(StatusCode::NO_CONTENT, "application/json", nothing));
        }
        sleep(LOOK).await;
        // However many wait, together they look only a few times a second.
        since = Instant::now() - LOOK / 2;
    }
}
