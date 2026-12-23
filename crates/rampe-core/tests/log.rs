//! What the client's library would write into a log, if there was one. In a file of its own, because
//! a process has only one log.

#[path = "common/github.rs"]
mod fake;

use std::sync::Mutex;

use fake::{GitHub, REPOSITORY, has_secret};
use log::{LevelFilter, Log, Metadata, Record};
use rampe_core::keys::SecretKey;
use rampe_core::repositories::LinkedRepository;
use rampe_core::store::Store;
use rampe_core::sync;
use rampe_core::token::Token;

const TOKEN: &str = "github_pat_TEST_b51c7e0d";

struct Lines(Mutex<String>);

static LINES: Lines = Lines(Mutex::new(String::new()));

impl Log for Lines {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &Record<'_>) {
        let line = format!("{} {} {}\n", record.level(), record.target(), record.args());
        self.0.lock().unwrap().push_str(&line);
    }
    fn flush(&self) {}
}

/// The library writes whole requests at the level `trace`. That level isn't in any build.
#[test]
fn a_log_would_have_no_token() {
    log::set_logger(&LINES).unwrap();
    log::set_max_level(LevelFilter::Trace);
    let github = GitHub::start();
    github.hide(TOKEN);
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    let key = SecretKey::generate().unwrap().public();
    let linked = LinkedRepository {
        api: github.url().parse().unwrap(),
        ..LinkedRepository::new(
            "apps".parse().unwrap(),
            REPOSITORY.parse().unwrap(),
            vec![key],
        )
    };
    store.add_repository(&linked).unwrap();
    store
        .set_token(&linked, &Token::read(TOKEN.as_bytes()).unwrap())
        .unwrap();
    sync::sync(&store, &linked).unwrap();
    assert_eq!(github.check_token(TOKEN), 1);
    let lines = LINES.0.lock().unwrap();
    // It has something about that question.
    assert!(lines.contains(&github.url()), "{lines}");
    assert!(!lines.contains("TRACE"), "{lines}");
    assert!(!has_secret(lines.as_bytes(), TOKEN), "{lines}");
}
