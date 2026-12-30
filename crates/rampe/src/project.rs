//! `rampe project`: opening branches of git repositories in an editor, and sending changes back.

use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use clap::Subcommand;
use rampe_core::login::{self, SearchPath};
use rampe_core::model::{Id, shell_word};
use rampe_core::project::{
    Address, Agreed, Branch, Closed, Got, Offered, OnlyHere, Opening, Patience, Project, Projects,
    Sending, Whereabouts, Worktree, described as sizes, going_text, kept_text,
};
use rampe_core::release::Release;
use rampe_core::run::Outcome;
use rampe_core::store::{ReleaseRef, Store};
use rampe_core::{Error, Kind, Result};
use serde_json::json;

use crate::network::ask;
use crate::output::{self, Output};
use crate::{APP_FAILED, Signals, Switch, exit_code};

/// Files that went with a worktree and are named in the text.
const MOST_NAMED: usize = 20;

#[derive(Subcommand)]
pub enum Command {
    /// Clone a git repository, to open its branches here. Says what that means and asks. Whoever
    /// can push there can then run programs on this computer.
    Add {
        /// `https://…`, `ssh://…`, `git@host:path` or a directory.
        #[arg(allow_hyphen_values = true)]
        url: String,
        /// Default: the last part of the address.
        #[arg(long)]
        name: Option<Id>,
        /// Where its worktrees go. Default: `~/Rampe/<name>`.
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Don't ask.
        #[arg(long)]
        yes: bool,
    },
    /// List the projects.
    List,
    /// List the branches of a project, the newest first.
    Branches {
        name: Id,
        /// Don't ask the repository, and show what is known.
        #[arg(long)]
        offline: bool,
    },
    /// Show what was changed and not sent, and what is new on the branches. Default: everything
    /// that is open.
    Status {
        name: Option<Id>,
        #[arg(allow_hyphen_values = true)]
        branch: Option<String>,
        /// Don't ask the repository, and show what is known.
        #[arg(long)]
        offline: bool,
        /// Say how a release stands to the projects here, and what opening it would do. Asks no
        /// repository. RELEASE is an id or the start of one.
        #[arg(long, value_name = "RELEASE", conflicts_with_all = ["name", "branch", "offline"])]
        release: Option<String>,
    },
    /// Open a branch in its worktree with the program that its `rampe.toml` names, and wait until
    /// that ends. Ctrl-C ends the waiting and not the program.
    Open {
        #[arg(required_unless_present = "release")]
        name: Option<Id>,
        #[arg(allow_hyphen_values = true, required_unless_present = "release")]
        branch: Option<String>,
        /// Open the branch that a release names, with everything up to the commit of the release.
        /// Finds the project by itself. RELEASE is an id or the start of one.
        #[arg(long, value_name = "RELEASE", conflicts_with_all = ["name", "branch"])]
        release: Option<String>,
        /// Also if no release has the compiled files that fit to it.
        #[arg(long)]
        anyway: bool,
    },
    /// Commit everything that was changed and push it to a side branch, `rampe/<branch>/<n>`.
    Send {
        name: Id,
        #[arg(allow_hyphen_values = true)]
        branch: String,
        /// What this is about, for whoever takes it over. Default: the names of the files.
        #[arg(long, short, allow_hyphen_values = true)]
        message: Option<String>,
        /// Also send files over 50 MB.
        #[arg(long)]
        large: bool,
    },
    /// Bring new commits of the branch into its worktree. Changes that were not sent have to be
    /// sent first.
    Get {
        name: Id,
        #[arg(allow_hyphen_values = true)]
        branch: String,
    },
    /// Start again where the branch is now, on the next side branch. The one before stays.
    Again {
        name: Id,
        #[arg(allow_hyphen_values = true)]
        branch: String,
    },
    /// Whether the window sends changes by itself when files have been quiet for a while.
    Auto { name: Id, switch: Switch },
    /// Remove the worktree of a branch. Not while something in it was never sent. Asks if there is
    /// something that git ignores.
    Close {
        name: Id,
        #[arg(allow_hyphen_values = true)]
        branch: String,
        /// Also what git ignores, whatever it is.
        #[arg(long)]
        yes: bool,
    },
    /// Remove a project with its clone and its worktrees. Not while something was never sent. Asks
    /// if there is something that git ignores.
    Remove {
        name: Id,
        /// Also what git ignores, whatever it is.
        #[arg(long)]
        yes: bool,
    },
}

pub fn project(store: &Store, command: Command, json: bool) -> Result<(Output, u8)> {
    // Before anything is started that would have to be stopped.
    let command = match command {
        Command::Add {
            url,
            name,
            dir,
            yes,
        } => {
            let url = Address::typed(&url)?;
            if !yes {
                let question = output::printable(&Projects::question(&url));
                ask(&format!("{question}\n\nAdd it?"), json)?;
            }
            Add { url, name, dir }.into()
        }
        other => Ready::Other(other),
    };
    let signals = Signals::watch()?;
    signals.hold();
    let path = SearchPath::from_shell(&login::shell(), &|| !signals.has_stopped());
    let projects = Projects::new(store.clone(), path);
    let progress = Progress::default();
    let progress = |line: &str| progress.show(line);
    let patience = Patience::of_a_person(&signals.stop).telling(&progress);
    let output = match command {
        Ready::Add(Add { url, name, dir }) => {
            eprintln!("cloning {}", output::printable(url.as_str()));
            let project = projects.add(&url, name, dir.as_deref(), patience)?;
            let text = format!(
                "added {}\n`rampe project branches {}` lists what can be opened\n",
                described(&project),
                project.name
            );
            Output::new(json!(project), text).and("done", &"added")
        }
        Ready::Other(command) => return execute(&projects, command, &signals, patience, json),
    };
    Ok((output, 0))
}

/// One line on the terminal that is written over itself. Nothing if nobody looks at one.
#[derive(Default)]
struct Progress(AtomicBool);

impl Progress {
    fn show(&self, line: &str) {
        if std::io::stderr().is_terminal() {
            eprint!("\r\x1b[K{}", output::printable(line));
            self.0.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if self.0.load(Ordering::Relaxed) {
            eprint!("\r\x1b[K");
        }
    }
}

struct Add {
    url: Address,
    name: Option<Id>,
    dir: Option<PathBuf>,
}

enum Ready {
    Add(Add),
    Other(Command),
}

impl From<Add> for Ready {
    fn from(add: Add) -> Self {
        Ready::Add(add)
    }
}

fn execute(
    projects: &Projects,
    command: Command,
    signals: &Signals,
    patience: Patience<'_>,
    json: bool,
) -> Result<(Output, u8)> {
    let output = match command {
        Command::Add { .. } => unreachable!("done before"),
        Command::List => list(projects)?,
        Command::Branches { name, offline } => {
            let error = fetch(projects, &name, offline, patience)?;
            let branches = projects.branches(&name, patience)?;
            let text = match branches.is_empty() {
                true => format!("`{name}` has no branches\n"),
                false => output::table(branches.iter().map(branch_row).collect()),
            };
            let json = json!({"project": name, "branches": branches, "error": error});
            Output::new(json, text)
        }
        Command::Status {
            name,
            branch,
            offline,
            release,
        } => match release {
            Some(release) => standing(projects, &release, patience)?,
            None => status(projects, name, branch, offline, patience)?,
        },
        Command::Open {
            name,
            branch,
            release,
            anyway,
        } => {
            let what = match (name, branch, release) {
                (_, _, Some(release)) => What::Release(find(projects.store(), &release)?),
                (Some(name), Some(branch), None) => What::Branch(name, branch),
                _ => return Err(Error::invalid("say which branch or which release to open")),
            };
            return open(projects, what, anyway, &signals.stop, patience);
        }
        Command::Send {
            name,
            branch,
            message,
            large,
        } => {
            let sending = Sending {
                message: message.as_deref(),
                large,
            };
            let sent = projects.send(&name, &branch, sending, patience)?;
            let short = &sent.commit[..10];
            let text = match (sent.pushed, sent.files) {
                (false, _) => "there is nothing to send\n".to_owned(),
                (true, 0) => format!("sent what was committed as {short} to {}\n", sent.side),
                (true, 1) => format!("sent 1 file as {short} to {}\n", sent.side),
                (true, n) => format!("sent {n} files as {short} to {}\n", sent.side),
            };
            let text = match sent.message_unused {
                true => format!(
                    "{text}your message was not used, because there was nothing new to commit with it\n"
                ),
                false => text,
            };
            for remark in &sent.remarks {
                eprintln!("{}", output::printable(&output::continued(remark)));
            }
            let text = text + &kept(&sent.kept);
            let done = if sent.pushed { "sent" } else { "unchanged" };
            Output::new(json!(sent), text).and("done", &done)
        }
        Command::Get { name, branch } => {
            let got = projects.get_new(&name, &branch, patience)?;
            let tree = after(projects, &name, &branch)?;
            let (said, code) = got_text(&got, &tree);
            return Ok((with_got(with_tree(&tree, &said), &got), code));
        }
        Command::Again { name, branch } => {
            let again = projects.again(&name, &branch, patience)?;
            let tree = after(projects, &name, &branch)?;
            let (done, said) = match again.new {
                true => (
                    "started",
                    format!("started again on {}, {} stays\n", again.side, again.before),
                ),
                false => (
                    "unchanged",
                    "there is nothing new to start from\n".to_owned(),
                ),
            };
            with_tree(&tree, &said)
                .and("done", &done)
                .and("before", &again.before)
        }
        Command::Auto { name, switch } => {
            let auto = switch == Switch::On;
            let project = projects.set_auto(&name, auto, patience)?;
            let text = match auto {
                true => {
                    format!("the window sends changes in `{name}` by itself, while it is open\n")
                }
                false => format!("changes in `{name}` are sent only when somebody says so\n"),
            };
            Output::new(json!(project), text)
        }
        Command::Close { name, branch, yes } => {
            let agreed = match yes {
                true => Vec::new(),
                false => agree(projects, &name, Some(&branch), signals, patience, json)?,
            };
            let agreed = if yes {
                Agreed::ToAll
            } else {
                Agreed::To(&agreed)
            };
            let closed = projects.close(&name, &branch, agreed, patience)?;
            Output::new(json!(closed), closed_text(&closed))
                .and("project", &name)
                .and("done", &"closed")
        }
        Command::Remove { name, yes } => {
            let agreed = match yes {
                true => Vec::new(),
                false => agree(projects, &name, None, signals, patience, json)?,
            };
            let agreed = if yes {
                Agreed::ToAll
            } else {
                Agreed::To(&agreed)
            };
            let closed = projects.remove(&name, agreed, patience)?;
            let mut text: String = closed.iter().map(closed_text).collect();
            text += &format!("removed the project `{name}`. What was sent is at the remote\n");
            let json = json!({"project": name, "done": "removed", "closed": closed});
            Output::new(json, text)
        }
    };
    Ok((output, 0))
}

/// Asks whether what is nowhere else may go. Nothing is asked if there is nothing like that.
fn agree(
    projects: &Projects,
    name: &Id,
    branch: Option<&str>,
    signals: &Signals,
    patience: Patience<'_>,
    json: bool,
) -> Result<Vec<OnlyHere>> {
    let all = projects.before_closing(name, branch, patience)?;
    if all.is_empty() {
        return Ok(all);
    }
    let what = going_text(&all);
    if json || !std::io::stdin().is_terminal() {
        return Err(Error::busy(format!(
            "{what}. Nothing was removed. With --yes it goes too"
        )));
    }
    // Ctrl-C ends the question.
    signals.let_go();
    let question = format!("{what}\n\nRemove it from this computer?");
    let answer = ask(&output::printable(&question), json);
    signals.hold();
    answer.map(|()| all)
}

fn described(project: &Project) -> String {
    let Project { name, url, dir, .. } = project;
    format!("`{name}` from {url}, worktrees go to {}", dir.display())
}

fn list(projects: &Projects) -> Result<Output> {
    let mut rows = Vec::new();
    let mut all = Vec::new();
    for project in projects.list()? {
        let open = projects.open_branches(&project.name)?;
        rows.push(vec![
            project.name.to_string(),
            project.url.to_string(),
            match open.is_empty() {
                true => "nothing open".to_owned(),
                false => format!("open: {}", open.join(", ")),
            },
            if project.auto { "sends by itself" } else { "" }.to_owned(),
        ]);
        let mut json = json!(project);
        json["open"] = json!(open);
        all.push(json);
    }
    let text = match rows.is_empty() {
        true => "no projects yet, `rampe project add URL` adds one\n".to_owned(),
        false => output::table(rows),
    };
    let unreadable = unreadable(projects)?;
    Ok(Output::new(
        json!({"projects": all, "unreadable": unreadable}),
        text,
    ))
}

/// Warns about projects that are left out.
fn unreadable(projects: &Projects) -> Result<Vec<serde_json::Value>> {
    let broken = projects.unreadable()?.into_iter();
    let broken = broken.map(|(name, e)| {
        let why = output::printable(&output::continued(&e.message));
        eprintln!("warning: the project `{name}` is left out: {why}");
        json!({"project": name, "reason": e.message})
    });
    Ok(broken.collect())
}

/// Asks the repository, and says so if that doesn't work. What is known is shown all the same.
fn fetch(
    projects: &Projects,
    name: &Id,
    offline: bool,
    patience: Patience<'_>,
) -> Result<Option<String>> {
    if offline {
        projects.get(name)?;
        return Ok(None);
    }
    match projects.fetch(name, patience) {
        Err(e) if e.kind == Kind::Unreachable && !signalled(&patience) => {
            let why = output::printable(&output::continued(&e.message));
            eprintln!("warning: `{name}`: {why}");
            Ok(Some(e.message))
        }
        other => other.map(|_| None),
    }
}

fn signalled(patience: &Patience<'_>) -> bool {
    patience.stop.load(Ordering::Relaxed)
}

fn branch_row(branch: &Branch) -> Vec<String> {
    let mut title = branch.subject.clone();
    if let Some(release) = &branch.release {
        title += &format!(" (release: {})", release.title);
    }
    vec![
        branch.branch.clone(),
        if branch.open { "open" } else { "" }.to_owned(),
        age(branch.committed),
        branch.author.clone(),
        title,
    ]
}

fn age(at: jiff::Timestamp) -> String {
    let seconds = jiff::Timestamp::now().as_second() - at.as_second();
    let (number, unit) = match seconds.max(0) {
        s @ 0..3600 => (s / 60, "minute"),
        s @ 3600..86400 => (s / 3600, "hour"),
        s => (s / 86400, "day"),
    };
    format!("{} ago", counted(number as usize, unit))
}

fn counted(number: usize, what: &str) -> String {
    match number {
        1 => format!("1 {what}"),
        n => format!("{n} {what}s"),
    }
}

fn status(
    projects: &Projects,
    name: Option<Id>,
    branch: Option<String>,
    offline: bool,
    patience: Patience<'_>,
) -> Result<Output> {
    let all = match &name {
        Some(name) => vec![projects.get(name)?],
        None => projects.list()?,
    };
    let mut text = String::new();
    let mut documents = Vec::new();
    for project in all {
        let error = fetch(projects, &project.name, offline, patience)?;
        let trees = match &branch {
            Some(branch) => vec![projects.status(&project.name, branch, patience)?],
            None => projects.worktrees(&project.name, patience)?,
        };
        if trees.is_empty() {
            text += &format!("{}: nothing is open\n", project.name);
        }
        let mut shown = Vec::new();
        for tree in &trees {
            let ignored = projects.only_here(&project.name, &tree.branch, patience)?;
            text += &tree_text(tree);
            if !ignored.is_empty() {
                text += &format!(
                    "  only on this computer, git ignores it: {}\n",
                    some_sizes(&ignored)
                );
            }
            let mut json = json!(tree);
            json["ignored"] = json!(ignored);
            shown.push(json);
        }
        let mut json = json!(project);
        json["worktrees"] = json!(shown);
        json["error"] = json!(error);
        documents.push(json);
    }
    if text.is_empty() {
        text = "no projects yet, `rampe project add URL` adds one\n".to_owned();
    }
    let unreadable = match name {
        Some(_) => Vec::new(),
        None => unreadable(projects)?,
    };
    Ok(Output::new(
        json!({"projects": documents, "unreadable": unreadable}),
        text,
    ))
}

fn some_sizes(all: &[OnlyHere]) -> String {
    let some = &all[..all.len().min(MOST_NAMED)];
    match all.len() - some.len() {
        0 => sizes(some),
        more => format!("{} and {more} more, --json names them all", sizes(some)),
    }
}

/// Where Rampe has put files of the person's.
fn kept(files: &[PathBuf]) -> String {
    match files.is_empty() {
        true => String::new(),
        false => format!("{}\n", kept_text(files)),
    }
}

/// A few lines about a worktree.
fn tree_text(tree: &Worktree) -> String {
    let (project, branch) = (&tree.project, &tree.branch);
    let running = if tree.running { ", open now" } else { "" };
    let mut text = format!("{project} {branch}{running}\n  {}\n", tree.dir.display());
    let mut line = |line: &str| text += &format!("  {}\n", output::continued(line));
    if let Some(release) = &tree.release {
        line(&format!(
            "at the release {}: {}",
            release.name, release.title
        ));
    }
    if let Some(trouble) = &tree.trouble {
        line(trouble);
    }
    if !tree.changed.is_empty() {
        line(&format!(
            "{} not sent:",
            counted(tree.changed.len(), "changed file")
        ));
        for change in tree.changed.iter().take(20) {
            let kind = json!(change.kind);
            line(&format!(
                "  {} {}",
                kind.as_str().unwrap_or_default(),
                change.path
            ));
        }
        if tree.changed.len() > 20 {
            line(&format!("  and {} more", tree.changed.len() - 20));
        }
    }
    if tree.unsent > 0 {
        line(&format!("{} not sent", counted(tree.unsent, "commit")));
    }
    if tree.own > tree.unsent {
        let side = tree.side.as_deref().unwrap_or("a side branch");
        line(&format!(
            "{} sent to {side}",
            counted(tree.own - tree.unsent, "commit")
        ));
    }
    if !tree.has_unsent() && tree.trouble.is_none() {
        line("everything was sent");
    }
    match (tree.gone, tree.rewritten, tree.new) {
        (true, ..) => line("the branch is gone at the remote"),
        (_, true, _) if tree.own > 0 => line(&format!(
            "the branch was rewritten, `rampe project again {project} {branch}` starts where it is now"
        )),
        (_, _, 0) => {}
        (_, _, new) => line(&format!(
            "{} on the branch, `rampe project get {project} {branch}` brings them in",
            counted(new, "new commit")
        )),
    }
    if !tree.kept.is_empty() {
        line(&kept_text(&tree.kept));
    }
    let files: BTreeMap<_, _> = tree.files.iter().collect();
    for (to, placed) in files {
        line(&format!("{to} is from {}", placed.release));
    }
    text
}

/// How a worktree is once something was done with it. Ctrl-C can have come too late to stop that,
/// and then whoever pressed it hears what was done.
fn after(projects: &Projects, name: &Id, branch: &str) -> Result<Worktree> {
    let still = AtomicBool::new(false);
    projects.status(name, branch, Patience::of_a_person(&still))
}

fn with_tree(tree: &Worktree, said: &str) -> Output {
    Output::new(json!(tree), format!("{said}{}", tree_text(tree)))
}

fn with_got(mut output: Output, got: &Got) -> Output {
    if let serde_json::Value::Object(fields) = json!(got) {
        for (field, value) in fields {
            // How many commits is in the document of the worktree already.
            if field != "own" {
                output = output.and(&field, &value);
            }
        }
    }
    output
}

fn got_text(got: &Got, tree: &Worktree) -> (String, u8) {
    let (project, branch) = (&tree.project, &tree.branch);
    let side = tree.side.as_deref().unwrap_or("its side branch");
    // A release can be on another branch, because its own was merged and removed.
    let way = match (tree.gone, tree.has_unsent()) {
        (false, _) => format!(
            "`rampe project again {project} {branch}` starts where the branch is now, and what you sent stays on {side}"
        ),
        (true, has_unsent) => format!(
            "`{branch}` is gone at the remote, so there is nothing to start again from. {}`rampe project close {project} {branch}` removes the folder, and what you sent stays on {side}. Then the release opens in a new one",
            match has_unsent {
                true =>
                    format!("`rampe project send {project} {branch}` sends what you have. Then "),
                false => String::new(),
            }
        ),
    };
    match got {
        Got::Unchanged => ("there is nothing new\n".to_owned(), 0),
        Got::Moved => (format!("the worktree is where `{branch}` is now\n"), 0),
        Got::Merged => (
            format!("merged the new commits of `{branch}` with yours\n"),
            0,
        ),
        Got::Conflict { files } => (
            format!(
                "nothing was changed: you and `{branch}` have changed the same in\n{}{way}\n",
                files
                    .iter()
                    .map(|file| format!("  {file}\n"))
                    .collect::<String>()
            ),
            exit_code(Kind::Busy),
        ),
        Got::Rewritten { own } => (
            format!(
                "nothing was changed: `{branch}` was rewritten, and there are {} of yours on what it was before. {way}\n",
                counted(*own, "commit")
            ),
            exit_code(Kind::Busy),
        ),
    }
}

fn closed_text(closed: &Closed) -> String {
    let dir = closed.dir.display();
    let mut text = match closed.was_there {
        true => format!("closed `{}`, removed {dir}\n", closed.branch),
        false => format!(
            "closed `{}`. Its folder {dir} wasn't there. If you moved it, it still is where you put it, with everything in it\n",
            closed.branch
        ),
    };
    let names = &closed.ignored[..closed.ignored.len().min(MOST_NAMED)];
    if !names.is_empty() {
        let more = match closed.ignored.len() - names.len() {
            0 => String::new(),
            more => format!(" and {more} more, --json names them all"),
        };
        text += &format!(
            "with it went what git ignores there: {}{more}\n",
            names.join(", ")
        );
    }
    if !closed.saved_since.is_empty() {
        text += &format!(
            "somebody has saved something in {dir} since, and that is still there: {}\n",
            closed.saved_since.join(", ")
        );
    }
    text + &kept(&closed.kept)
}

/// What to open.
enum What {
    Branch(Id, String),
    Release(Box<Release>),
}

fn find(store: &Store, release: &str) -> Result<Box<Release>> {
    let found = store.find(release)?;
    let source = store.trusted(&found.source)?;
    source.release(&found.app, &found.release).map(Box::new)
}

/// How a release stands to the projects here.
fn standing(projects: &Projects, release: &str, patience: Patience<'_>) -> Result<Output> {
    let release = find(projects.store(), release)?;
    let trees = projects.all_worktrees(patience)?;
    let standing = projects.standings(&[&release], &trees, patience)?;
    let name = ReleaseRef::from(&*release);
    let Some(standing) = standing.into_iter().next() else {
        return Err(Error::unavailable(format!(
            "{name} doesn't say which branch it was made from, so it can't be opened as one"
        )));
    };
    let branch = &standing.branch;
    let project = standing.project.as_ref().map_or("", Id::as_str);
    let mut text = format!("{name} is the branch `{branch}`: ");
    let commit = match standing.is_unsettled {
        true => Whereabouts::NotHere,
        false => standing.commit,
    };
    text += &match commit {
        Whereabouts::NoProject => {
            let (from, url) = match &standing.repository {
                Some(url) => (
                    format!(", and says that it is from {url}"),
                    shell_word(url.as_str()),
                ),
                None => (String::new(), "URL".to_owned()),
            };
            format!(
                "no project here is about this app{from}. If you trust everybody who can push there, `rampe project add {url}` adds one"
            )
        }
        Whereabouts::NotHere => format!(
            "`{project}` doesn't know its commit yet, and opening the release asks the repository"
        ),
        Whereabouts::NotOnBranch => format!(
            "the branch in `{project}` doesn't have its commit, most often because it was rewritten"
        ),
        Whereabouts::OnNoBranch => {
            format!("its commit is on no branch of `{project}` that people work on")
        }
        Whereabouts::OnBranch => match (&standing.how, standing.brings) {
            (Some(Err(what)), _) => format!("it can't be opened here, because it {what}"),
            (_, None) => format!("opening it makes a folder in `{project}`"),
            (_, Some(0)) => "its folder has everything of it".to_owned(),
            (_, Some(n)) => format!("opening it brings {} in", counted(n, "commit")),
        },
    };
    if standing.in_folder && standing.commit != Whereabouts::OnBranch {
        text += &format!(
            ". Its folder has it, and `rampe project open {project} {}` opens that",
            shell_word(branch.as_str())
        );
    }
    text += "\n";
    text += &standing
        .worktree
        .as_ref()
        .map(tree_text)
        .unwrap_or_default();
    let (label, why_not) = match &standing.how {
        Some(Ok(label)) => (Some(label), None),
        Some(Err(why)) => (None, Some(why)),
        None => (None, None),
    };
    Ok(Output::new(json!(standing), text)
        .and("label", &label)
        .and("why_not", &why_not))
}

fn open(
    projects: &Projects,
    what: What,
    anyway: bool,
    stop: &AtomicBool,
    patience: Patience<'_>,
) -> Result<(Output, u8)> {
    let go_on = || match signalled(&patience) {
        true => ControlFlow::Break(()),
        false => ControlFlow::Continue(()),
    };
    let tell = |line: &str| eprintln!("{}", output::printable(line));
    let offered = Offered {
        tell: &tell,
        go_on: &go_on,
    };
    let opening = Opening { anyway };
    let is_release = matches!(what, What::Release(_));
    let (name, branch, got, opened) = match what {
        What::Branch(name, branch) => {
            let opened = projects.open(&name, &branch, opening, &offered, patience)?;
            (name, branch, None, Some(opened))
        }
        What::Release(release) => {
            let done = projects.open_release(&release, opening, &offered, patience)?;
            (done.project, done.branch, done.got, done.opened)
        }
    };
    let (name, branch) = (&name, branch.as_str());
    let Some(opened) = opened else {
        let tree = after(projects, name, branch)?;
        let got = got.unwrap_or(Got::Unchanged);
        let (said, code) = got_text(&got, &tree);
        return Ok((with_got(with_tree(&tree, &said), &got), code));
    };
    let remarks = opened.remarks().to_vec();
    for remark in &remarks {
        eprintln!("{}", output::printable(&output::continued(remark)));
    }
    if let Some(got @ (Got::Moved | Got::Merged)) = &got {
        tell(match got {
            Got::Moved => "the folder is at the commit of the release now",
            _ => "merged the commits of the release with yours",
        });
    }
    tell(&format!(
        "opened {}, what it prints goes to {}",
        opened.dir().display(),
        opened.log().display()
    ));
    let outcome = opened.wait(stop)?;
    let (said, code) = match &outcome {
        outcome if outcome.is_success() => ("the program has ended\n".to_owned(), 0),
        Outcome::Exited { code } => (
            format!("the program has ended with exit status {code}\n"),
            APP_FAILED,
        ),
        Outcome::Killed { signal } => (
            format!("the program was ended by signal {signal}\n"),
            APP_FAILED,
        ),
        // Whoever pressed Ctrl-C wants the status too.
        _ => ("the program goes on without Rampe\n".to_owned(), 0),
    };
    let tree = after(projects, name, branch);
    let tree = tree.map_err(|e| Error::new(e.kind, format!("{}{e}", said.replace('\n', ". "))))?;
    let output = with_tree(&tree, &said)
        .and("outcome", &outcome)
        .and("remarks", &remarks);
    let output = match (&got, is_release) {
        (Some(got), _) => with_got(output, got),
        (None, true) => output.and("done", &"made"),
        (None, false) => output,
    };
    Ok((output, code))
}
