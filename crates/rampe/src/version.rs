//! Which Rampe this is. Whoever builds it says from what, in `RAMPE_REVISION`: the build doesn't
//! ask git, which may not be there.

use std::sync::LazyLock;

const NUMBER: &str = env!("CARGO_PKG_VERSION");

/// For `rampe --version`: the number and the whole revision.
pub static LONG: LazyLock<String> = LazyLock::new(|| match revision() {
    Some(revision) => format!("{NUMBER} ({revision})"),
    None => format!("{NUMBER} (unknown revision)"),
});

fn revision() -> Option<&'static str> {
    option_env!("RAMPE_REVISION").filter(|r| !r.is_empty())
}

/// For the window: a commit as short as elsewhere.
#[cfg(feature = "ui")]
pub fn shown() -> String {
    let revision = revision().unwrap_or("unknown revision");
    let commit = revision.len() >= 40 && revision.bytes().take(40).all(|b| b.is_ascii_hexdigit());
    match commit {
        // Behind the id it may say that there were changes.
        true => format!("Rampe {NUMBER} · {}{}", &revision[..10], &revision[40..]),
        false => format!("Rampe {NUMBER} · {revision}"),
    }
}
