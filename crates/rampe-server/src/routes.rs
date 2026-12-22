//! What each path answers. Everything here only reads, `change.rs` has the rest.

use std::sync::Arc;
use std::time::Duration;

use hyper::body::Incoming;
use hyper::{Method, Request, StatusCode, header};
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
    let read = move || read(&shared, &request);
    let done = tokio::task::spawn_blocking(read).await;
    done.unwrap_or_else(|_| Err(Refusal::broken()))
}

/// Nothing in a path is ever decoded: what needs an escape is no id and no hash.
pub fn parse<T: std::str::FromStr>(text: &str) -> Result<T, Refusal> {
    text.parse().map_err(|_| Refusal::not_found())
}

fn read(shared: &Shared, request: &Request<Incoming>) -> Result<Answer, Refusal> {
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
        ["v1", "storage"] => json(&store.usage()?),
        ["v1", "blobs", hash] => {
            let blob = published.file(&parse::<BlobId>(hash)?)?;
            file(blob, request.headers().get(header::RANGE))
        }
        [""] => Ok(ok(
            HTML,
            page::index(
                &TrustedSource::local(store)?.releases()?,
                &downloads::section(store, &shared.sums, request.headers()),
            ),
        )),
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
    loop {
        let shared = shared.clone();
        let look = tokio::task::spawn_blocking(move || Offer::of(&shared.store));
        let offer = look.await.map_err(|_| Refusal::broken())??;
        if known != Some(offer.token.as_str()) {
            return json(&offer);
        }
        if start.elapsed() > HOLD {
            let nothing = Body::Bytes(Default::default());
            return Ok(answer(StatusCode::NO_CONTENT, "application/json", nothing));
        }
        sleep(LOOK).await;
    }
}
