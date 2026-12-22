//! Stands in front of a build server and answers some requests in its place. Counts what comes.

#![allow(dead_code)] // Each test file uses a part of it.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What a server from before notes could follow says about one.
pub const TOO_OLD: &str = "415 Unsupported Media Type";

pub struct Front {
    pub address: SocketAddr,
    /// The first line of each request.
    asked: Arc<Mutex<Vec<String>>>,
    /// The most requests with a body that were being answered at the same time.
    most: Arc<AtomicUsize>,
    /// How many bytes of a payload get through at once.
    limit: Arc<AtomicUsize>,
}

impl Front {
    /// `answer` gets the first line of a request and says with which status to refuse it. Without
    /// one the request goes on to `server`. Each request with a body takes `slow` longer.
    pub fn start(
        server: SocketAddr,
        slow: Duration,
        answer: impl Fn(&str) -> Option<&'static str> + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let front = Front {
            address: listener.local_addr().unwrap(),
            asked: Arc::default(),
            most: Arc::default(),
            limit: Arc::new(AtomicUsize::new(usize::MAX)),
        };
        let (asked, most) = (front.asked.clone(), front.most.clone());
        let limit = front.limit.clone();
        let (answer, open) = (Arc::new(answer), Arc::new(AtomicUsize::new(0)));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (asked, most) = (asked.clone(), most.clone());
                let limit = limit.clone();
                let (answer, open) = (answer.clone(), open.clone());
                std::thread::spawn(move || {
                    let mut client = stream.unwrap();
                    let Some(head) = head(&mut client) else {
                        return;
                    };
                    let line = head.lines().next().unwrap().to_owned();
                    asked.lock().unwrap().push(line.clone());
                    let sends = line.starts_with("POST");
                    if sends {
                        most.fetch_max(open.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                        std::thread::sleep(slow);
                    }
                    match answer(&line) {
                        Some(status) => refuse(&mut client, status),
                        None => pass_on(&client, server, &head, &limit),
                    }
                    if sends {
                        open.fetch_sub(1, Ordering::SeqCst);
                    }
                    let _ = client.shutdown(Shutdown::Both);
                });
            }
        });
        front
    }

    pub fn asked(&self, what: &str) -> usize {
        let asked = self.asked.lock().unwrap();
        asked.iter().filter(|line| line.contains(what)).count()
    }

    /// Payloads come slowly from here on, a little at a time, or as fast as they can.
    pub fn slow_down(&self, slow: bool) {
        let limit = if slow { 16 * 1024 } else { usize::MAX };
        self.limit.store(limit, Ordering::SeqCst);
    }

    pub fn most_at_once(&self) -> usize {
        self.most.load(Ordering::SeqCst)
    }
}

/// Everything before the body.
fn head(client: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        client.read_exact(&mut byte).ok()?;
        head.push(byte[0]);
    }
    String::from_utf8(head).ok()
}

fn refuse(client: &mut TcpStream, status: &str) {
    let answer = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/plain\r\ncontent-length: 3\r\nconnection: close\r\n\r\nNo."
    );
    let _ = client.write_all(answer.as_bytes());
    let _ = client.shutdown(Shutdown::Write);
    // Closing with something unread could take the answer away again.
    let _ = client.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = std::io::copy(client, &mut std::io::sink());
}

/// One request for each connection, so that none goes by unseen.
fn pass_on(client: &TcpStream, server: SocketAddr, head: &str, limit: &AtomicUsize) {
    let Ok(mut there) = TcpStream::connect(server) else {
        return;
    };
    // The server only answers to its own name.
    let here = client.local_addr().unwrap().to_string();
    let head = head.replacen(&here, &server.to_string(), 1);
    let head = head.replacen("\r\n", "\r\nConnection: close\r\n", 1);
    let _ = there.write_all(head.as_bytes());
    let (mut from, mut to) = (client.try_clone().unwrap(), there.try_clone().unwrap());
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut from, &mut to);
    });
    let mut client = client;
    if !head.contains("/v1/blobs/") {
        let _ = std::io::copy(&mut there, &mut client);
        return;
    }
    let mut piece = vec![0; 1024 * 1024];
    loop {
        let most = limit.load(Ordering::SeqCst).min(piece.len());
        match there.read(&mut piece[..most]) {
            Ok(read) if read > 0 && client.write_all(&piece[..read]).is_ok() => {}
            _ => return,
        }
        if most < piece.len() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
