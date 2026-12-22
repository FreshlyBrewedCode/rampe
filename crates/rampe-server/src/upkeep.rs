//! Cleaning up without being asked, if `policy.toml` says so.

use std::thread::sleep;
use std::time::Duration;

use jiff::Timestamp;
use rampe_core::Result;
use rampe_core::cleanup::Pace;
use rampe_core::store::Store;

use crate::change::{Change, begin, end};

/// Looks every now and then whether a cleanup is due. One at a time, because it waits for each.
pub fn run(store: &Store, look: Duration, pace: &Pace) -> ! {
    let mut told = String::new();
    loop {
        match clean_if_due(store, pace) {
            Ok(()) => told.clear(),
            Err(e) => {
                if e.message != told {
                    eprintln!("error: the automatic cleanup failed: {e}. It is tried again");
                    told = e.message;
                }
                // Each attempt reads the whole store.
                sleep(pace.settle);
            }
        }
        sleep(look);
    }
}

fn clean_if_due(store: &Store, pace: &Pace) -> Result<()> {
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
    result.map(|_| ())
}
