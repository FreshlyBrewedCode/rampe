//! What a release says about its branch, and which of its compiled files an earlier release has
//! already. `docs/adr/0004-a-release-can-be-a-branch.md` has the decisions.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Kind, Result};
use crate::git::{self, Content};
use crate::login::SearchPath;
use crate::manifest::{CheckoutFile, Manifest};
use crate::model::{
    BranchName, Commit, Id, Payload, PlainPath, ReleaseCheckout, Target, is_commit, shell_word,
};
use crate::project::{Address, Patience, tip_at};
use crate::release::Release;
use crate::source::TrustedSource;
use crate::store::{ReleaseRef, Store};

/// The one manifest that says how a branch is opened.
const MANIFEST: &str = "rampe.toml";

/// How to do without.
const WITHOUT: &str = "`--no-branch` publishes it without the branch, and then nobody can open it";

/// Nobody ends it from here: a signal ends the whole process.
static GO_ON: AtomicBool = AtomicBool::new(false);

/// A compiled file that a person who opens the branch needs, and where it can come from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Compiled {
    pub target: Target,
    /// Where it goes in the worktree.
    pub file: String,
    /// The newest release here that was made from the same and has it.
    pub release: Option<ReleaseRef>,
    /// If there is none: what it is made from and what differs from that in the newest release
    /// that could have had it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
    /// If there is none: why, in words that go on from the name of the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// Where it is in the build.
    #[serde(skip)]
    pub(super) from: PlainPath,
    /// The same for two releases if it was made from the same.
    #[serde(skip)]
    key: String,
}

/// One line of [`Note`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NotedFile {
    pub target: Target,
    pub key: String,
    /// The earlier release that has it. The release's own build does if this is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<Id>,
}

/// `checkout.json` beside the record of a release that names a branch, on the computer that
/// published it: which build has the files that somebody needs who opens it. Cleanup asks for it,
/// and has no git to find it out. Nobody else hears of it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Note {
    pub files: Vec<NotedFile>,
}

/// The branch that `dir` is on, if everybody can get this commit from there. Asks the remote, and
/// starts nothing that the repository names: with the person's own settings for git, and not with
/// those of the repository.
pub(super) fn checkout(
    dir: &Path,
    manifest: &Path,
    commit: Option<&Commit>,
) -> Result<ReleaseCheckout> {
    let refuse = |what: String| Err(Error::invalid(format!("{what}. {WITHOUT}")));
    let Some(commit) = commit.filter(|c| is_commit(&c.id)) else {
        return refuse(format!(
            "{} has a [checkout], so the release says which branch it is, and there is no commit here",
            manifest.display()
        ));
    };
    if !git::is_top(dir) || manifest.file_name().is_none_or(|name| name != MANIFEST) {
        return refuse(format!(
            "{} has a [checkout], and that only counts in the {MANIFEST} at the top of the repository",
            manifest.display()
        ));
    }
    let Some(branch) = git::branch(dir) else {
        return refuse(
            "the working tree is on no branch, and people open a branch. `git switch -c NAME` makes one, then push it with `git push -u origin NAME` and publish again".to_owned(),
        );
    };
    let name: BranchName = match branch.parse() {
        Ok(name) => name,
        Err(e) => {
            return refuse(format!(
                "{e}. `git switch -c NAME` goes on in another branch, then push it with `git push -u origin NAME` and publish again"
            ));
        }
    };
    let remote = remote_of(dir, &branch);
    let Some((remote, url)) = remote else {
        return refuse(format!(
            "the repository has no remote, so nobody can get the branch `{branch}`"
        ));
    };
    let push = format!("git push {} {}", shell_word(&remote), shell_word(&branch));
    if commit.dirty {
        let names = git::changes(dir).unwrap_or_default();
        let names = names.iter().map(|path| crate::archive::shown(path));
        return refuse(format!(
            "there are changes that are not in the commit, and whoever opens `{branch}` would miss them: {}. Commit them, run `{push}` and publish again",
            crate::project::some_of(names)
        ));
    }
    if git::tip(dir, &branch).as_ref() != Some(&commit.id) {
        return refuse(
            "somebody committed or switched branches meanwhile. Publish again".to_owned(),
        );
    }
    let patience = Patience {
        network: Duration::from_secs(60),
        local: Duration::from_secs(60),
        ..Patience::of_a_person(&GO_ON)
    };
    let tip = tip_at(&SearchPath::of_this_process(), &url, &branch, patience);
    let tip = tip.map_err(|e| {
        Error::new(
            e.kind,
            format!(
                "whether `{branch}` is at `{remote}` can't be asked, so nothing was published. That goes by your own settings for git, and not by those in this repository: {e}\n{WITHOUT}"
            ),
        )
    })?;
    let short = &commit.id[..10];
    let is_there = match &tip {
        None => Some(false),
        Some(tip) if *tip == commit.id => Some(true),
        Some(tip) => git::is_ancestor(dir, &commit.id, tip),
    };
    match is_there {
        Some(true) => {}
        Some(false) => {
            return refuse(format!(
                "the commit {short} isn't on `{branch}` at `{remote}`, so nobody could open it. Run `{push}` and publish again"
            ));
        }
        None => {
            return refuse(format!(
                "`{branch}` at `{remote}` has commits that are not here, so nothing says whether {short} is among them. Run `git fetch {} {}` and publish again",
                shell_word(&remote),
                shell_word(&branch)
            ));
        }
    }
    let repository = url.parse::<Address>().ok();
    Ok(ReleaseCheckout {
        branch: name,
        repository: repository.filter(ReleaseCheckout::can_say),
    })
}

/// The remote that a branch goes to, and its address: the one that git has for it, or `origin`, or
/// the only one.
fn remote_of(dir: &Path, branch: &str) -> Option<(String, String)> {
    let all = git::remotes(dir);
    let own = git::setting(dir, &format!("branch.{branch}.remote"));
    let own = own.filter(|name| all.contains(name));
    let usual = all.iter().find(|name| *name == "origin");
    let only = all.first().filter(|_| all.len() == 1);
    let name = own.or(usual.cloned()).or(only.cloned())?;
    let url = git::setting(dir, &format!("remote.{name}.url"))?;
    // Git reads a relative one from the top of the working tree.
    let is_relative = !url.starts_with('/') && !url.contains(':');
    let url = match is_relative {
        true => dir.join(url).to_string_lossy().into_owned(),
        false => url,
    };
    Some((name, url))
}

/// All files of `[checkout]`, for every platform, without a word about other releases yet.
pub(super) fn compiled(dir: &Path, manifest: &Manifest, commit: &str) -> Result<Vec<Compiled>> {
    let files = manifest.checkout.iter().flat_map(|c| &c.files);
    let mut found = Vec::new();
    for file in files {
        let paths = made_from(file)?;
        let content = git::contents(dir, &[commit], &paths);
        let content = content.and_then(|mut found| found.remove(commit));
        let content = content.ok_or_else(|| {
            Error::new(
                Kind::Io,
                "git doesn't say what the files of [checkout] are made from",
            )
        })?;
        if let Some(missing) = content.iter().position(Option::is_none) {
            return Err(Error::invalid(format!(
                "the manifest says that `{}` is made from `{}`, and that isn't in the commit",
                file.to, paths[missing]
            )));
        }
        let from = PlainPath::try_from(&file.from)?;
        found.push(Compiled {
            target: file.target.clone(),
            file: PlainPath::try_from(&file.to)?.to_string(),
            release: None,
            changed: Vec::new(),
            why: None,
            key: key(manifest, file, &paths, &content),
            from,
        });
    }
    Ok(found)
}

fn made_from(file: &CheckoutFile) -> Result<Vec<PlainPath>> {
    file.made_from.iter().map(PlainPath::try_from).collect()
}

fn key(manifest: &Manifest, file: &CheckoutFile, paths: &[PlainPath], content: &Content) -> String {
    let mut hash = Sha256::new();
    let recipe = manifest.recipe(file).map(|recipe| recipe.key());
    hash.update(format!("{}\n{}\n", file.target, recipe.unwrap_or_default()));
    for (path, object) in paths.iter().zip(content) {
        let object = object.as_deref().unwrap_or_default();
        hash.update(format!("{object} {path}\n"));
    }
    hex::encode(&hash.finalize()[..16])
}

/// Looks for the newest release in this store that has each file.
pub(super) fn find_earlier(
    store: &Store,
    dir: &Path,
    manifest: &Manifest,
    commit: &str,
    compiled: &mut [Compiled],
) -> Result<()> {
    let files = manifest.checkout.iter().flat_map(|c| &c.files);
    let files: Vec<&CheckoutFile> = files.collect();
    if files.is_empty() {
        return Ok(());
    }
    let mut releases = TrustedSource::local(store)?.releases()?.releases;
    // Others can't look up what somebody hasn't committed.
    let is_clean = |c: &Commit| !c.dirty && is_commit(&c.id);
    releases.retain(|release| {
        let record = release.record();
        record.app.id == manifest.app.id && record.commit.as_ref().is_some_and(is_clean)
    });
    let remote = git::branch(dir).and_then(|branch| remote_of(dir, &branch));
    // Whoever opens the branch compares the commits, so one that they can't get is no use to them.
    let can_be_got = |of: &str| {
        git::is_ancestor(dir, of, commit) == Some(true)
            || (remote.as_ref()).is_some_and(|(remote, _)| git::is_at_remote(dir, remote, of))
    };
    let mut looked_into: BTreeMap<(String, PlainPath), bool> = BTreeMap::new();
    let mut manifests: BTreeMap<String, Option<Manifest>> = BTreeMap::new();
    for (file, compiled) in files.into_iter().zip(compiled) {
        let built: Vec<(&Release, &str, &Payload)> = releases
            .iter()
            .filter_map(|release| {
                let record = release.record();
                let commit = record.commit.as_ref()?;
                Some((release, commit.id.as_str(), record.build(&file.target)?))
            })
            .collect();
        let paths = made_from(file)?;
        let mut commits: Vec<&str> = built.iter().map(|(_, commit, _)| *commit).collect();
        commits.push(commit);
        let known = git::contents(dir, &commits, &paths).unwrap_or_default();
        let own = known.get(commit);
        // What is wrong with the newest that was made from the same.
        let mut why = None;
        for (release, of, payload) in &built {
            if own.is_none() || known.get(*of) != own {
                continue;
            }
            let name = ReleaseRef::from(*release);
            let then = manifests.entry((*of).to_owned()).or_insert_with(|| {
                let text = git::file_at(dir, of, MANIFEST)?;
                Manifest::parse(&text).ok()
            });
            if let Some(what) = differs(then.as_ref(), manifest, file) {
                why.get_or_insert(format!("{what} {name}"));
                continue;
            }
            if !can_be_got(of) {
                why.get_or_insert(format!(
                    "{name} has it, and its commit is on no branch at the remote, so nobody else could tell that it fits"
                ));
                continue;
            }
            // As a launcher would get it. One that is only unpacked here can't be downloaded.
            if !store.has_file(&payload.sha256) {
                why.get_or_insert(format!("the files of {name} have expired"));
                continue;
            }
            let which = (payload.sha256.to_string(), compiled.from.clone());
            let has_it = match looked_into.get(&which) {
                Some(has_it) => *has_it,
                None => {
                    let has_it = store.build_has(payload, &compiled.from)?;
                    looked_into.insert(which, has_it);
                    has_it
                }
            };
            if has_it {
                compiled.release = Some(name);
                break;
            }
            why.get_or_insert(format!("the build of {name} has no `{}`", file.from));
        }
        if compiled.release.is_some() {
            continue;
        }
        let nearest = built.iter().find(|(_, of, _)| known.contains_key(*of));
        compiled.why = Some(match (why, nearest) {
            (Some(why), _) => why,
            (_, Some((release, of, _))) => {
                let (then, now) = (&known[*of], own.into_iter().flatten());
                let pairs = paths.iter().zip(then.iter().zip(now));
                let changed = pairs.filter(|(_, (then, now))| then != now);
                compiled.changed = changed.map(|(path, _)| path.to_string()).collect();
                let names: Vec<_> = compiled.changed.iter().map(|p| format!("`{p}`")).collect();
                let has = if names.len() == 1 { "has" } else { "have" };
                let name = ReleaseRef::from(*release);
                format!("{} {has} changed since {name}", names.join(", "))
            }
            _ if built.is_empty() => format!("no release has a build for {}", file.target),
            _ => "the commits of the earlier releases are not here".to_owned(),
        });
    }
    Ok(())
}

/// What a manifest says in another way than an earlier one about how a file is made, in words that
/// a release goes on from.
fn differs(then: Option<&Manifest>, now: &Manifest, file: &CheckoutFile) -> Option<String> {
    let Some(then) = then else {
        return Some(format!("nobody can read the {MANIFEST} of"));
    };
    let target = &file.target;
    match (then.recipe(file), now.recipe(file)) {
        (Some(then), Some(now)) if then == now => None,
        (Some(then), Some(now)) if then.build != now.build => {
            Some(format!("`[build.{target}]` has changed since"))
        }
        _ => Some(format!(
            "the `[[checkout.file]]` for `{}` has changed since",
            file.to
        )),
    }
}

impl Note {
    /// About a release with builds for these platforms.
    pub(super) fn of(compiled: &[Compiled], built: &[Target]) -> Self {
        let files = compiled.iter().filter_map(|file| {
            let is_own = built.contains(&file.target);
            let release = file.release.as_ref().filter(|_| !is_own);
            // Nobody has it, so there is nothing to keep.
            (is_own || release.is_some()).then(|| NotedFile {
                target: file.target.clone(),
                key: file.key.clone(),
                release: release.map(|r| r.release.clone()),
            })
        });
        Note {
            files: files.collect(),
        }
    }
}
