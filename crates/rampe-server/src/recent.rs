//! Work that several requests want at the same time, done once for all of them.

use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use rampe_core::Result;

/// The last answer to a question whose answer takes reading many files. Without this, a client
/// that asks a hundred times at once would keep the machine busy a hundred times.
pub struct Recent<T>(Mutex<Option<(Instant, T)>>);

impl<T> Default for Recent<T> {
    fn default() -> Self {
        Recent(Mutex::new(None))
    }
}

impl<T: Clone> Recent<T> {
    /// The answer as it was at `since` or later. One caller at a time looks for it, and those who
    /// had to wait take what the one before them found if it began to look late enough. With the
    /// time when the question came as `since`, nobody ever gets an outdated answer.
    pub fn get(&self, since: Instant, find: impl FnOnce() -> Result<T>) -> Result<T> {
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((began, answer)) = &*last
            && *began >= since
        {
            return Ok(answer.clone());
        }
        let began = Instant::now();
        let answer = find()?;
        *last = Some((began, answer.clone()));
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use super::*;

    #[test]
    fn many_questions_at_once_are_answered_together() {
        let recent = Recent::default();
        let looks = AtomicU32::new(0);
        let look = || {
            std::thread::sleep(Duration::from_millis(200));
            Ok(looks.fetch_add(1, Ordering::SeqCst))
        };
        std::thread::scope(|scope| {
            for _ in 0..50 {
                scope.spawn(|| recent.get(Instant::now(), look).unwrap());
            }
        });
        // One for the first, one for those that came while it was looking. A few more if this
        // machine is slow to start fifty threads.
        let before = looks.load(Ordering::SeqCst);
        assert!(before < 10, "{before}");
        // What is asked later is looked up again.
        assert_eq!(recent.get(Instant::now(), look).unwrap(), before);
    }
}
