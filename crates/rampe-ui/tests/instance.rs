use rampe_ui::instance::{Claim, Closed, claim, close};
use std::{sync::mpsc, time::Duration};

struct Dir(std::path::PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Dir {
    fn new(name: &str) -> Self {
        let name = format!("rampe-{name}-{}", std::process::id());
        Dir(std::env::temp_dir().join(name))
    }
}

#[test]
fn closing_waits_for_the_window_and_says_what_came_of_it() {
    let dir = Dir::new("close");
    let soon = Duration::from_millis(200);
    let ask = |patience| close(&dir.0, "quit", patience).unwrap();
    assert_eq!(ask(soon), Closed::NoWindow);
    assert!(!dir.0.exists(), "asking leaves nothing behind");

    let Claim::First(first) = claim(&dir.0, "focus").unwrap() else {
        panic!("the directory was free");
    };
    // It holds the lock and doesn't answer.
    assert_eq!(ask(soon), Closed::NotYet);
    drop(first);
    assert_eq!(ask(soon), Closed::NoWindow);

    // A lock in another process ends with that process. Here the listener can't be ended, so a
    // plain socket and lock stand in for the window.
    let lock = std::fs::File::create(dir.0.join("ui.lock")).unwrap();
    lock.lock().unwrap();
    std::fs::remove_file(dir.0.join("ui.sock")).unwrap();
    let socket = std::os::unix::net::UnixListener::bind(dir.0.join("ui.sock")).unwrap();
    let window = std::thread::spawn(move || {
        let (stream, _) = socket.accept().unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(stream), &mut line).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        drop(lock);
        line
    });
    assert_eq!(ask(Duration::from_secs(10)), Closed::Yes);
    assert_eq!(window.join().unwrap(), "quit\n");
}

#[test]
fn a_start_while_the_old_window_ends_opens_a_new_one() {
    let dir = Dir::new("ending");
    std::fs::create_dir_all(&dir.0).unwrap();
    let lock = std::fs::File::create(dir.0.join("ui.lock")).unwrap();
    lock.lock().unwrap();
    let ending = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        drop(lock);
    });
    assert!(matches!(claim(&dir.0, "focus").unwrap(), Claim::First(_)));
    ending.join().unwrap();
}

#[test]
fn the_second_start_hands_over_its_link() {
    let dir = Dir::new("instance");
    let Claim::First(first) = claim(&dir.0, "focus").unwrap() else {
        panic!("the directory was free");
    };
    let (send, receive) = mpsc::channel();
    first.listen(move |line| send.send(line).unwrap());
    for message in ["focus", "rampe://release/x"] {
        assert!(matches!(claim(&dir.0, message).unwrap(), Claim::Handed));
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(5)).unwrap(),
            message
        );
    }
}
