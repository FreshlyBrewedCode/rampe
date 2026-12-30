//! `rampe.toml`: how to build and run an app. Only the publisher reads it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::archive::is_repository_name;
use crate::error::{At, Error, Result};
use crate::model::{
    Action, App, BuildCommand, Id, Launch, PlainPath, RelativePath, SourceBuild, Target, Variant,
    check_actions, check_choices, check_line, check_variants,
};
use crate::worktree::as_a_mac_reads;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub app: App,
    #[serde(default)]
    pub build: BTreeMap<Target, Build>,
    #[serde(default, rename = "action")]
    pub actions: Vec<Action>,
    #[serde(default, rename = "variant")]
    pub variants: Vec<Variant>,
    pub source: Option<Source>,
    /// For people who open a branch of the repository. A release says only which branch it is.
    pub checkout: Option<Checkout>,
}

/// `[checkout]`: how to open a worktree of the repository that the manifest is in, at its top.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkout {
    /// What a button says that does it.
    pub label: String,
    /// The program is a file in the worktree and starts at its top.
    pub open: BTreeMap<Target, Launch>,
    #[serde(default, rename = "file")]
    pub files: Vec<CheckoutFile>,
}

/// A file that git doesn't have, because it is compiled. A release has it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutFile {
    pub target: Target,
    /// Where it is in the build of a release.
    pub from: RelativePath,
    /// Where it goes in the worktree. Git has to ignore it there.
    pub to: RelativePath,
    /// The files and directories of the repository that it is made from.
    pub made_from: Vec<RelativePath>,
}

/// All that a manifest says about how a compiled file is made. Two builds with the same files at
/// `made_from` can still differ if this does.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Recipe<'a> {
    pub build: (Option<&'a BuildCommand>, &'a RelativePath),
    pub file: (&'a RelativePath, &'a [RelativePath]),
}

impl Recipe<'_> {
    /// The same for two that are the same.
    pub fn key(&self) -> String {
        let (command, output) = self.build;
        let (from, made_from) = self.file;
        let command = command.map(|command| command.words());
        let made_from: Vec<&str> = made_from.iter().map(RelativePath::as_str).collect();
        let all = serde_json::json!([command, output.as_str(), from.as_str(), made_from]);
        hex::encode(&Sha256::digest(all.to_string())[..16])
    }
}

impl Manifest {
    /// How the file is made that goes to the place of this one, if any is.
    pub(crate) fn recipe(&self, file: &CheckoutFile) -> Option<Recipe<'_>> {
        let build = self.build.get(&file.target)?;
        let mut files = self.checkout.iter().flat_map(|c| &c.files);
        let file = files.find(|f| f.target == file.target && f.to == file.to)?;
        Some(Recipe {
            build: (build.command.as_ref(), &build.output),
            file: (&file.from, &file.made_from),
        })
    }
}

impl Checkout {
    fn check(&self, builds: &BTreeMap<Target, Build>) -> Result<()> {
        check_line("the label in [checkout]", &self.label, 100)?;
        if self.open.is_empty() {
            return Err(Error::invalid(
                "[checkout] doesn't say how to open it, add a [checkout.open.<target>]",
            ));
        }
        let mut taken: Vec<(&Target, String)> = Vec::new();
        for file in &self.files {
            let (to, target) = (&file.to, &file.target);
            let wrong = |what: &str| {
                Error::invalid(format!("the [[checkout.file]] `{to}` for {target}: {what}"))
            };
            if !self.open.contains_key(target) {
                return Err(wrong("there is no [checkout.open] for that"));
            }
            if !builds.contains_key(target) {
                return Err(wrong(
                    "there is no [build] for that, so no release has the file",
                ));
            }
            for path in [&file.from, to].into_iter().chain(&file.made_from) {
                PlainPath::try_from(path).map_err(|e| wrong(&e.message))?;
            }
            if to.as_str().split('/').any(is_repository_name) {
                return Err(wrong("git takes a part of that for a repository"));
            }
            if file.made_from.is_empty() {
                return Err(wrong(
                    "`made_from` is empty. It says which releases have one that fits",
                ));
            }
            // As a Mac compares names, so that the last one doesn't win there and here not.
            let place = as_a_mac_reads(PlainPath::try_from(to)?.as_str()) + "/";
            let is_same = |(other, there): &(&Target, String)| {
                *other == target && (there.starts_with(&place) || place.starts_with(there))
            };
            if taken.iter().any(is_same) {
                return Err(wrong("another one goes to the same place"));
            }
            taken.push((target, place));
        }
        Ok(())
    }
}

/// How to make the payload for one target.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    /// Left out when the output directory is there already.
    pub command: Option<BuildCommand>,
    /// The directory whose contents become the payload.
    pub output: RelativePath,
}

/// `[source]`: every release carries its source too. The rest says what is left out of it, and how
/// a launcher may build the app itself.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Source {
    /// Files or directories that stay out.
    pub exclude: Vec<RelativePath>,
    /// Where it can be built. Everywhere if not given.
    pub targets: Option<BTreeSet<Target>>,
    /// What building needs, in a line for people.
    pub needs: Option<String>,
    pub build: Option<BuildCommand>,
    pub run: BTreeMap<Id, BuildCommand>,
}

impl Source {
    /// What `exclude` says, in the one order and spelling that a release has.
    pub fn left_out(&self) -> Result<Vec<PlainPath>> {
        let paths: Result<Vec<PlainPath>> = self.exclude.iter().map(|p| p.try_into()).collect();
        let mut paths = paths.map_err(|e| Error::invalid(format!("`exclude` in [source]: {e}")))?;
        paths.sort();
        Ok(paths)
    }

    /// All of it as a release says it. Where the manifest is in its repository isn't known here.
    fn says(&self) -> Result<SourceBuild> {
        Ok(SourceBuild {
            dir: None,
            left_out: self.left_out()?,
            targets: self.targets.clone(),
            needs: self.needs.clone(),
            build: self.build.clone(),
            run: self.run.clone(),
        })
    }

    /// What a release with only these actions says about its source, and the names of what it can't
    /// say then: how to build it is of no use if nothing could be started after that.
    pub(crate) fn says_for(&self, actions: &[Action]) -> Result<(SourceBuild, Vec<&'static str>)> {
        let mut says = self.says()?;
        says.run.retain(|id, _| actions.iter().any(|a| a.id == *id));
        let for_people = |a: &&Action| !a.hidden && says.run.contains_key(&a.id);
        if self.run.is_empty() || actions.iter().any(|a| for_people(&a)) {
            return Ok((says, Vec::new()));
        }
        let lost = [
            (says.targets.take().is_some(), "targets"),
            (says.build.take().is_some(), "build"),
            (true, "run"),
        ];
        says.run.clear();
        let lost = lost.into_iter().filter(|(was_there, _)| *was_there);
        Ok((says, lost.map(|(_, name)| name).collect()))
    }
}

impl Manifest {
    pub fn read(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::not_found(format!(
                    "no manifest at {}, pass its path with --manifest or write one (docs/cli.md)",
                    path.display()
                )));
            }
            other => other.at(path)?,
        };
        Self::parse(&text).map_err(|e| Error::new(e.kind, format!("{}: {e}", path.display())))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let manifest: Self =
            toml::from_str(text).map_err(|e| Error::invalid(e.to_string().trim_end()))?;
        manifest.check()?;
        Ok(manifest)
    }

    fn check(&self) -> Result<()> {
        check_line("the app name", &self.app.name, 100)?;
        check_actions(&self.actions)?;
        check_variants(&self.variants)?;
        check_choices(&self.actions, &self.variants)?;
        if self.build.is_empty() {
            return Err(Error::invalid(
                "there is nothing to publish, add a [build.<target>] section",
            ));
        }
        for action in &self.actions {
            if let Some(target) = action.run.keys().find(|t| !self.build.contains_key(t)) {
                let id = &action.id;
                return Err(Error::invalid(format!(
                    "action `{id}` runs on {target}, but there is no [build.{target}]"
                )));
            }
        }
        for target in self.build.keys() {
            if !self.actions.iter().any(|a| a.run.contains_key(target)) {
                return Err(Error::invalid(format!(
                    "[build.{target}] has no action, add an [action.run.{target}]"
                )));
            }
        }
        if let Some(checkout) = &self.checkout {
            checkout.check(&self.build)?;
        }
        match &self.source {
            Some(source) => source.says()?.check(&self.actions),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
[app]
id = "sunward"
name = "Sunward Court"

[build.macos-arm64]
command = ["tools/package", "sunward", "macos-arm64"]
output = "dist/sunward-macos-arm64"

[[action]]
id = "play"
label = "Play"
[action.run.macos-arm64]
command = ["Sunward.app/Contents/MacOS/Sunward", "--fullscreen"]

[[variant]]
id = "garden"
label = "Painted garden"
args = ["look=garden"]

[source]
build = ["tools/islands", "build"]
[source.run]
play = ["tools/islands", "solo"]
"#;

    #[test]
    fn the_example_in_the_docs_is_valid() {
        let docs = include_str!("../../../docs/architecture.md");
        let (_, rest) = docs.split_once("```toml\n").unwrap();
        let (example, _) = rest.split_once("```").unwrap();
        assert!(Manifest::parse(example).unwrap().actions[1].hidden);
        // The other one is only its last section, about an action of this one.
        let (_, rest) = rest.split_once("```toml\n[source] ").unwrap();
        let (source, _) = rest.split_once("```").unwrap();
        let (start, _) = example.split_once("[source] ").unwrap();
        let manifest = Manifest::parse(&format!("{start}[source] {source}")).unwrap();
        let source = manifest.source.as_ref().unwrap();
        let (says, lost) = source.says_for(&manifest.actions).unwrap();
        assert!(lost.is_empty());
        // It is what the record next to it in the docs says.
        let (_, rest) = docs.split_once("```json\n\"source\": ").unwrap();
        let (record, _) = rest.split_once("```").unwrap();
        let mut record: SourceBuild = serde_json::from_str(record).unwrap();
        assert_eq!(record.dir.take().unwrap().as_str(), "games/sunward");
        assert_eq!(says, record);
    }

    #[test]
    fn a_source_section_can_be_empty_but_not_half() {
        let (start, _) = GOOD.split_once("[source]").unwrap();
        let start = start.replacen("[[variant]]", "[[action]]\nid = \"bench\"\nlabel = \"Bench\"\nhidden = true\nrun.macos-arm64.command = [\"b\"]\n\n[[variant]]", 1);
        let parse = |source: &str| Manifest::parse(&format!("{start}[source]\n{source}"));
        let empty = parse("").unwrap().source.unwrap().says().unwrap();
        assert!(empty.is_empty());
        let run = "run.play = [\"tools/solo\"]";
        parse(run).unwrap();
        parse("exclude = [\"art/raw\"]\nneeds = \"Godot 4.5\"").unwrap();
        // The order and the spelling in the manifest don't matter.
        let says = |source: &str| parse(source).unwrap().source.unwrap().says().unwrap();
        let one =
            "exclude = [\"b/c/\", \"a-b\", \"a\"]\ntargets = [\"macos-arm64\", \"linux-x86_64\"]\n";
        let other = "exclude = [\"a\", \"b//c\", \"a-b\"]\ntargets = [\"linux-x86_64\", \"macos-arm64\", \"linux-x86_64\"]\n";
        assert_eq!(says(&format!("{one}{run}")), says(&format!("{other}{run}")));
        for (source, expected) in [
            ("build = [\"make\"]", "without [source.run]"),
            ("targets = [\"linux-x86_64\"]", "without [source.run]"),
            (&format!("targets = []\n{run}"), "is empty"),
            (&format!("targets = [\"linux\"]\n{run}"), "known target"),
            ("run.bench = [\"b\"]", "are hidden"),
            ("run.fly = [\"b\"]", "not an action"),
            ("exclude = [\"../x\"]", "relative path"),
            ("exclude = [\"/x\"]", "relative path"),
            ("exclude = \"art\"", "sequence"),
            ("exclude = [\"art\", \"b\", \"art/\"]", "twice"),
            // Between the two by its bytes.
            (
                "exclude = [\"art\", \"art-x\", \"art//raw\"]",
                "in `art` already",
            ),
            ("exclude = [\"a\\u202eb\"]", "how text is shown"),
            (
                &format!("exclude = [\"tools\"]\n{run}"),
                "leaves out `tools/solo`",
            ),
            (
                &format!("exclude = [\"tools\"]\nbuild = [\"tools/b\"]\n{run}"),
                "leaves out `tools/b`",
            ),
            ("run.play = [\" \"]", "without anything to see"),
            ("needs = \"\"", "is empty"),
            ("needs = \"a\\nb\"", "single line"),
            ("needs = \"a\\u202eb\"", "how text is shown"),
            ("needs = \"a\\u200db\"", "can't be seen"),
            ("run.play = [\"/bin/sh\"]", "relative path"),
            ("run.play = [\"./solo\"]", "relative path"),
            ("run.play = [\"../solo\"]", "relative path"),
            ("run.play = [\"tools/../../solo\"]", "relative path"),
            ("run.play = [\"tools/solo/\"]", "relative path"),
            ("run.play = [\"tools//solo\"]", "relative path"),
            ("run.play = [\"\"]", "relative path"),
            ("run.play = []", "at least a program"),
            ("run.play = \"tools/solo\"", "shell string"),
            ("dir = \"x\"", "unknown field"),
        ] {
            let error = parse(source).unwrap_err();
            assert!(error.message.contains(expected), "{source}: {error}");
        }
    }

    const CHECKOUT: &str = r#"
[checkout]
label = "Open in Godot"
[checkout.open.macos-arm64]
command = ["tools/edit", "--quiet"]

[[checkout.file]]
target = "macos-arm64"
from = "App/bin/libengine.dylib"
to = "engine/bin/libengine.dylib"
made_from = ["engine/native", "models"]
"#;

    #[test]
    fn a_checkout_section_says_how_to_open_a_worktree() {
        let manifest = Manifest::parse(&format!("{GOOD}{CHECKOUT}")).unwrap();
        let checkout = manifest.checkout.unwrap();
        let target = "macos-arm64".parse().unwrap();
        assert_eq!(
            checkout.open[&target].command.program.as_str(),
            "tools/edit"
        );
        assert_eq!(checkout.files[0].made_from.len(), 2);
        // The files are optional, and a label is not.
        let (open, _) = CHECKOUT.split_once("[[checkout.file]]").unwrap();
        assert!(Manifest::parse(&format!("{GOOD}{open}")).is_ok());

        let file = &CHECKOUT[CHECKOUT.find("[[checkout.file]]").unwrap()..];
        for (from, to, expected) in [
            ("label = \"Open in Godot\"", "", "missing field `label`"),
            ("Open in Godot", "", "is empty"),
            ("Open in Godot", "a\\u001b[2J", "control characters"),
            ("label =", "icon = \"x\"\nlabel =", "unknown field"),
            (
                "[checkout.open.macos-arm64]",
                "[checkout.open.macos]",
                "known target",
            ),
            (
                "[checkout.open.macos-arm64]",
                "[checkout.open.linux-x86_64]",
                "no [checkout.open]",
            ),
            (
                "[checkout.open.macos-arm64]\ncommand = [\"tools/edit\", \"--quiet\"]",
                "open = {}",
                "doesn't say how",
            ),
            (
                "[\"tools/edit\", \"--quiet\"]",
                "\"tools/edit\"",
                "shell string",
            ),
            ("[\"tools/edit\", \"--quiet\"]", "[]", "at least a program"),
            ("\"tools/edit\"", "\"/bin/sh\"", "relative path"),
            ("\"tools/edit\"", "\"../edit\"", "relative path"),
            (
                "target = \"macos-arm64\"",
                "target = \"linux-x86_64\"",
                "no [checkout.open]",
            ),
            ("\"App/bin/", "\"/App/bin/", "relative path"),
            ("\"App/bin/", "\"../App/bin/", "relative path"),
            ("\"engine/bin/", "\"/engine/bin/", "relative path"),
            ("\"engine/bin/", "\"../bin/", "relative path"),
            ("\"engine/bin/", "\"engine/../../bin/", "relative path"),
            ("\"engine/bin/", "\"engine/\\u202ebin/", "how text is shown"),
            ("\"engine/bin/", "\".git/hooks/", "for a repository"),
            ("\"engine/bin/", "\"engine/.GIT/", "for a repository"),
            ("[\"engine/native\", \"models\"]", "[]", "is empty"),
            ("\"models\"]", "\"../models\"]", "relative path"),
            ("\"models\"]", "\"models\"]\nmode = 1", "unknown field"),
            (
                "[[checkout.file]]",
                &format!("{file}\n[[checkout.file]]"),
                "same place",
            ),
            (
                "[[checkout.file]]",
                &format!(
                    "{}\n[[checkout.file]]",
                    file.replace("engine/bin/", "Engine/BIN/")
                ),
                "same place",
            ),
            (
                "[[checkout.file]]",
                &format!(
                    "{}\n[[checkout.file]]",
                    file.replace("libengine.dylib\"\nmade", "libengine.dylib/x\"\nmade")
                ),
                "same place",
            ),
        ] {
            assert!(CHECKOUT.contains(from), "{from}");
            let text = format!("{GOOD}{}", CHECKOUT.replacen(from, to, 1));
            let error = Manifest::parse(&text).expect_err(to);
            assert!(error.message.contains(expected), "{from} → {to}: {error}");
        }
        // Another platform can open it, and there is no build with the file.
        let linux = CHECKOUT.replace("macos-arm64", "linux-x86_64");
        let error = Manifest::parse(&format!("{GOOD}{linux}")).unwrap_err();
        assert!(error.message.contains("no [build]"), "{error}");
    }

    #[test]
    fn reads_commands_and_arguments() {
        let manifest = Manifest::parse(GOOD).unwrap();
        let target = "macos-arm64".parse().unwrap();
        let command = &manifest.actions[0].run[&target].command;
        assert_eq!(
            command.program.as_str(),
            "Sunward.app/Contents/MacOS/Sunward"
        );
        assert_eq!(command.args, ["--fullscreen"]);
        assert_eq!(manifest.variants[0].args, ["look=garden"]);
    }

    /// `GOOD` with a second action, and with these lines in its first action and its variant.
    fn choices(play: &str, second: &str, garden: &str) -> Result<Manifest> {
        let action = format!(
            "[[action]]\nid = \"bench\"\nlabel = \"Benchmark\"\n{second}\n\
             [action.run.macos-arm64]\ncommand = [\"bench\"]\n\n[[variant]]"
        );
        let text = GOOD
            .replacen("label = \"Play\"", &format!("label = \"Play\"\n{play}"), 1)
            .replacen("[[variant]]", &action, 1)
            .replacen("args = [", &format!("{garden}\nargs = ["), 1);
        Manifest::parse(&text)
    }

    #[test]
    fn reads_what_is_known_about_choosing() {
        let play = "default_variant = \"garden\"\nrequires_variant = true";
        let manifest = choices(play, "hidden = true", "actions = [\"play\"]").unwrap();
        let [play, bench] = &manifest.actions[..] else {
            panic!()
        };
        assert_eq!(play.default_variant.as_ref().unwrap().as_str(), "garden");
        assert!(play.requires_variant && !play.hidden && bench.hidden);
        let garden = &manifest.variants[0];
        assert!(garden.applies_to(&play.id) && !garden.applies_to(&bench.id));
        // What is the same as saying nothing may be said here.
        choices("hidden = false\nrequires_variant = false", "", "").unwrap();
    }

    #[test]
    fn refuses_choices_that_do_not_fit() {
        for (play, second, garden, expected) in [
            ("default_variant = \"ivy\"", "", "", "doesn't exist"),
            (
                "default_variant = \"garden\"",
                "",
                "actions = [\"bench\"]",
                "not for that action",
            ),
            ("", "", "actions = [\"tour\"]", "not an action"),
            ("", "", "actions = []", "for no action"),
            ("", "", "actions = [\"play\", \"play\"]", "twice"),
            (
                "requires_variant = true",
                "",
                "actions = [\"bench\"]",
                "requires a variant",
            ),
            ("hidden = true", "hidden = true", "", "are hidden"),
            ("hidden = \"yes\"", "", "", "boolean"),
            ("secret = true", "", "", "unknown field"),
            ("", "", "action = \"play\"", "unknown field"),
        ] {
            let error = choices(play, second, garden).unwrap_err();
            assert_eq!(error.kind, crate::Kind::Invalid);
            assert!(error.message.contains(expected), "{expected}: {error}");
        }
    }

    #[test]
    fn each_platform_needs_an_action_for_people() {
        let more = "\n[[action]]\nid = \"bench\"\nlabel = \"Benchmark\"\nhidden = true\n\
             run.linux-x86_64.command = [\"bench\"]\n[build.linux-x86_64]\noutput = \"dist\"\n";
        let error = Manifest::parse(&format!("{GOOD}{more}")).unwrap_err();
        assert!(
            error.message.contains("for linux-x86_64 are hidden"),
            "{error}"
        );
        Manifest::parse(&format!("{GOOD}{}", more.replace("hidden = true", ""))).unwrap();
    }

    #[test]
    fn refuses_what_is_unsafe_or_mistyped() {
        let second_play = "[[action]]\nid = \"play\"\nlabel = \"Again\"\n\
             [action.run.macos-arm64]\ncommand = [\"x\"]\n\n[[variant]]";
        let program = r#""Sunward.app/Contents/MacOS/Sunward""#;
        let cases = [
            (
                r#"["tools/package", "sunward", "macos-arm64"]"#,
                r#""make it""#,
                "shell string",
            ),
            (
                r#"["tools/package", "sunward", "macos-arm64"]"#,
                "[]",
                "at least a program",
            ),
            (r#""tools/package""#, r#""../package""#, "relative path"),
            (r#""tools/package""#, r#""/bin/sh""#, "relative path"),
            (
                r#""dist/sunward-macos-arm64""#,
                r#""/tmp/out""#,
                "relative path",
            ),
            (
                r#""dist/sunward-macos-arm64""#,
                r#""dist/../../out""#,
                "relative path",
            ),
            (program, r#""/bin/sh""#, "relative path"),
            (program, r#""../../bin/sh""#, "relative path"),
            ("args =", "arguments =", "unknown field"),
            ("name =", "nmae =", "unknown field"),
            ("[build.macos-arm64]", "[build.macos-arm46]", "known target"),
            (
                "[build.macos-arm64]",
                "[build.linux-x86_64]",
                "no [build.macos-arm64]",
            ),
            (r#"id = "sunward""#, r#"id = "../sunward""#, "valid id"),
            ("[[variant]]", second_play, "two actions"),
            (
                "args = [",
                "env = { RAMPE_RUN_DIR = \"/\" }\nargs = [",
                "RAMPE_",
            ),
            (
                "args = [",
                "env = { \"A=B\" = \"1\" }\nargs = [",
                "variable name",
            ),
            ("play = [\"tools", "paly = [\"tools", "not an action"),
            ("Painted garden", "Painted\\u001b[2J", "control characters"),
        ];
        for (from, to, expected) in cases {
            assert!(GOOD.contains(from), "{from}");
            let error = Manifest::parse(&GOOD.replacen(from, to, 1)).unwrap_err();
            assert!(error.message.contains(expected), "{to}: {error}");
        }
    }
}
