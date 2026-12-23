//! `rampe.toml`: how to build and run an app. Only the publisher reads it.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

use crate::error::{At, Error, Result};
use crate::model::{
    Action, App, BuildCommand, Id, RelativePath, Target, Variant, check_actions, check_choices,
    check_line, check_variants, is_deceptive,
};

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
/// a launcher may build the app itself. That is checked and not published yet, because the record
/// has no place for it before format 3.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Source {
    /// Files or directories that stay out.
    pub exclude: Vec<RelativePath>,
    /// Where it can be built. Everywhere if not given.
    pub targets: Option<Vec<Target>>,
    /// What building needs, in a line for people.
    pub needs: Option<String>,
    pub build: Option<BuildCommand>,
    pub run: BTreeMap<Id, BuildCommand>,
}

impl Source {
    fn check(&self, actions: &[Action]) -> Result<()> {
        for id in self.run.keys() {
            if !actions.iter().any(|a| a.id == *id) {
                return Err(Error::invalid(format!(
                    "[source.run] names `{id}`, which is not an action"
                )));
            }
        }
        let for_people = |id: &Id| actions.iter().any(|a| a.id == *id && !a.hidden);
        if !self.run.is_empty() && !self.run.keys().any(for_people) {
            return Err(Error::invalid(
                "all actions in [source.run] are hidden, one must be for people",
            ));
        }
        if self.run.is_empty() && (self.build.is_some() || self.targets.is_some()) {
            return Err(Error::invalid(
                "[source] says how or where to build it, but without [source.run] nothing could be started after that",
            ));
        }
        if self.targets.as_ref().is_some_and(Vec::is_empty) {
            return Err(Error::invalid(
                "`targets` in [source] is empty, leave it out if it can be built everywhere",
            ));
        }
        if let Some(needs) = &self.needs {
            check_line("`needs` in [source]", needs, 200)?;
            if needs.chars().any(is_deceptive) {
                return Err(Error::invalid(
                    "`needs` in [source] has characters that change how text is shown",
                ));
            }
        }
        Ok(())
    }

    /// What it says that a release can't say yet.
    pub fn unpublished(&self) -> Vec<&'static str> {
        let known = [
            (self.targets.is_some(), "targets"),
            (self.needs.is_some(), "needs"),
            (self.build.is_some(), "build"),
            (!self.run.is_empty(), "run"),
        ];
        let known = known.into_iter().filter(|(is_there, _)| *is_there);
        known.map(|(_, name)| name).collect()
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
        self.source
            .as_ref()
            .map_or(Ok(()), |source| source.check(&self.actions))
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
        let source = manifest.source.unwrap();
        assert_eq!(source.exclude[0].as_str(), "art/raw");
        assert_eq!(source.unpublished(), ["targets", "needs", "build", "run"]);
    }

    #[test]
    fn a_source_section_can_be_empty_but_not_half() {
        let (start, _) = GOOD.split_once("[source]").unwrap();
        let start = start.replacen("[[variant]]", "[[action]]\nid = \"bench\"\nlabel = \"Bench\"\nhidden = true\nrun.macos-arm64.command = [\"b\"]\n\n[[variant]]", 1);
        let parse = |source: &str| Manifest::parse(&format!("{start}[source]\n{source}"));
        assert!(parse("").unwrap().source.unwrap().unpublished().is_empty());
        let run = "run.play = [\"tools/solo\"]";
        parse(run).unwrap();
        parse("exclude = [\"art/raw\"]\nneeds = \"Godot 4.5\"").unwrap();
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
            ("needs = \"\"", "is empty"),
            ("needs = \"a\\nb\"", "single line"),
            ("needs = \"a\\u202eb\"", "how text is shown"),
            ("dir = \"x\"", "unknown field"),
        ] {
            let error = parse(source).unwrap_err();
            assert!(error.message.contains(expected), "{source}: {error}");
        }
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
