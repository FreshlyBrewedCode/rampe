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
mod routes;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use hyper::Request;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use rampe_core::store::Store;
use rampe_core::{Error, Kind, Result};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::timeout;

pub use config::{Access, Config, ConfigFile};

/// How long a client may take to say what it wants. Longer than launchers keep an idle
/// connection, so that they never send into one that is just being closed.
const HEADER_TIME: Duration = Duration::from_secs(30);

/// Request line and headers.
const HEADER_BYTES: usize = 64 * 1024;

/// No connection lives longer. A download that needs more goes on in another one.
const CONNECTION_TIME: Duration = Duration::from_secs(60 * 60);

/// More at once have to wait.
const CONNECTIONS: usize = 200;

/// What every request needs.
struct Shared {
    store: Store,
    access: Access,
    sums: downloads::Sums,
}

/// A server that has its port. [`run`](Server::run) answers.
pub struct Server {
    listener: std::net::TcpListener,
    shared: Arc<Shared>,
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
        let access = config.access;
        let shared = Arc::new(Shared {
            store,
            access,
            sums: Default::default(),
        });
        Ok(Server { listener, shared })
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
        let listener =
            TcpListener::from_std(self.listener).map_err(io("can't start the server"))?;
        let places = Arc::new(Semaphore::new(CONNECTIONS));
        loop {
            // The semaphore is never closed.
            let place = places.clone().acquire_owned().await.ok();
            let Ok((stream, _)) = listener.accept().await else {
                // Out of file descriptors, for example. Some will be free soon.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let shared = self.shared.clone();
            tokio::spawn(async move {
                let service = service_fn(move |request| answer_to(shared.clone(), request));
                let connection = http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(HEADER_TIME)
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
    let answer = match shared.access.check(request.headers()) {
        Ok(login) => routes::route(shared, login, request).await,
        Err(why) => Err(answer::Refusal::forbidden(why)),
    };
    Ok(answer.unwrap_or_else(answer::Refusal::into_answer))
}
