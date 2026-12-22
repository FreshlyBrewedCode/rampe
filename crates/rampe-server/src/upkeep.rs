//! Cleaning up without being asked, if `policy.toml` says so.

use std::thread::sleep;
use std::time::Duration;

use jiff::Timestamp;
use rampe_core::cleanup::{Cleaned, Pace, explain_blocked};
use rampe_core::store::Store;
use rampe_core::{Kind, Result};

use crate::change::{Change, begin, end};

/// Looks every now and then whether a cleanup is due. One at a time, because it waits for each.
pub fn run(store: &Store, look: Duration, pace: &Pace) -> ! {
    // What was said last, each with what tells it from something new. The same isn't said again at
    // every look, also if only its numbers differ.
    let mut told: Vec<(String, String)> = Vec::new();
    loop {
        let tell = match clean_if_due(store, pace) {
            // Not its time, or it waits after an error.
            Ok(None) => None,
            Ok(Some(cleaned)) => Some(left_over(&cleaned)),
            Err(e) => {
                let text = match e.kind {
                    Kind::Busy => format!("warning: the automatic cleanup waits: {e}"),
                    _ => format!("error: the automatic cleanup failed: {e}. It is tried again"),
                };
                Some(vec![(text.clone(), text)])
            }
        };
        if let Some(tell) = tell {
            for (what, text) in &tell {
                if told.iter().all(|(said, _)| said != what) {
                    eprintln!("{text}");
                }
            }
            told = tell;
        }
        sleep(look);
    }
}

/// What somebody should know about a store after a cleanup.
fn left_over(cleaned: &Cleaned) -> Vec<(String, String)> {
    let mut tell = Vec::new();
    if let Some(why) = explain_blocked(&cleaned.blocked_by) {
        let text = format!("warning: the automatic cleanup can't do its work: {why}");
        tell.push((text.clone(), text));
    }
    if let Some(over) = &cleaned.over {
        let text = format!("warning: after the automatic cleanup {}", over.explain());
        tell.push(("over".to_owned(), text));
    }
    tell
}

fn clean_if_due(store: &Store, pace: &Pace) -> Result<Option<Cleaned>> {
    let mut change = Change::unasked("clean");
    let mut begun = None;
    // Nothing goes that isn't written down first, as for the changes that others ask for.
    let result = store.clean_if_due(pace, Timestamp::now(), &mut |planned| {
        change.removes(planned);
        begun = Some(begin(store, None, &change)?);
        Ok(())
    });
    if let Some(begun) = begun {
        end(store, None, begun, &change, result.as_ref().err());
    }
    result
}
