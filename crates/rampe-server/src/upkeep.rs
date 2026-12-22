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
    // The same thing isn't said at every look.
    let mut told = None;
    loop {
        let tell = match clean_if_due(store, pace) {
            // Not its time, or it waits after an error.
            Ok(None) => told.clone(),
            Ok(Some(cleaned)) => explain_blocked(&cleaned.blocked_by)
                .map(|why| format!("warning: the automatic cleanup can't do its work: {why}")),
            Err(e) if e.kind == Kind::Busy => {
                Some(format!("warning: the automatic cleanup waits: {e}"))
            }
            Err(e) => Some(format!(
                "error: the automatic cleanup failed: {e}. It is tried again"
            )),
        };
        if tell != told {
            if let Some(text) = &tell {
                eprintln!("{text}");
            }
            told = tell;
        }
        sleep(look);
    }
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
