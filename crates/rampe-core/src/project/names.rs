//! Names that Rampe makes from the name of a branch: its side branches and its directory.

use std::collections::BTreeSet;

use icu_normalizer::ComposingNormalizerBorrowed;

use crate::error::{Error, Result};
use crate::worktree::as_a_mac_reads;

/// What every side branch starts with. Nothing else is ever pushed.
const SIDE: &str = "rampe/";

/// Bytes of a directory's name. Editors put long paths below it.
const LONGEST: usize = 80;

/// `rampe/<branch>/<number>`: where a person's changes to a branch go. Whoever pushes needs one of
/// these, so nothing can be pushed anywhere else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Side {
    branch: String,
    number: u32,
}

impl Side {
    pub fn new(branch: &str, number: u32) -> Self {
        let branch = branch.to_owned();
        Side { branch, number }
    }

    /// The side branch of `branch` with this name, if it is one.
    pub fn parse(name: &str, branch: &str) -> Option<Self> {
        let number = name.strip_prefix(SIDE)?.strip_prefix(branch)?;
        let number = number.strip_prefix('/')?;
        let side = Side::new(branch, number.parse().ok()?);
        // `01` and `+1` are numbers too.
        (side.name() == name).then_some(side)
    }

    pub fn name(&self) -> String {
        format!("{SIDE}{}/{}", self.branch, self.number)
    }

    pub fn number(&self) -> u32 {
        self.number
    }

    /// Its full name, here and at the remote.
    pub fn reference(&self) -> String {
        format!("refs/heads/{}", self.name())
    }

    /// The next one for `branch` that isn't among the names of the branches here and at the
    /// remote, and that can be there next to them: git can't have `a` together with `a/b`.
    pub fn next<'a>(branch: &str, known: impl IntoIterator<Item = &'a str>) -> Result<Self> {
        let known: BTreeSet<String> = known.into_iter().map(as_a_mac_reads).collect();
        let own = as_a_mac_reads(branch);
        let start = format!("{SIDE}{own}/");
        let mut above = start.trim_end_matches('/');
        loop {
            if known.contains(above) {
                return Err(Error::unavailable(format!(
                    "the repository has a branch `{above}`, and git can't have `{start}1` next to it. So there is no place for changes to `{branch}` until that one is gone or has another name"
                )));
            }
            match above.rsplit_once('/') {
                Some((next, _)) => above = next,
                None => break,
            }
        }
        // What is in `rampe/a/1/…` or in `a/1`, whose side branches would be there, takes 1 too.
        let taken = |start: &str| -> BTreeSet<u32> {
            let names = known.iter().filter_map(|name| name.strip_prefix(start));
            let numbers = names.filter_map(|name| name.split('/').next()?.parse().ok());
            numbers.collect()
        };
        let sides = taken(&start);
        let branches = taken(&format!("{own}/"));
        let mut number = sides.last().map_or(1, |last| last.saturating_add(1));
        while branches.contains(&number) {
            number = number.saturating_add(1);
        }
        Ok(Side::new(branch, number))
    }
}

/// Whether this is the name of a side branch, or of one that would be in their way.
pub(crate) fn is_side(name: &str) -> bool {
    name.starts_with(SIDE) || Some(name) == SIDE.strip_suffix('/')
}

/// A directory for a branch, which is a single name without anything in it that a disk, a shell or
/// an editor could take for something else. `a/b` is `a-b`, so that it is never inside of `a`.
/// Another number is added if a name in `taken` would be the same on the disk of a Mac.
pub(super) fn directory<'a>(branch: &str, taken: impl IntoIterator<Item = &'a str>) -> String {
    let taken: BTreeSet<String> = taken.into_iter().map(as_a_mac_reads).collect();
    let name = ComposingNormalizerBorrowed::new_nfc().normalize(branch);
    let name: String = name
        .chars()
        .map(|c| match c.is_alphanumeric() || "-_+.".contains(c) {
            true => c,
            false => '-',
        })
        .collect();
    let mut name = name.trim_matches(['.', '-']);
    while name.len() > LONGEST {
        let end = name.char_indices().next_back().map_or(0, |(at, _)| at);
        name = name[..end].trim_end_matches(['.', '-']);
    }
    let name = if name.is_empty() { "branch" } else { name };
    let mut names =
        std::iter::once(name.to_owned()).chain((2u32..).map(|number| format!("{name}-{number}")));
    names
        .find(|name| !taken.contains(&as_a_mac_reads(name)))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_is_one_safe_name() {
        for (branch, expected) in [
            ("main", "main"),
            ("islands/caves", "islands-caves"),
            ("a/../b", "a-..-b"),
            ("..", "branch"),
            ("../../etc", "etc"),
            ("/", "branch"),
            ("-rf", "rf"),
            (".git", "git"),
            (".hidden/x", "hidden-x"),
            ("a b;c$(d)\"'`\\", "a-b-c--d"),
            ("v1.2_x+y", "v1.2_x+y"),
            ("\u{202e}x\u{200d}y\n", "x-y"),
            ("e\u{301}t\u{e9}", "\u{e9}t\u{e9}"),
            ("\u{5cf6}/\u{6d1e}", "\u{5cf6}-\u{6d1e}"),
        ] {
            assert_eq!(directory(branch, []), expected, "{branch:?}");
        }
        let long = directory(&"\u{5cf6}".repeat(200), []);
        assert!(long.len() <= LONGEST && !long.is_empty());
    }

    #[test]
    fn directories_dont_collide_on_a_mac() {
        for (branch, taken) in [
            ("a/b", "a-b"),
            ("Main", "main"),
            ("stra\u{df}e", "STRASSE"),
            ("\u{e9}t\u{e9}", "E\u{301}TE\u{301}"),
        ] {
            let name = directory(branch, [taken]);
            assert!(name.ends_with("-2"), "{branch}: {name}");
            let again = directory(branch, [taken, name.as_str()]);
            assert!(again.ends_with("-3"), "{branch}: {again}");
        }
    }

    #[test]
    fn side_branches_are_only_what_they_look_like() {
        let side = Side::parse("rampe/a/b/12", "a/b").unwrap();
        assert_eq!(side.reference(), "refs/heads/rampe/a/b/12");
        for name in [
            "rampe/a/b",
            "rampe/a/b/",
            "rampe/a/b/x",
            "rampe/a/b/01",
            "rampe/a/b/+1",
            "rampe/a/b/-1",
            "rampe/a/b/1/2",
            "a/b/1",
            "xrampe/a/b/1",
            "main",
            "rampe/a/bc/1",
            "",
        ] {
            assert_eq!(Side::parse(name, "a/b"), None, "{name}");
        }
    }

    #[test]
    fn the_next_number_is_free_and_fits() {
        let next = |branch: &str, known: &[&str]| {
            Side::next(branch, known.iter().copied()).map(|side| side.name())
        };
        assert_eq!(next("a", &["a", "main"]).unwrap(), "rampe/a/1");
        assert_eq!(
            next("a", &["a", "rampe/a/1", "rampe/a/7"]).unwrap(),
            "rampe/a/8"
        );
        // Those of another branch don't count, unless a Mac takes it for the same.
        assert_eq!(
            next("a", &["rampe/ab/3", "rampe/a/b/4"]).unwrap(),
            "rampe/a/1"
        );
        assert_eq!(next("a", &["rampe/A/3"]).unwrap(), "rampe/a/4");
        // `a/2` will want `rampe/a/2/1`.
        assert_eq!(
            next("a", &["rampe/a/1", "a/2", "a/3/x"]).unwrap(),
            "rampe/a/4"
        );
        assert_eq!(next("a", &["rampe/a/1/1"]).unwrap(), "rampe/a/2");
        for known in [&["rampe"][..], &["rampe/a"], &["Rampe"]] {
            let error = next("a", known).unwrap_err();
            assert!(error.message.contains("no place"), "{error}");
        }
        // The side branch of `a` came first.
        assert!(next("a/1", &["rampe/a/1"]).is_err());
    }
}
