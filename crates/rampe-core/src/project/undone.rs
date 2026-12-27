//! Old versions of files that come back without anybody meaning it: with a commit that somebody
//! made while half of the files were new, or from a program that still had an old one open.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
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
    /// `done` is what doesn't happen because of it.
    pub fn refuse_half(&self, head: &str, done: &str, patience: Patience<'_>) -> Result<()> {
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
            let mut only_mine = mine.clone();
            if has_base && !had_base {
                sides.push((&half.base, &theirs, &mine));
                // Of a file that both have changed, only one version can be asked for.
                only_mine.retain(|name, _| !theirs.contains_key(name));
            }
            if has_from && half.again {
                let from = half.from.as_ref().unwrap_or(&half.base);
                sides.push((from, &only_mine, &theirs));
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
                let (mut old, mut back) = (Vec::new(), Vec::new());
                for ((name, (_, after)), now) in found {
                    // The branch itself can have gone back to it since.
                    if *commit == half.base && self.in_newest(name, head, patience)? == Some(now) {
                        continue;
                    }
                    match after {
                        Some(_) => old.push(name),
                        None => back.push(name),
                    }
                }
                let what = if !old.is_empty() {
                    format!(
                        "old ones would undo newer ones: {}. `git restore --source={} -- FILE` in that folder brings back the newer one of each",
                        self.named(old),
                        &commit[..commit.len().min(12)]
                    )
                } else if !back.is_empty() {
                    // Git has nothing to restore them from.
                    format!(
                        "old ones are there that the newer commit doesn't have any more: {}. Delete them",
                        self.named(back)
                    )
                } else {
                    continue;
                };
                return Err(Error::busy(format!(
                    "nothing was {done}, because somebody has used git in {} while the files of `{}` were half way between two commits, and now {what}. Then try again",
                    self.dir().display(),
                    self.record.branch,
                )));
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
        object_in(&self.call(patience), newest, name).map(Some)
    }

    /// The files that would be sent and have nothing of what came with new commits since: a program
    /// that still had an old version open has saved it. Or somebody means it, which nobody but them
    /// can know. With what git calls the content that the branch has.
    pub fn old_again(
        &self,
        state: &State,
        refs: &Refs,
        patience: Patience<'_>,
    ) -> Result<BTreeMap<PathBuf, String>> {
        let mut old = BTreeMap::new();
        if self.record.changes.is_empty() {
            return Ok(old);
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
        if names.is_empty() {
            return Ok(old);
        }
        // What the branch has, and not what became of it here: somebody can have committed an old
        // version before they got new commits.
        let mut newest = None;
        for base in self.record.bases.iter().rev() {
            if self.is_ancestor(base, state.commit.as_deref().unwrap_or_default(), patience)? {
                newest = Some(base);
                break;
            }
        }
        let Some(newest) = newest else {
            return Ok(old);
        };
        let mut changes = Vec::new();
        for (from, to) in &self.record.changes {
            // The branch can have been rewritten since. Then nothing but a person's git keeps these.
            let are_there = call.run(["rev-list", "--no-walk", from, to])?.is_success();
            if are_there {
                changes.push((from, to, versions(&call, from, to)?));
            }
        }
        for name in names {
            let path = self.dir().join(&name);
            let is_small = fs::symlink_metadata(&path)
                .is_ok_and(|meta| meta.is_file() && meta.len() <= LARGEST_COMPARED);
            let touched =
                |change: &&(_, _, Versions)| matches!(change.2.get(&name), Some((Some(_), _)));
            let touching: Vec<_> = changes.iter().filter(touched).collect();
            if !is_small || touching.is_empty() {
                continue;
            }
            // What the branch has taken back or removed itself is no loss.
            let Some(object) = object_in(&call, newest, &name)? else {
                continue;
            };
            if self.record.noticed.get(&shown(&name)) == Some(&object) {
                continue;
            }
            let now = fs::read(&path).unwrap_or_default();
            let is_old = |from: &str, to: &str| -> Result<bool> {
                let content = |commit: &str| -> Result<Option<Vec<u8>>> {
                    let mut object = OsString::from(format!("{commit}:"));
                    object.push(&name);
                    let args = ["cat-file", "--filters"].map(OsStr::new);
                    let answer = call.run(args.into_iter().chain([object.as_os_str()]))?;
                    Ok(answer.is_success().then_some(answer.out))
                };
                // A later change can have taken back what this one had brought. And somebody can
                // have left out some of it on purpose when they merged.
                let Some(before) = content(from)? else {
                    return Ok(false);
                };
                for after in [to, newest.as_str()] {
                    match content(after)? {
                        // It went, and came back as another one.
                        None if after == to => {}
                        Some(after) if after != before && is_from_before(&before, &after, &now) => {
                        }
                        _ => return Ok(false),
                    }
                }
                Ok(true)
            };
            for (from, to, _) in touching {
                if is_old(from, to)? {
                    old.insert(name, object);
                    break;
                }
            }
        }
        Ok(old)
    }

    /// Repositories that somebody has committed as they lie there. Git has only their names then,
    /// so whoever gets the commit has an empty directory. A real submodule says where it comes from.
    pub fn refuse_inner(&self, head: &str, patience: Patience<'_>) -> Result<()> {
        let call = self.call(patience);
        let Some(base) = self.record.bases.last() else {
            return Ok(());
        };
        let common = call.run(["merge-base", base, head])?;
        if !common.is_success() {
            return Ok(());
        }
        let new = differences(&call, &text(&common.out), head)?.into_iter();
        let new = new.filter(|file| is_module(&file.after) && !is_module(&file.before));
        let mut new: Vec<_> = new.map(|file| file.name.path().to_owned()).collect();
        if new.is_empty() {
            return Ok(());
        }
        let blob = format!("--blob={head}:.gitmodules");
        let wanted = r"^submodule\..*\.path$";
        let known = call.run(["config", "--null", &blob, "--get-regexp", wanted])?;
        if known.is_success() {
            let known = known.out.split(|b| *b == 0);
            let known = known.filter_map(|entry| entry.splitn(2, |b| *b == b'\n').nth(1));
            let known: BTreeSet<_> = known.collect();
            new.retain(|name| !known.contains(name.as_os_str().as_bytes()));
        }
        if new.is_empty() {
            return Ok(());
        }
        Err(Error::busy(format!(
            "nothing was sent, because a commit has repositories in it of which git would send only the names: {}. Move them somewhere else, and take them out of the commit with `git rm --cached NAME` and `git commit`",
            self.named(new)
        )))
    }
}

/// What git calls the content of a file in a commit.
fn object_in(call: &Call<'_>, commit: &str, name: &Path) -> Result<Option<String>> {
    let mut object = OsString::from(format!("{commit}:"));
    object.push(name);
    let args = ["rev-parse", "--verify", "--quiet"].map(OsStr::new);
    let answer = call.run(args.into_iter().chain([object.as_os_str()]))?;
    Ok(answer.is_success().then(|| text(&answer.out)))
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
