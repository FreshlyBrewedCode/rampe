//! The build server: shows a store to launchers on other computers.
//!
//! It listens on this machine only. `tailscale serve` in front of it speaks TLS and says who is
//! asking. It hands out names, signed records and payload files exactly as they are, takes reports
//! of runs, and never reads the private key. No route publishes. `docs/server.md` lists the routes.

mod answer;
mod change;
mod config;
mod downloads;
mod page;
mod recent;
mod routes;
mod upkeep;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use hyper::Request;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use rampe_core::cleanup::{Pace, Usage};
use rampe_core::link::ServerUrl;
use rampe_core::server::Offer;
use rampe_core::store::Store;
use rampe_core::{Error, Kind, Result};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::timeout;

use config::Names;
use recent::Recent;

pub use config::{Access, Config, ConfigFile};

/// What a client may take up.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// How long it may take to say what it wants. Longer than launchers keep an idle connection,
    /// so that they never send into one that is just being closed.
    pub header: Duration,
    /// Nothing arriving for this long ends a report.
    pub silence: Duration,
    /// More at once have to wait.
    pub connections: usize,
    /// Reports that arrive at once, each with up to 268 MB. More have to come back later.
    pub reports: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            header: Duration::from_secs(30),
            silence: Duration::from_secs(30),
            connections: 200,
            reports: 4,
        }
    }
}

/// Request line and headers.
const HEADER_BYTES: usize = 64 * 1024;

/// No connection lives longer. A download that needs more goes on in another one.
const CONNECTION_TIME: Duration = Duration::from_secs(60 * 60);

/// What every request needs.
struct Shared {
    store: Store,
    access: Access,
    names: Names,
    /// How others reach it, for showing it to them.
    address: ServerUrl,
    silence: Duration,
    /// Launchers may change the cleanup policy.
    remote_policy: bool,
    reports: Arc<Semaphore>,
    offer: Recent<Offer>,
    usage: Recent<Usage>,
    index: Recent<String>,
    sums: downloads::Sums,
}

/// A server that has its port. [`run`](Server::run) answers.
pub struct Server {
    listener: std::net::TcpListener,
    store: Store,
    access: Access,
    names: Names,
    public: Option<ServerUrl>,
    limits: Limits,
    remote_policy: bool,
    look: Duration,
    pace: Pace,
}

fn io(what: &str) -> impl Fn(std::io::Error) -> Error + '_ {
    move |e| Error::new(Kind::Io, format!("{what}: {e}"))
}

impl Server {
    /// Takes the port. Fails for every address that other machines could reach.
    pub fn bind(store: Store, config: Config) -> Result<Self> {
        let address = config.listen;
        if !address.ip().is_loopback() {
            return Err(Error::invalid(format!(
                "refusing to listen on {address}: only addresses of this machine such as 127.0.0.1 are allowed. `tailscale serve` makes the server reachable and says who is asking"
            )));
        }
        let what = format!("can't listen on {address}");
        let listener = std::net::TcpListener::bind(address).map_err(io(&what))?;
        listener.set_nonblocking(true).map_err(io(&what))?;
        let address = listener.local_addr().map_err(io("no address"))?;
        Ok(Server {
            listener,
            store,
            access: config.access,
            names: Names::local(address),
            public: None,
            limits: Limits::default(),
            remote_policy: false,
            look: Duration::from_secs(10),
            pace: Pace::default(),
        })
    }

    /// Also answers to the name by which other computers reach it. Without this only programs on
    /// this machine get an answer.
    pub fn known_as(mut self, url: &ServerUrl) -> Self {
        self.names.add(url);
        self.public = Some(url.clone());
        self
    }

    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Whether launchers may change how this server cleans up. They may not unless this says so.
    pub fn with_remote_policy(mut self, allowed: bool) -> Self {
        self.remote_policy = allowed;
        self
    }

    /// How often it looks whether an automatic cleanup is due, and when one is. For tests, which
    /// can't wait for an hour.
    pub fn with_pace(mut self, look: Duration, pace: Pace) -> Self {
        (self.look, self.pace) = (look, pace);
        self
    }

    /// Where it listens. Tells the port if the system chose it.
    pub fn address(&self) -> Result<SocketAddr> {
        self.listener.local_addr().map_err(io("no address"))
    }

    /// Answers requests until the process ends.
    pub fn run(self) -> Result<Infallible> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(io("can't start the server"))?
            .block_on(self.accept())
    }

    async fn accept(self) -> Result<Infallible> {
        let local = self.address()?;
        let address = match self.public {
            Some(url) => url,
            None => format!("http://{local}").parse()?,
        };
        let listener =
            TcpListener::from_std(self.listener).map_err(io("can't start the server"))?;
        let limits = self.limits;
        let places = Arc::new(Semaphore::new(limits.connections));
        let shared = Arc::new(Shared {
            store: self.store,
            access: self.access,
            names: self.names,
            address,
            silence: limits.silence,
            remote_policy: self.remote_policy,
            reports: Arc::new(Semaphore::new(limits.reports)),
            offer: Recent::default(),
            usage: Recent::default(),
            index: Recent::default(),
            sums: downloads::Sums::default(),
        });
        let (own, look, pace) = (shared.clone(), self.look, self.pace);
        // Not one of the threads that answer. It ends with the process, and at any moment of a
        // cleanup that leaves nothing that the next one doesn't put right.
        std::thread::Builder::new()
            .name("upkeep".to_owned())
            .spawn(move || upkeep::run(&own.store, look, &pace))
            .map_err(io("can't start the server"))?;
        loop {
            // The semaphore is never closed.
            let place = places.clone().acquire_owned().await.ok();
            let Ok((stream, _)) = listener.accept().await else {
                // Out of file descriptors, for example. Some will be free soon.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let shared = shared.clone();
            tokio::spawn(async move {
                let service = service_fn(move |request| answer_to(shared.clone(), request));
                let connection = http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(limits.header)
                    .max_buf_size(HEADER_BYTES)
                    .serve_connection(TokioIo::new(stream), service);
                // A connection that breaks is the client's business.
                let _ = timeout(CONNECTION_TIME, connection).await;
                drop(place);
            });
        }
    }
}

async fn answer_to(
    shared: Arc<Shared>,
    request: Request<Incoming>,
) -> std::result::Result<answer::Answer, Infallible> {
    // Before anything else, so that nobody else learns even which paths exist.
    let allowed = match shared.names.check(&request) {
        Ok(()) => shared.access.check(request.headers()),
        Err(refusal) => return Ok(refusal.into_answer()),
    };
    let answer = match allowed {
        Ok(login) => routes::route(shared, login, request).await,
        Err(why) => Err(answer::Refusal::forbidden(why)),
    };
    Ok(answer.unwrap_or_else(answer::Refusal::into_answer))
}
