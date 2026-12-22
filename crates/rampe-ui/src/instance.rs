//! One window per state directory. A second start hands its link to the first and leaves.
//!
//! macOS already does this for `open` and links. It does not when the binary is started
//! directly, and Linux never does.

use std::{
    fs::{DirBuilder, File, TryLockError},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::DirBuilderExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    time::Duration,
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
    match lock.try_lock() {
        Ok(()) => {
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
        Err(TryLockError::WouldBlock) => {
            let mut stream = connect(&socket)?;
            stream.set_write_timeout(Some(Duration::from_secs(2)))?;
            writeln!(stream, "{message}")?;
            Ok(Claim::Handed)
        }
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// The holder of the lock may be so new that it doesn't listen yet.
fn connect(socket: &Path) -> io::Result<UnixStream> {
    for _ in 0..50 {
        if let Ok(stream) = UnixStream::connect(socket) {
            return Ok(stream);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    UnixStream::connect(socket)
}

impl First {
    /// Calls `on_message` on a background thread for every later start.
    pub fn listen(self, on_message: impl Fn(String) + Send + 'static) {
        std::thread::spawn(move || {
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
