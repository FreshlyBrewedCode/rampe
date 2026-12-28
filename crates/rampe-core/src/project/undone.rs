//! What is in a commit without anybody meaning it: old versions of files, if somebody has made it
//! while half of them were new, and repositories of which git would send only the names.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::error::{Error, Kind, Result};

use super::git::{Call, Patience, text};
use super::moving::{Object, differences, hashes, is_module};
use super::tree::Tree;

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
