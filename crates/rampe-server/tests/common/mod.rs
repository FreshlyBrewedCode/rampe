//! A build machine with a served store, and a client that says exactly what a test wants.

#![allow(dead_code)] // Each test file uses a part of it.

#[path = "../../../rampe-core/tests/common/alone.rs"]
mod alone;
pub mod front;

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use rampe_core::linked::Linked;
use rampe_core::model::{Id, Target};
use rampe_core::publish;
use rampe_core::release::Release;
use rampe_core::store::Store;
use rampe_server::{Access, Config, Server};

pub const LOGIN: &str = "someone@example.com";

pub struct Machine {
    pub dir: tempfile::TempDir,
    pub store: Store,
}

pub fn id(text: &str) -> Id {
    text.parse().unwrap()
}

impl Machine {
    pub fn new() -> Self {
        alone::without_own_git_settings();
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        store.create_key().unwrap();
        Machine { dir, store }
    }

    /// Publishes an app that contains `data`.
    pub fn publish(&self, app: &str, title: &str, data: &[u8]) -> Release {
        self.publish_as(app, title, data, "", None)
    }

    /// The same with more in the manifest, which follows its action, and with a revision.
    pub fn publish_as(
        &self,
        app: &str,
        title: &str,
        data: &[u8],
        more: &str,
        revision: Option<&str>,
    ) -> Release {
        let project = self.dir.path().join(format!("project-{app}"));
        let out = project.join("out");
        fs::create_dir_all(&out).unwrap();
        let program = out.join("app");
        fs::write(&program, "#!/bin/sh\ncat data\n").unwrap();
        fs::set_permissions(
            &program,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        fs::write(out.join("data"), data).unwrap();
        let target = Target::current();
        let manifest = format!(
            "[app]\nid = \"{app}\"\nname = \"Demo\"\n[build.{target}]\noutput = \"out\"\n\
             [[action]]\nid = \"play\"\nlabel = \"Play\"\nrun.{target}.command = [\"app\"]\n{more}"
        );
        fs::write(project.join("rampe.toml"), manifest).unwrap();
        let plan = publish::plan(publish::Request {
            manifest: project.join("rampe.toml"),
            title: Some(title.to_owned()),
            revision: revision.map(str::to_owned),
            notes: "<script>alert('notes')</script>".to_owned(),
            ..publish::Request::default()
        });
        publish::publish(&self.store, &plan.unwrap(), &mut |_| {}).unwrap()
    }

    pub fn record_dir(&self, release: &Release) -> PathBuf {
        let record = release.record();
        let root = self.store.root().join("releases/local");
        root.join(record.app.id.as_str())
            .join(record.release.as_str())
    }

    pub fn blob(&self, release: &Release) -> PathBuf {
        let hash = &release.record().payloads[0].sha256;
        self.store.root().join("blobs").join(hash.as_str())
    }

    /// Serves the store until the test process ends.
    pub fn serve(&self, access: Access) -> SocketAddr {
        self.serve_as(access, |server| server)
    }

    /// The same with a server that is set up further.
    pub fn serve_as(&self, access: Access, set_up: impl FnOnce(Server) -> Server) -> SocketAddr {
        let config = Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            access,
        };
        let store = Store::open(self.store.root()).unwrap();
        let server = set_up(Server::bind(store, config).unwrap());
        let address = server.address().unwrap();
        std::thread::spawn(move || server.run());
        address
    }

    pub fn serve_openly(&self) -> SocketAddr {
        self.serve(Access::Unauthenticated)
    }

    /// How a launcher knows this machine when it is reached at `address`.
    pub fn linked(&self, name: &str, address: SocketAddr) -> Linked {
        let url = format!("http://{address}").parse().unwrap();
        Linked::new(id(name), url, vec![self.store.public_key().unwrap()])
    }
}

/// Incompressible bytes, different for each seed.
pub fn noise(seed: u64, length: usize) -> Vec<u8> {
    let mut state = seed + 1;
    let next = |_| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as u8
    };
    (0..length).map(next).collect()
}

pub struct Answer {
    pub status: u16,
    pub head: String,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let mut lines = self.head.lines().filter_map(|line| line.split_once(": "));
        lines
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    }
}

/// Sends raw bytes and reads until the server closes.
pub fn raw(address: SocketAddr, request: &[u8]) -> Answer {
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream.write_all(request).unwrap();
    let mut answer = Vec::new();
    // The server may close while there is still something to read.
    let _ = stream.read_to_end(&mut answer);
    split(&answer)
}

pub fn split(answer: &[u8]) -> Answer {
    let end = answer
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("no answer");
    let head = String::from_utf8(answer[..end].to_vec()).unwrap();
    Answer {
        status: head[9..12].parse().unwrap(),
        head,
        body: answer[end + 4..].to_vec(),
    }
}

/// A request with exactly these header lines besides the necessary ones.
pub fn send(address: SocketAddr, method: &str, path: &str, headers: &[&str]) -> Answer {
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n");
    for header in headers {
        request.push_str(&format!("{header}\r\n"));
    }
    raw(address, format!("{request}\r\n").as_bytes())
}

pub fn get(address: SocketAddr, path: &str) -> Answer {
    send(address, "GET", path, &[])
}
