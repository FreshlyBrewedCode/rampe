//! Old versions of files that come back without anybody meaning it: with a commit that somebody
//! made while half of the files were new, or from a program that still had an old one open.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Kind, Result};

use super::Refs;
use super::git::{Call, Patience, text};
use super::moving::{Object, differences, hashes, is_module};
use super::tree::{State, Tree, shown};

/// Larger files are only compared as a whole.
const LARGEST_COMPARED: u64 = 20_000_000;

/// What each file is in two commits, by name.
type Versions = BTreeMap<PathBuf, (Option<String>, Option<String>)>;

fn versions(call: &Call<'_>, from: &str, to: &str) -> Result<Versions> {
    let all = differences(call, from, to)?.into_iter();
    let hash = |object: Option<Object>| object.map(|(_, hash)| hash);
    // Submodules are left alone.
    Ok(all
        .filter(|file| !is_module(&file.before) && !is_module(&file.after))
        .map(|file| {
            let name = file.name.path().to_owned();
            (name, (hash(file.before), hash(file.after)))
        })
        .collect())
}

impl Tree<'_> {
    /// Fails if files are half way between two commits, because somebody has committed them while
    /// Rampe was interrupted. Whoever took that over would undo what the other half is about.
    pub fn refuse_half(&self, head: &str, patience: Patience<'_>) -> Result<()> {
        let call = self.call(patience);
        for half in &self.record.half {
            let has = |commit: &str| self.is_ancestor(commit, head, patience);
            let from = match &half.from {
                Some(from) => from.clone(),
                None => {
                    let args = ["hash-object", "-t", "tree", "--stdin"];
                    let empty = call.ask(args, Vec::new())?;
                    text(&empty.or(Kind::Io, "compare two commits")?)
                }
            };
            let common = match &half.from {
                Some(from) => {
                    let common = call.run(["merge-base", from, &half.base])?;
                    match common.is_success() {
                        true => text(&common.out),
                        false => continue,
                    }
                }
                None => from.clone(),
            };
            let theirs = versions(&call, &common, &half.base)?;
            let mine = versions(&call, &common, &from)?;
            // What the branch has changed, if the commit goes on from there, and what the person
            // had, if it goes on from that.
            let has_from = half.from.as_ref().map_or(Ok(false), |from| has(from))?;
            let has_base = has(&half.base)?;
            let had_base = match &half.from {
                Some(from) => self.is_ancestor(&half.base, from, patience)?,
                None => false,
            };
            let mut sides = Vec::new();
            if has_base && !had_base {
                sides.push((&half.base, &theirs, &mine));
            }
            if has_from && half.again && !(has_base && !had_base) {
                sides.push((half.from.as_ref().unwrap_or(&half.base), &mine, &theirs));
            }
            for (commit, wanted, others) in sides {
                let names: Vec<&Path> = wanted.keys().map(PathBuf::as_path).collect();
                let now = hashes(&call, self.dir(), &names)?;
                let is_old =
                    |((name, (before, after)), now): &((&PathBuf, &(_, _)), Option<String>)| {
                        let other = others.get(*name).map_or(before, |(_, other)| other);
                        now == other && now != after
                    };
                let found = wanted.iter().zip(now).filter(is_old);
                let mut old = Vec::new();
                for ((name, _), now) in found {
                    // The branch itself can have gone back to it since.
                    if *commit == half.base && self.in_newest(name, head, patience)? == Some(now) {
                        continue;
                    }
                    old.push(name);
                }
                if !old.is_empty() {
                    let names = self.named(old);
                    return Err(Error::busy(format!(
                        "nothing was sent, because somebody has used git in {} while the files of `{}` were half way between two commits, and now old ones would undo newer ones: {names}. `git restore --source={} -- FILE` in that folder brings back the newer one of each. Then send again",
                        self.dir().display(),
                        self.record.branch,
                        &commit[..commit.len().min(12)]
                    )));
                }
            }
        }
        Ok(())
    }

    /// What git calls the content of a file in the last commit that came from the branch. None if
    /// `head` doesn't have that commit any more.
    fn in_newest(
        &self,
        name: &Path,
        head: &str,
        patience: Patience<'_>,
    ) -> Result<Option<Option<String>>> {
        let Some(newest) = self.record.bases.last() else {
            return Ok(None);
        };
        if !self.is_ancestor(newest, head, patience)? {
            return Ok(None);
        }
        let mut object = OsString::from(format!("{newest}:"));
        object.push(name);
        let args = ["rev-parse", "--verify", "--quiet"].map(OsStr::new);
        let call = self.call(patience);
        let answer = call.run(args.into_iter().chain([object.as_os_str()]))?;
        Ok(Some(answer.is_success().then(|| text(&answer.out))))
    }

    /// The files that would be sent and have nothing of what came with new commits since: a program
    /// that still had an old version open has saved it. Or somebody means it, which nobody but them
    /// can know.
    pub fn old_again(
        &self,
        state: &State,
        refs: &Refs,
        patience: Patience<'_>,
    ) -> Result<Vec<PathBuf>> {
        if self.record.changes.is_empty() {
            return Ok(Vec::new());
        }
        let call = self.call(patience);
        let mut names: BTreeSet<PathBuf> = state.changed.iter().map(|(p, _)| p.clone()).collect();
        // What was sent last, or came last.
        let sent = state.head.as_ref().and_then(|side| {
            let sent = refs
                .sent
                .get(side.as_str())
                .or(refs.remote.get(side.as_str()));
            sent.or(self.record.bases.last())
        });
        if let (Some(sent), Some(head)) = (sent, &state.commit)
            && sent != head
        {
            names.extend(versions(&call, sent, head)?.into_keys());
        }
        let mut old = Vec::new();
        if names.is_empty() {
            return Ok(old);
        }
        let mut changes = Vec::new();
        // A later change can have taken back what an earlier one had brought, so only the last
        // version counts, and whatever was there before any of them.
        let mut newest = None;
        for (from, to) in &self.record.changes {
            // Only what the commit goes on from.
            if self.is_ancestor(to, state.commit.as_deref().unwrap_or_default(), patience)? {
                changes.push((from, versions(&call, from, to)?));
                newest = Some(to);
            }
        }
        let Some(newest) = newest else {
            return Ok(old);
        };
        for name in names {
            let path = self.dir().join(&name);
            let is_small = fs::symlink_metadata(&path)
                .is_ok_and(|meta| meta.is_file() && meta.len() <= LARGEST_COMPARED);
            if !is_small || self.record.told.contains(&shown(&name)) {
                continue;
            }
            let now = fs::read(&path).unwrap_or_default();
            let is_old = |(from, files): &(&String, Versions)| -> Result<bool> {
                let Some((Some(_), Some(_))) = files.get(&name) else {
                    return Ok(false);
                };
                let content = |commit: &str| -> Result<Option<Vec<u8>>> {
                    let mut object = OsString::from(format!("{commit}:"));
                    object.push(&name);
                    let args = ["cat-file", "--filters"].map(OsStr::new);
                    let answer = call.run(args.into_iter().chain([object.as_os_str()]))?;
                    Ok(answer.is_success().then_some(answer.out))
                };
                Ok(match (content(from)?, content(newest)?) {
                    (Some(before), Some(after)) if before != after => {
                        is_from_before(&before, &after, &now)
                    }
                    _ => false,
                })
            };
            for change in &changes {
                if is_old(change)? {
                    old.push(name.clone());
                    break;
                }
            }
        }
        Ok(old)
    }
}

/// Whether a file was made from the one before a change and not from the one after it: it has none
/// of the lines that are new, or all of those that went if none are.
fn is_from_before(before: &[u8], after: &[u8], now: &[u8]) -> bool {
    fn count(text: &[u8]) -> BTreeMap<&[u8], usize> {
        let mut lines = BTreeMap::new();
        for line in text.split(|b| *b == b'\n') {
            *lines
                .entry(line.strip_suffix(b"\r").unwrap_or(line))
                .or_default() += 1;
        }
        lines
    }
    if now == before {
        return true;
    }
    let (before, after, now) = (count(before), count(after), count(now));
    let of = |lines: &BTreeMap<&[u8], usize>, line: &[u8]| lines.get(line).copied().unwrap_or(0);
    let mut new = after
        .iter()
        .filter(|(line, n)| **n > of(&before, line))
        .peekable();
    if new.peek().is_some() {
        return new.all(|(line, _)| of(&now, line) <= of(&before, line));
    }
    let mut went = before
        .iter()
        .filter(|(line, n)| **n > of(&after, line))
        .peekable();
    went.peek().is_some() && went.all(|(line, _)| of(&now, line) > of(&after, line))
}

#[cfg(test)]
mod tests {
    use super::is_from_before;

    #[test]
    fn an_old_version_is_recognized_by_its_lines() {
        let is_old = |before: &str, after: &str, now: &str| {
            is_from_before(before.as_bytes(), after.as_bytes(), now.as_bytes())
        };
        for (before, after, now) in [
            // A line came, and an editor saves what it had with one more.
            ("a\nb\n", "a\nnew\nb\n", "a\nb\nmine\n"),
            ("a\nb\n", "a\nB\n", "a\nb\nmine\n"),
            ("a\nb\n", "a\n", "a\nb\nmine\n"),
            ("a\n", "b\n", "a\n"),
            ("x\n", "x\nx\n", "x\nmine\n"),
        ] {
            assert!(is_old(before, after, now), "{after:?} {now:?}");
        }
        for (before, after, now) in [
            ("a\nb\n", "a\nnew\nb\n", "a\nnew\nb\nmine\n"),
            ("a\nb\n", "a\nnew\nnewer\nb\n", "a\nnewer\nb\n"),
            ("a\nb\n", "a\n", "a\nmine\n"),
            ("a\nb\n", "a\nB\n", "B\n"),
        ] {
            assert!(!is_old(before, after, now), "{after:?} {now:?}");
        }
    }
}
