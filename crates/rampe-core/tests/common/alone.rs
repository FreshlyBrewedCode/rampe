//! Included by the tests that publish from a git repository in their own process.

use std::sync::Once;

/// Hides the git configuration of whoever runs the tests. Their ignore rules and filters would
/// change what is published here, and it is none of the tests' business.
#[allow(unsafe_code)]
pub fn without_own_git_settings() {
    static ONCE: Once = Once::new();
    // SAFETY: other threads may only read the environment through `std`, which takes turns with
    // this. Nothing in these tests goes around it.
    ONCE.call_once(|| unsafe {
        std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    });
}
