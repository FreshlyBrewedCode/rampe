//! `rampe.toml`: how to build and run an app. Only the publisher reads it.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

use crate::error::{At, Error, Result};
use crate::model::{
    Action, App, BuildCommand, Id, RelativePath, Target, Variant, check_actions, check_line,
    check_variants,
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
    pub source: Option<SourceBuild>,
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

/// How a launcher may build the app itself. Checked, but not published yet.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceBuild {
    pub build: Option<BuildCommand>,
    pub run: BTreeMap<Id, BuildCommand>,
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
        for id in self.source.iter().flat_map(|s| s.run.keys()) {
            if !self.actions.iter().any(|a| a.id == *id) {
                return Err(Error::invalid(format!(
                    "[source.run] names `{id}`, which is not an action"
                )));
            }
        }
        Ok(())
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
    fn reads_the_documented_example() {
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
