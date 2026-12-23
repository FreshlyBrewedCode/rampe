//! From a manifest to a signed release in the store.

use std::fs;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::archive::{self, Packed};
use crate::error::{At, Error, Kind, Result};
use crate::files;
use crate::git;
use crate::manifest::{Build, Manifest};
use crate::model::{
    Action, BuildCommand, Commit, Payload, PayloadKind, ReleaseRecord, SourceBuild, Target,
    Variant, size_text,
};
use crate::release::{self, Release};
use crate::source::TrustedSource;
use crate::store::{ReleaseRef, Store};
use crate::worktree::SourceTree;

#[derive(Clone, Debug, Default)]
pub struct Request {
    pub manifest: PathBuf,
    /// The commit's subject if not given.
    pub title: Option<String>,
    pub notes: String,
    /// The short commit id if not given.
    pub version: Option<String>,
    /// What people call the state of the app, if the commit doesn't say it.
    pub revision: Option<String>,
    /// All that the manifest can build if empty.
    pub targets: Vec<Target>,
    /// Leaves the source out of this release, whatever the manifest says.
    pub no_source: bool,
}

/// A checked request: what would be built and what the release would say.
#[derive(Clone, Debug)]
pub struct Plan {
    pub manifest: Manifest,
    /// Where the manifest is. Its paths start here, and build commands run here.
    pub dir: PathBuf,
    pub targets: Vec<Target>,
    pub title: String,
    pub notes: String,
    pub version: String,
    pub commit: Option<Commit>,
    pub revision: Option<String>,
    /// What goes into the release as its source.
    pub source: Option<SourceTree>,
    /// What it says about that, if anything. Then it has format 3.
    pub source_build: Option<SourceBuild>,
    /// Fields of `[source]` that it leaves out, because no action that they are for is in it.
    pub unpublished: Vec<&'static str>,
}

pub fn plan(request: Request) -> Result<Plan> {
    let manifest = Manifest::read(&request.manifest)?;
    let parent = match request.manifest.parent() {
        Some(parent) if parent != Path::new("") => parent,
        _ => Path::new("."),
    };
    let dir = fs::canonicalize(parent).at(parent)?;
    let mut targets = request.targets;
    targets.sort();
    targets.dedup();
    if targets.is_empty() {
        targets = manifest.build.keys().cloned().collect();
    }
    for target in &targets {
        if !manifest.build.contains_key(target) {
            let known: Vec<_> = manifest.build.keys().map(Target::as_str).collect();
            return Err(Error::invalid(format!(
                "the manifest has no [build.{target}], only {}",
                known.join(", ")
            )));
        }
    }
    let head = git::head(&dir);
    let source = match &manifest.source {
        Some(source) if !request.no_source => Some(SourceTree::list(&dir, &source.left_out()?)?),
        _ => None,
    };
    let commit = git::commit(&dir);
    // Somebody else can commit in the same directory at any moment. The record would name that
    // commit, call it clean, and carry source without the files that it added.
    let moved = commit
        .as_ref()
        .is_some_and(|c| Some(&c.id) != head.as_ref());
    if source.is_some() && (moved || git::head(&dir) != head) {
        return Err(Error::invalid(
            "somebody committed or switched branches while the source was listed, so it may not be that of the commit. Publish again",
        ));
    }
    let version = request.version.unwrap_or_else(|| match &commit {
        Some(Commit { id, dirty }) => {
            format!("{}{}", &id[..10], if *dirty { "+changes" } else { "" })
        }
        None => files::now().strftime("%Y-%m-%d %H:%M").to_string(),
    });
    let title = request.title.unwrap_or_else(|| {
        let subject = commit.as_ref().and_then(|c| git::subject(&dir, c));
        let subject = subject.unwrap_or_default();
        let subject: String = subject
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect();
        match subject.trim() {
            "" => version.clone(),
            subject => subject.to_owned(),
        }
    });
    let mut plan = Plan {
        manifest,
        dir,
        targets,
        title,
        notes: request.notes,
        version,
        commit,
        revision: request.revision,
        source,
        source_build: None,
        unpublished: Vec::new(),
    };
    plan.describe_source()?;
    // Finds a bad title now and not after a long build.
    plan.check_texts()?;
    Ok(plan)
}

impl Plan {
    fn check_texts(&self) -> Result<()> {
        crate::model::check_line("the version", &self.version, 100)?;
        crate::model::check_line("the title", &self.title, 200)?;
        crate::model::check_text("the notes", &self.notes, 64 * 1024)?;
        self.revision
            .as_deref()
            .map_or(Ok(()), crate::model::check_revision)
    }

    fn describe_source(&mut self) -> Result<()> {
        let (Some(tree), Some(section)) = (&self.source, &self.manifest.source) else {
            return Ok(());
        };
        let actions = self.actions();
        let (mut says, unpublished) = section.says_for(&actions)?;
        says.dir = tree.dir().cloned();
        says.check(&actions)?;
        tree.check_programs(&says)?;
        self.source_build = (!says.is_empty()).then_some(says);
        self.unpublished = unpublished;
        Ok(())
    }

    pub fn build(&self, target: &Target) -> &Build {
        &self.manifest.build[target]
    }

    /// The actions that the planned targets can run.
    fn actions(&self) -> Vec<Action> {
        let mut actions = self.manifest.actions.clone();
        for action in &mut actions {
            action.run.retain(|target, _| self.targets.contains(target));
        }
        actions.retain(|action| !action.run.is_empty());
        actions
    }

    /// The variants that are for one of these actions, without a word about the others.
    fn variants(&self, actions: &[Action]) -> Vec<Variant> {
        let mut variants = self.manifest.variants.clone();
        variants.retain_mut(|variant| match &mut variant.actions {
            None => true,
            Some(of) => {
                of.retain(|id| actions.iter().any(|a| a.id == *id));
                !of.is_empty()
            }
        });
        variants
    }
}

/// Builds, packs, signs and stores. The store is locked only for the last step, so several
/// publishers can build at once. What the build commands print goes to standard error.
pub fn publish(store: &Store, plan: &Plan, progress: &mut dyn FnMut(&str)) -> Result<Release> {
    // First, because a missing key is a bad surprise after a long build.
    let key = store.secret_key()?;
    let actions = plan.actions();
    let workspace = store.workspace(&store.lock()?)?;
    let mut payloads = Vec::new();
    let mut blobs = Vec::new();
    // Before anything is built, so nothing that a build leaves can get into it.
    let mut source = None;
    if let Some(tree) = &plan.source {
        let (count, bytes) = (tree.count(), size_text(tree.bytes()));
        progress(&format!("packing the source: {count} files, {bytes}"));
        let file = workspace.path("source");
        let packed = tree.pack(&file)?;
        blobs.push((packed.sha256.clone(), file));
        source = Some(payload(PayloadKind::Source, None, packed));
    }
    for target in &plan.targets {
        let build = plan.build(target);
        if let Some(command) = &build.command {
            progress(&format!("building {target}: {}", command.words().join(" ")));
            run_build(command, &plan.dir)?;
        }
        let output = plan.dir.join(build.output.as_str());
        check_output(&output, target, &actions)?;
        progress(&format!("packing {target}: {}", build.output));
        let file = workspace.path(target.as_str());
        let packed = archive::pack(&output, &file)?;
        blobs.push((packed.sha256.clone(), file));
        payloads.push(payload(PayloadKind::Build, Some(target.clone()), packed));
    }
    payloads.extend(source);
    let created = files::now();
    let mut record = ReleaseRecord {
        format: 0,
        app: plan.manifest.app.clone(),
        release: files::timed_id(created)?,
        version: plan.version.clone(),
        title: plan.title.clone(),
        notes: plan.notes.clone(),
        created,
        commit: plan.commit.clone(),
        revision: plan.revision.clone(),
        variants: plan.variants(&actions),
        actions,
        payloads,
        source_build: plan.source_build.clone(),
    };
    record.format = record.lowest_format();
    let signed = release::sign(&record, &key)?;
    let name = ReleaseRef {
        source: Store::LOCAL.parse()?,
        app: record.app.id.clone(),
        release: record.release.clone(),
    };
    store.add_release(&store.lock()?, &workspace, &name, &signed, &blobs)?;
    // Read back the way everybody else will.
    TrustedSource::local(store)?.release(&name.app, &name.release)
}

fn payload(kind: PayloadKind, target: Option<Target>, packed: Packed) -> Payload {
    Payload {
        kind,
        target,
        sha256: packed.sha256,
        size: packed.size,
        unpacked_size: packed.unpacked_size,
    }
}

fn run_build(command: &BuildCommand, dir: &Path) -> Result<()> {
    let program = match command.program() {
        name if name.contains('/') => dir.join(name),
        name => PathBuf::from(name),
    };
    let shown = command.words().join(" ");
    let failed = |what: String| Error::new(Kind::BuildFailed, format!("`{shown}` {what}"));
    let output = io::stderr().as_fd().try_clone_to_owned();
    let status = Command::new(program)
        .args(&command.words()[1..])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(output.map_err(|e| failed(format!("could not be started: {e}")))?)
        .status()
        .map_err(|e| failed(format!("could not be started in {}: {e}", dir.display())))?;
    if !status.success() {
        return Err(failed(format!(
            "failed with {status}, nothing was published"
        )));
    }
    Ok(())
}

/// Finds a missing program now and not on somebody else's computer.
fn check_output(output: &Path, target: &Target, actions: &[Action]) -> Result<()> {
    if !output.is_dir() {
        return Err(Error::invalid(format!(
            "[build.{target}] should leave a directory at {}, but there is none",
            output.display()
        )));
    }
    for action in actions {
        let Some(launch) = action.run.get(target) else {
            continue;
        };
        let program = &launch.command.program;
        let what = match fs::metadata(output.join(program.as_str())) {
            Ok(meta) if meta.is_file() && meta.permissions().mode() & 0o100 != 0 => continue,
            Ok(meta) if meta.is_file() => "is not executable",
            _ => "is not a file",
        };
        return Err(Error::invalid(format!(
            "action `{}` starts `{program}`, but that {what} in {}. The program's path starts at the output directory",
            action.id,
            output.display()
        )));
    }
    Ok(())
}
