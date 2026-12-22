//! One window per state directory. A second start hands its link to the first and leaves.
//!
//! macOS already does this for `open` and links. It does not when the binary is started
//! directly, and Linux never does. The same way another process asks the window to close.

use std::{
    fs::{DirBuilder, File, TryLockError},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::DirBuilderExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    thread,
    time::{Duration, Instant},
};

const MAX_MESSAGE: u64 = 1024;

pub enum Claim {
    /// Keep it alive as long as the window lives.
    First(First),
    Handed,
}

pub struct First {
    _lock: File,
    listener: UnixListener,
}

/// Claims `dir`, or sends `message` to whoever holds it.
pub fn claim(dir: &Path, message: &str) -> io::Result<Claim> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let lock = File::create(dir.join("ui.lock"))?;
    let socket = dir.join("ui.sock");
    // The holder of the lock may be so new that it doesn't listen yet, or just about to end.
    for attempt in 1.. {
        match lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => match send(&socket, message) {
                Ok(()) => return Ok(Claim::Handed),
                Err(e) if attempt == 50 => return Err(e),
                Err(_) => thread::sleep(Duration::from_millis(20)),
            },
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
    match std::fs::remove_file(&socket) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(&socket)?;
    Ok(Claim::First(First {
        _lock: lock,
        listener,
    }))
}

fn send(socket: &Path, message: &str) -> io::Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    writeln!(stream, "{message}")
}

/// What became of the window that was asked to close.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    /// It ended, and `dir` is free.
    Yes,
    /// It is still there. Somebody may have to answer its question first.
    NotYet,
    /// There was none.
    NoWindow,
}

/// Sends `message` to the window that holds `dir`, and waits until that window is gone.
pub fn close(dir: &Path, message: &str, patience: Duration) -> io::Result<Closed> {
    let lock = match File::open(dir.join("ui.lock")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Closed::NoWindow),
        other => other?,
    };
    // Shared and released at once. A window that starts in this moment tries again.
    let free = || match lock.try_lock_shared() {
        Ok(()) => lock.unlock().map(|()| true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(e),
    };
    let end = Instant::now() + patience;
    let mut asked = false;
    loop {
        if free()? {
            return Ok(match asked {
                true => Closed::Yes,
                false => Closed::NoWindow,
            });
        }
        // Asked once: a second time would be a second question to the person.
        asked = asked || send(&dir.join("ui.sock"), message).is_ok();
        if Instant::now() >= end {
            return Ok(Closed::NotYet);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

impl First {
    /// Calls `on_message` on a background thread for every later start.
    pub fn listen(self, on_message: impl Fn(String) + Send + 'static) {
        thread::spawn(move || {
            let First { _lock, listener } = self;
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut line = String::new();
                if BufReader::new(stream.take(MAX_MESSAGE))
                    .read_line(&mut line)
                    .is_ok()
                {
                    on_message(line.trim_end().to_string());
                }
            }
        });
    }
}
