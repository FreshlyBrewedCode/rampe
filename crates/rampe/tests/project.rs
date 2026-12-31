//! Projects through the real command: a repository on this computer, somebody who works on it, an
//! agent with a clone of its own, and the store and home of a person.

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::{check, kill, target, until};
use serde_json::Value;

/// The program that opens a branch: does what `$DO` says at the top of the worktree.
const EDIT: &str = "#!/bin/sh\necho \"opened with $*\"\neval \"$DO\"\n";

struct Scene {
    dir: tempfile::TempDir,
}

impl Scene {
    /// A repository with the branches `main` and `look`, added as `game`.
    fn new() -> Self {
        let scene = Scene {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(scene.path("home")).unwrap();
        scene.know(Some("[user]\nname = Person\nemail = person@example.com\n"));
        scene.git(
            ".",
            &["init", "--quiet", "--bare", "-b", "main", "game.git"],
        );
        scene.git(".", &["init", "--quiet", "-b", "main", "agent"]);
        let url = scene.path("game.git");
        scene.git("agent", &["remote", "add", "origin", url.to_str().unwrap()]);
        scene.write("agent/rampe.toml", &manifest(""));
        scene.write("agent/tools/edit", EDIT);
        scene.write("agent/build.sh", "mkdir -p out/bin; cp native/lib.txt out/bin/lib; echo app > out/app; chmod +x out/app\n");
        let edit = scene.path("agent/tools/edit");
        fs::set_permissions(edit, fs::Permissions::from_mode(0o755)).unwrap();
        scene.write("agent/.gitignore", "out/\nbin/\n*.cache\n");
        scene.write("agent/native/lib.txt", "engine one\n");
        scene.write(
            "agent/world.txt",
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\n",
        );
        scene.write("agent/old.txt", "to be removed\n");
        scene.commit("Begin");
        scene.git("agent", &["push", "--quiet", "origin", "main"]);
        scene.git("agent", &["switch", "--quiet", "-c", "look"]);
        scene.write("agent/look.txt", "warm\n");
        scene.commit("Warmer light");
        scene.git("agent", &["push", "--quiet", "origin", "look"]);
        scene.json(0, &["add", url.to_str().unwrap(), "--yes"]);
        scene
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        let path = self.path(name);
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// What the person has set up for git.
    fn know(&self, config: Option<&str>) {
        self.write("home/.gitconfig", config.unwrap_or_default());
    }

    #[track_caller]
    fn git(&self, dir: &str, args: &[&str]) -> String {
        let identity = [
            "-c",
            "user.name=Agent",
            "-c",
            "user.email=agent@example.com",
            // It goes on by itself after a commit, and has a file of its own there meanwhile.
            "-c",
            "maintenance.auto=false",
        ];
        let output = Command::new("git")
            .args(identity)
            .args(args)
            .current_dir(self.path(dir))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {errors}");
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    }

    /// Commits everything that the agent has.
    fn commit(&self, message: &str) {
        self.git("agent", &["add", "--all"]);
        self.git("agent", &["commit", "--quiet", "-m", message]);
    }

    fn push(&self, message: &str) {
        self.commit(message);
        self.git("agent", &["push", "--quiet", "--force", "origin", "HEAD"]);
    }

    fn rampe(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rampe"));
        command
            .args(args)
            .current_dir(self.path("agent"))
            .stdin(Stdio::null())
            .env("RAMPE_STORE", self.path("store"))
            // Nothing may ever reach the real store or home, not even by mistake.
            .env("HOME", self.path("home"))
            // So that PATH is that of the test.
            .env("SHELL", "/no/such/shell")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("DO", "true");
        for name in [
            "GIT_CONFIG_GLOBAL",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "EMAIL",
        ] {
            command.env_remove(name);
        }
        command
    }

    fn project(&self, args: &[&str]) -> Command {
        self.rampe(&[&["project"], args].concat())
    }

    #[track_caller]
    fn json(&self, code: i32, args: &[&str]) -> Value {
        answer(code, args, &mut self.project(args))
    }

    #[track_caller]
    fn fails(&self, code: i32, args: &[&str], words: &str) -> String {
        let answer = self.json(code, args);
        let message = answer["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(words), "{words}: {answer:#}");
        message.to_owned()
    }

    /// Opens a branch with a program that does this.
    #[track_caller]
    fn open(&self, branch: &str, script: &str) -> Value {
        let args = ["open", "game", branch];
        answer(0, &args, self.project(&args).env("DO", script))
    }

    /// The worktree of a branch with such a simple name.
    fn tree(&self, name: &str) -> String {
        format!("home/Rampe/game/{name}")
    }

    fn status(&self, branch: &str) -> Value {
        let status = self.json(0, &["status", "game", branch]);
        status["projects"][0]["worktrees"][0].clone()
    }

    /// All branches at the remote and what they are at.
    fn remote(&self) -> Vec<(String, String)> {
        let format = "--format=%(refname) %(objectname)";
        let refs = self.git("game.git", &["for-each-ref", format]);
        let split = |line: &str| {
            line.split_once(' ')
                .map(|(a, b)| (a.to_owned(), b.to_owned()))
        };
        refs.lines().filter_map(split).collect()
    }

    /// All files of a worktree but `.git`, and what is in them.
    fn files(&self, dir: &str) -> Vec<(String, String)> {
        fn list(dir: &Path, start: &str, files: &mut Vec<(String, String)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let name = format!("{start}{}", entry.file_name().to_str().unwrap());
                if name == ".git" {
                    continue;
                }
                match entry.file_type().unwrap().is_dir() {
                    true => list(&entry.path(), &format!("{name}/"), files),
                    false => {
                        let bytes = fs::read(entry.path()).unwrap();
                        files.push((name, String::from_utf8_lossy(&bytes).into_owned()));
                    }
                }
            }
        }
        let mut files = Vec::new();
        list(&self.path(dir), "", &mut files);
        files.sort();
        files
    }

    /// Publishes a build of what the agent has, into the store of the person.
    fn publish(&self) -> String {
        let release = self.publish_with(0, &["--no-branch"]);
        assert!(release["checkout"].is_null(), "{release:#}");
        release["release"].as_str().unwrap().to_owned()
    }

    #[track_caller]
    fn publish_with(&self, code: i32, args: &[&str]) -> Value {
        if !self.path("store/keys").exists() {
            answer(0, &["key"], &mut self.rampe(&["key", "create"]));
        }
        let args = [&["publish"], args].concat();
        answer(code, &args, &mut self.rampe(&args))
    }
}

#[track_caller]
fn answer(code: i32, args: &[&str], command: &mut Command) -> Value {
    let output: Output = command.arg("--json").output().unwrap();
    check(code, args, &output);
    serde_json::from_slice(&output.stdout).unwrap()
}

fn manifest(files: &str) -> String {
    let target = target();
    format!(
        "[app]\nid = \"game\"\nname = \"Game\"\n\
         [build.{target}]\ncommand = [\"sh\", \"build.sh\"]\noutput = \"out\"\n\
         [[action]]\nid = \"play\"\nlabel = \"Play\"\nrun.{target}.command = [\"app\"]\n\
         [checkout]\nlabel = \"Open in the editor\"\n\
         open.{target}.command = [\"tools/edit\", \"a file\"]\n{files}"
    )
}

/// The library that isn't in git.
fn library(to: &str) -> String {
    let target = target();
    format!(
        "[[checkout.file]]\ntarget = \"{target}\"\nfrom = \"bin/lib\"\nto = \"{to}\"\nmade_from = [\"native\"]\n"
    )
}

#[test]
fn a_change_goes_to_an_agent_and_comes_back() {
    let scene = Scene::new();
    let branches = scene.json(0, &["branches", "game"]);
    let names: Vec<_> = branches["branches"].as_array().unwrap().iter().collect();
    assert_eq!(names.len(), 2);
    let look = names.iter().find(|b| b["branch"] == "look").unwrap();
    assert_eq!(look["subject"], "Warmer light");
    assert_eq!(look["author"], "Agent");
    assert_eq!(look["open"], false);

    let opened = scene.open(
        "look",
        "echo brighter > look.txt; rm old.txt; echo new > 'my new file'; echo x > a.cache; pwd",
    );
    assert_eq!(opened["outcome"]["code"], 0);
    assert_eq!(opened["side"], "rampe/look/1");
    let changed = opened["changed"].as_array().unwrap();
    let changed: Vec<_> = changed
        .iter()
        .map(|c| (c["path"].as_str().unwrap(), c["kind"].as_str().unwrap()))
        .collect();
    let expected = [
        ("look.txt", "changed"),
        ("old.txt", "removed"),
        ("my new file", "added"),
    ];
    for one in expected {
        assert!(changed.contains(&one), "{changed:?}");
    }
    assert_eq!(changed.len(), 3);
    let log = fs::read_to_string(opened["log"].as_str().unwrap()).unwrap();
    assert!(log.contains("opened with a file"), "{log}");
    assert!(log.contains(opened["dir"].as_str().unwrap()), "{log}");

    let before = scene.remote();
    let sent = scene.json(0, &["send", "game", "look", "-m", "Brighter please"]);
    assert_eq!(
        (&sent["done"], &sent["side"]),
        (&"sent".into(), &"rampe/look/1".into())
    );
    assert_eq!(sent["files"], 3);
    let mut after = scene.remote();
    after.retain(|(name, _)| name != "refs/heads/rampe/look/1");
    assert_eq!(after, before);
    assert_eq!(
        scene.json(0, &["send", "game", "look"])["done"],
        "unchanged"
    );
    let status = scene.status("look");
    assert_eq!((&status["own"], &status["unsent"]), (&1.into(), &0.into()));

    // The agent finds it, reads it and takes it over.
    scene.git("agent", &["fetch", "--quiet"]);
    let log = scene.git(
        "agent",
        &[
            "log",
            "--format=%an: %s",
            "origin/look..origin/rampe/look/1",
        ],
    );
    assert_eq!(log, "Person: Brighter please");
    scene.git(
        "agent",
        &["merge", "--quiet", "--ff-only", "origin/rampe/look/1"],
    );
    scene.write("agent/look.txt", "brighter still\n");
    scene.push("Go on");

    assert_eq!(scene.status("look")["new"], 1);
    let got = scene.json(0, &["get", "game", "look"]);
    assert_eq!((&got["done"], &got["new"]), (&"moved".into(), &0.into()));
    assert_eq!(
        scene.read(&format!("{}/look.txt", scene.tree("look"))),
        "brighter still\n"
    );
    assert_eq!(scene.json(0, &["get", "game", "look"])["done"], "unchanged");

    // Something of both sides.
    scene.write(&format!("{}/mine.txt", scene.tree("look")), "mine\n");
    scene.fails(8, &["again", "game", "look"], "mine.txt");
    scene.json(0, &["send", "game", "look"]);
    scene.write("agent/theirs.txt", "theirs\n");
    scene.push("Theirs");
    assert_eq!(scene.json(0, &["get", "game", "look"])["done"], "merged");
    let tree = scene.tree("look");
    assert_eq!(scene.read(&format!("{tree}/mine.txt")), "mine\n");
    assert_eq!(scene.read(&format!("{tree}/theirs.txt")), "theirs\n");
    // Nobody else has the merge, but everything that is in it.
    let again = scene.json(0, &["again", "game", "look"]);
    assert_eq!(
        (&again["side"], &again["before"]),
        (&"rampe/look/2".into(), &"rampe/look/1".into())
    );
    assert!(!scene.path(&format!("{tree}/mine.txt")).exists());
    assert!(scene.path(&format!("{tree}/a.cache")).exists());
    assert_eq!(
        scene.json(0, &["again", "game", "look"])["done"],
        "unchanged"
    );
    assert_eq!(scene.status("look")["changed"], serde_json::json!([]));
}

#[test]
fn a_project_is_added_only_by_somebody_who_says_yes() {
    let scene = Scene::new();
    let url = scene.path("game.git");
    let url = url.to_str().unwrap();
    scene.fails(2, &["add", url, "--name", "other"], "--yes");
    scene.fails(2, &["add", url, "--yes"], "already");
    let mark = scene.path("mark");
    let command = format!("ext::touch {}", mark.display());
    for bad in [
        command.as_str(),
        "--upload-pack=x",
        "-u",
        "fd::3",
        "http://example.com/x",
        "nothing-here",
    ] {
        scene.fails(2, &["add", bad, "--name", "other", "--yes"], "");
    }
    assert!(!mark.exists());
    let error = scene.fails(
        2,
        &["add", "https://me:hunter2@example.com/x", "--yes"],
        "password",
    );
    assert!(!error.contains("hunter2"));
    let inside = scene.path("store/x");
    scene.fails(
        2,
        &[
            "add",
            url,
            "--yes",
            "--name",
            "other",
            "--dir",
            inside.to_str().unwrap(),
        ],
        "outside",
    );
    // One that isn't a repository leaves nothing.
    scene.fails(
        9,
        &["add", scene.path("home").to_str().unwrap(), "--yes"],
        "git could not fetch",
    );
    let projects = scene.json(0, &["list"]);
    assert_eq!(projects["projects"].as_array().unwrap().len(), 1);
    assert_eq!(
        fs::read_dir(scene.path("store/projects")).unwrap().count(),
        1
    );

    let output = scene
        .project(&["add", url, "--name", "other"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    scene.fails(3, &["branches", "other"], "no project");
    scene.fails(3, &["open", "game", "nothing"], "no branch");
    scene.fails(3, &["send", "game", "look"], "not open");
}

#[test]
fn nothing_goes_anywhere_but_to_side_branches() {
    let scene = Scene::new();
    // What a person can have in their configuration that makes git push more, or by force.
    scene.know(Some(
        "[user]\nname = Person\nemail = person@example.com\n[push]\ndefault = matching\nfollowTags = true\n\
         autoSetupRemote = true\n[remote \"origin\"]\npush = +refs/heads/*:refs/heads/*\n[commit]\ngpgSign = true\n\
         [gpg]\nprogram = /bin/false\n[push]\ngpgSign = if-asked\n[merge]\nff = only\n[status]\nshowUntrackedFiles = no\n",
    ));
    let main = scene.git("game.git", &["rev-parse", "main"]);
    let names = [
        "+main",
        "-f",
        "--force",
        "main",
        "a",
        "A-b",
        "a-b",
        "Main",
        "\u{fc}n\u{ef}/x",
        "x.y",
        "1",
        "HEAD",
    ];
    // Such a disk can't even have both at the remote.
    let folds = folds(&scene);
    let is_twin = |name: &str| matches!(name, "a-b" | "Main");
    let names: Vec<_> = names
        .into_iter()
        .filter(|n| !folds || !is_twin(n))
        .collect();
    for name in &names {
        let reference = format!("refs/heads/{name}");
        scene.git("game.git", &["update-ref", &reference, &main]);
    }
    let before = scene.remote();
    let mut dirs = Vec::new();
    for name in names.iter().copied() {
        let args = ["open", "game", "--", name];
        let opened = answer_before(
            0,
            &args,
            scene.project(&["--json", "open", "game", "--", name]).env(
                "DO",
                "echo changed > world.txt; git tag -a -m x \"tag-$$\" 2>&1",
            ),
        );
        dirs.push(opened["dir"].as_str().unwrap().to_owned());
        let args = ["--json", "send", "game", "--", name];
        let sent = answer_before(0, &args, &mut scene.project(&args));
        // `A-b` and `a-b` have one number each, because a Mac can't tell their names apart.
        let number = if is_twin(name) { 2 } else { 1 };
        assert_eq!(sent["side"], format!("rampe/{name}/{number}"));
    }
    let mut folded: Vec<_> = dirs.iter().map(|dir| dir.to_lowercase()).collect();
    folded.sort();
    folded.dedup();
    assert_eq!(folded.len(), names.len(), "{dirs:?}");
    let parent = scene.path("home/Rampe/game");
    let parent = fs::canonicalize(parent).unwrap();
    assert!(
        dirs.iter()
            .all(|dir| Path::new(dir).parent() == Some(&parent)),
        "{dirs:?}"
    );
    let (sides, others): (Vec<_>, Vec<_>) = scene
        .remote()
        .into_iter()
        .partition(|(name, _)| name.starts_with("refs/heads/rampe/"));
    assert_eq!(others, before);
    assert_eq!(sides.len(), names.len());
    // Those are not branches to open.
    scene.fails(2, &["open", "game", "rampe/main/1"], "side branch");
    let branches = scene.json(0, &["branches", "game"]);
    assert!(!branches.to_string().contains("rampe/"));
}

#[track_caller]
fn answer_before(code: i32, args: &[&str], command: &mut Command) -> Value {
    let output = command.output().unwrap();
    check(code, args, &output);
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn a_number_that_is_taken_is_left_alone() {
    let scene = Scene::new();
    scene.open("look", "echo mine > mine.txt");
    // Somebody else has the same number, with other commits.
    scene.git(
        "agent",
        &["push", "--quiet", "origin", "main:refs/heads/rampe/look/1"],
    );
    let taken = scene.git("game.git", &["rev-parse", "rampe/look/1"]);
    assert_eq!(
        scene.json(0, &["send", "game", "look"])["side"],
        "rampe/look/2"
    );
    assert_eq!(scene.git("game.git", &["rev-parse", "rampe/look/1"]), taken);
    assert_eq!(scene.status("look")["side"], "rampe/look/2");
    // Somebody goes on in ours. Theirs stays, and nothing of ours is missing in the next.
    scene.git("agent", &["fetch", "--quiet"]);
    scene.git(
        "agent",
        &["switch", "--quiet", "-c", "x", "origin/rampe/look/2"],
    );
    scene.write("agent/x.txt", "x");
    scene.commit("Into the side branch");
    scene.git(
        "agent",
        &["push", "--quiet", "origin", "HEAD:refs/heads/rampe/look/2"],
    );
    let theirs = scene.git("game.git", &["rev-parse", "rampe/look/2"]);
    scene.open("look", "echo more >> mine.txt");
    assert_eq!(
        scene.json(0, &["send", "game", "look"])["side"],
        "rampe/look/3"
    );
    assert_eq!(
        scene.git("game.git", &["rev-parse", "rampe/look/2"]),
        theirs
    );
    assert_eq!(
        scene.git("game.git", &["show", "rampe/look/3:mine.txt"]),
        "mine\nmore"
    );

    // It is there and has nothing that the branch hasn't. That is still somebody else's.
    scene.open("main", "echo mine > mine.txt");
    scene.git(
        "agent",
        &["push", "--quiet", "origin", "main:refs/heads/rampe/main/1"],
    );
    assert_eq!(
        scene.json(0, &["send", "game", "main"])["side"],
        "rampe/main/2"
    );
    // Somebody took ours over and removed it. It can come back, and what was sent stays sent.
    scene.git("game.git", &["update-ref", "-d", "refs/heads/rampe/main/2"]);
    let status = scene.status("main");
    assert_eq!((&status["unsent"], &status["own"]), (&0.into(), &1.into()));
    scene.open("main", "echo more > mine.txt");
    assert_eq!(
        scene.json(0, &["send", "game", "main"])["side"],
        "rampe/main/2"
    );
}

#[test]
fn somebody_who_is_faster_with_a_number_keeps_it() {
    let scene = Scene::new();
    scene.open("look", "echo mine > mine.txt");
    // Between our question and our push, another one arrives under the same name.
    scene.git("agent", &["switch", "--quiet", "main"]);
    scene.write("agent/other.txt", "other\n");
    scene.push("Something else");
    let main = scene.git("game.git", &["rev-parse", "main"]);
    let shim = format!(
        "case \" $* \" in *' push '*) if ! test -e '{0}/raced'; then touch '{0}/raced'; \"$REAL\" --git-dir='{0}/game.git' update-ref refs/heads/rampe/look/1 {main}; fi;; esac\nexec \"$REAL\" \"$@\"",
        scene.dir.path().display()
    );
    let path = scene.shim(&shim);
    let args = ["send", "game", "look"];
    let sent = answer(0, &args, scene.project(&args).env("PATH", path));
    assert_eq!(sent["side"], "rampe/look/2");
    assert_eq!(scene.git("game.git", &["rev-parse", "rampe/look/1"]), main);
}

impl Scene {
    /// A `PATH` with a git in front that is this script. `$REAL` is the real one.
    fn shim(&self, script: &str) -> std::ffi::OsString {
        let path = std::env::var_os("PATH").unwrap();
        let mut dirs = std::env::split_paths(&path).map(|dir| dir.join("git"));
        let real = dirs.find(|git| git.is_file()).unwrap();
        self.write(
            "shim/git",
            &format!("#!/bin/sh\nREAL='{}'\n{script}\n", real.display()),
        );
        let git = self.path("shim/git");
        fs::set_permissions(git, fs::Permissions::from_mode(0o755)).unwrap();
        let mut dirs = vec![self.path("shim")];
        dirs.extend(std::env::split_paths(&path));
        std::env::join_paths(dirs).unwrap()
    }
}

#[test]
fn a_merge_that_conflicts_was_never_there() {
    let scene = Scene::new();
    scene.open(
        "look",
        "echo mine > look.txt; echo mine > other.txt; echo x > a.cache",
    );
    scene.json(0, &["send", "game", "look"]);
    scene.write("agent/look.txt", "theirs\n");
    scene.write("agent/new.txt", "theirs\n");
    scene.push("Theirs");
    let tree = scene.tree("look");
    let (files, head) = (scene.files(&tree), scene.git(&tree, &["rev-parse", "HEAD"]));
    let got = scene.json(8, &["get", "game", "look"]);
    assert_eq!(
        (&got["done"], &got["files"]),
        (&"conflict".into(), &serde_json::json!(["look.txt"]))
    );
    assert_eq!(scene.files(&tree), files);
    assert_eq!(scene.git(&tree, &["rev-parse", "HEAD"]), head);
    assert_eq!(scene.git(&tree, &["status", "--porcelain"]), "");
    assert!(!scene.path(&format!("{tree}/.git/MERGE_HEAD")).exists());
    let text = scene.project(&["get", "game", "look"]).output().unwrap();
    assert!(String::from_utf8_lossy(&text.stdout).contains("\n  look.txt\n"));

    // With changes that weren't sent it doesn't even try.
    scene.write(&format!("{tree}/look.txt"), "more\n");
    scene.fails(8, &["get", "game", "look"], "look.txt. Send them first");
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "more\n");
    scene.json(0, &["send", "game", "look"]);
    scene.json(0, &["again", "game", "look"]);
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "theirs\n");
    assert_eq!(
        scene.git("game.git", &["show", "rampe/look/1:look.txt"]),
        "more"
    );
}

/// What `get` has put together has nothing in it that isn't at the remote already.
#[test]
fn a_merge_that_rampe_has_made_is_nothing_to_lose() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    let close = ["close", "game", "look"];
    let merge = |mine: &str| {
        scene.open("look", &format!("echo {mine} > {mine}.txt"));
        scene.json(0, &["send", "game", "look"]);
        scene.write("agent/theirs.txt", &format!("beside {mine}\n"));
        scene.push("Theirs");
        assert_eq!(scene.json(0, &["get", "game", "look"])["done"], "merged");
    };
    merge("one");
    let sent = scene.remote();
    assert_eq!(scene.json(0, &close)["done"], "closed");
    assert_eq!(scene.remote(), sent);
    // Two of them, and somebody has removed the folder.
    merge("two");
    merge("three");
    fs::remove_dir_all(scene.path(&tree)).unwrap();
    scene.json(0, &close);

    // What else is in it still counts: something that isn't committed,
    merge("four");
    let unsent = |all: usize, work: usize| {
        let status = scene.status("look");
        assert_eq!(
            (&status["unsent"], &status["unsent_work"]),
            (&all.into(), &work.into())
        );
    };
    unsent(1, 0);
    // Whoever starts again loses nothing by it either.
    let again = scene.json(0, &["again", "game", "look"]);
    assert_eq!(again["before"], "rampe/look/3");
    unsent(0, 0);
    merge("five");
    unsent(1, 0);
    scene.write(&format!("{tree}/more.txt"), "more\n");
    scene.fails(8, &close, "more.txt");
    fs::remove_file(scene.path(&format!("{tree}/more.txt"))).unwrap();
    // a commit that was never sent and is below it,
    let commit = |args: &[&str]| scene.git(&tree, &[&["commit", "--quiet"], args].concat());
    commit(&["--allow-empty", "-m", "By hand"]);
    scene.write("agent/theirs.txt", "once more\n");
    scene.push("Theirs");
    assert_eq!(scene.json(0, &["get", "game", "look"])["done"], "merged");
    unsent(3, 1);
    for command in [&close[..], &["again", "game", "look"], &["remove", "game"]] {
        let error = scene.fails(8, command, "never sent");
        assert!(!error.contains("2 commits"), "{error}");
    }
    scene.json(0, &["send", "game", "look"]);
    // one that somebody has changed,
    scene.write("agent/theirs.txt", "and once more\n");
    scene.push("Theirs");
    assert_eq!(scene.json(0, &["get", "game", "look"])["done"], "merged");
    let made = scene.git(&tree, &["rev-parse", "HEAD"]);
    scene.write(&format!("{tree}/theirs.txt"), "mine\n");
    commit(&["--all", "--amend", "--no-edit"]);
    scene.fails(8, &close, "a commit in it was never sent");
    scene.git(&tree, &["reset", "--quiet", "--hard", &made]);
    // and one of the person's own with the same words.
    scene.git(&tree, &["reset", "--quiet", "--hard", "HEAD^"]);
    let words = "Get the new commits of look";
    let own = ["merge", "--quiet", "--no-ff", "-m", words, "origin/look"];
    scene.git(&tree, &own);
    scene.fails(8, &close, "a commit in it was never sent");
    scene.git(&tree, &["reset", "--quiet", "--hard", &made]);
    scene.json(0, &["remove", "game"]);
}

/// Nobody may take it for sent as long as the folder is there.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn a_merge_is_still_to_be_sent_after_an_interrupted_close() {
    let scene = Scene::new();
    scene.open("look", "echo mine > mine.txt");
    let send = ["send", "game", "look"];
    scene.json(0, &send);
    scene.write("agent/theirs.txt", "theirs\n");
    scene.push("Theirs");
    assert_eq!(scene.json(0, &["get", "game", "look"])["done"], "merged");
    let close = ["close", "game", "look"];
    for point in ["closing", "away"] {
        scene.kill_when(point, "", &close);
        assert_eq!(scene.json(0, &["get", "game", "look"])["unsent"], 1);
    }
    let sent = scene.json(0, &send);
    assert_eq!(sent["done"], "sent");
    let side = scene.git("game.git", &["rev-parse", "rampe/look/1"]);
    assert_eq!(sent["commit"], side);
    // Once nothing but the end of it is missing, that comes by itself.
    scene.write("agent/theirs.txt", "more\n");
    scene.push("Theirs");
    assert_eq!(scene.json(0, &["get", "game", "look"])["done"], "merged");
    scene.kill_when("closed", "", &close);
    scene.json(0, &["remove", "game"]);
}

#[test]
fn what_git_ignores_is_never_written_over() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open(
        "look",
        "echo mine > notes.cache; mkdir bin; echo mine > bin/tool",
    );
    // The branch begins to track the same names.
    scene.write("agent/.gitignore", "out/\n");
    scene.write("agent/notes.cache", "theirs\n");
    scene.write("agent/bin/tool", "theirs\n");
    scene.push("Track them");
    let error = scene.fails(8, &["get", "game", "look"], "notes.cache");
    assert!(error.contains("bin/tool"), "{error}");
    assert_eq!(scene.read(&format!("{tree}/notes.cache")), "mine\n");
    assert_eq!(scene.read(&format!("{tree}/bin/tool")), "mine\n");
    let status = scene.status("look");
    assert_eq!(
        (&status["trouble"], &status["changed"]),
        (&Value::Null, &serde_json::json!([]))
    );
    // The same if it is rewritten, or merged.
    scene.git("agent", &["reset", "--quiet", "--hard", "HEAD~2"]);
    scene.write("agent/bin", "a file now\n");
    scene.git("agent", &["add", "--force", "bin"]);
    scene.push("Rewritten");
    scene.fails(8, &["get", "game", "look"], "bin");
    scene.write(&format!("{tree}/mine.txt"), "mine\n");
    scene.json(0, &["send", "game", "look"]);
    scene.fails(8, &["again", "game", "look"], "bin");
    assert_eq!(scene.read(&format!("{tree}/bin/tool")), "mine\n");
    assert_eq!(scene.status("look")["side"], "rampe/look/1");
    fs::remove_dir_all(scene.path(&format!("{tree}/bin"))).unwrap();
    assert_eq!(
        scene.json(0, &["again", "game", "look"])["side"],
        "rampe/look/2"
    );
    assert_eq!(scene.read(&format!("{tree}/notes.cache")), "mine\n");
}

#[test]
fn a_branch_can_be_rewritten() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    let rewrite = |text: &str| {
        scene.write("agent/look.txt", text);
        scene.git("agent", &["add", "--all"]);
        scene.git(
            "agent",
            &["commit", "--quiet", "--amend", "-m", text.trim()],
        );
        scene.git("agent", &["push", "--quiet", "--force", "origin", "look"]);
    };
    scene.open("look", "true");
    rewrite("cold\n");
    let status = scene.status("look");
    assert_eq!(
        (&status["rewritten"], &status["own"]),
        (&true.into(), &0.into())
    );
    assert_eq!(scene.json(0, &["get", "game", "look"])["done"], "moved");
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "cold\n");

    scene.write(&format!("{tree}/mine.txt"), "mine\n");
    scene.json(0, &["send", "game", "look"]);
    rewrite("colder\n");
    let got = scene.json(8, &["get", "game", "look"]);
    assert_eq!(
        (&got["done"], &got["own"]),
        (&"rewritten".into(), &1.into())
    );
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "cold\n");
    let again = scene.json(0, &["again", "game", "look"]);
    assert_eq!(
        (&again["done"], &again["own"]),
        (&"started".into(), &0.into())
    );
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "colder\n");
    // Whoever goes back to the side branch from before doesn't get the old commits merged in.
    scene.git(&tree, &["switch", "--quiet", "rampe/look/1"]);
    let got = scene.json(8, &["get", "game", "look"]);
    assert_eq!(
        (&got["done"], &got["own"]),
        (&"rewritten".into(), &1.into())
    );
    scene.git(&tree, &["switch", "--quiet", "rampe/look/2"]);
    // An old name of the branch is not the person's work, also when nobody else has it any more.
    rewrite("coldest\n");
    let closed = scene.json(0, &["close", "game", "look"]);
    assert_eq!(closed["done"], "closed");
    scene.json(0, &["remove", "game"]);
    assert!(!scene.path("home/Rampe/game").exists());
}

#[test]
fn a_branch_can_go_after_its_merge() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > mine.txt");
    scene.git("game.git", &["update-ref", "-d", "refs/heads/look"]);
    let status = scene.status("look");
    assert_eq!(
        (&status["gone"], &status["trouble"]),
        (&true.into(), &Value::Null)
    );
    assert_eq!(
        scene.json(0, &["send", "game", "look"])["side"],
        "rampe/look/1"
    );
    scene.fails(3, &["get", "game", "look"], "nothing to get");
    scene.fails(3, &["again", "game", "look"], "no branch");
    let opened = scene.open("look", "echo more > mine.txt");
    assert_eq!(opened["changed"][0]["path"], "mine.txt");
    scene.json(0, &["send", "game", "look"]);
    // The side branch goes too. It was sent, so nothing is lost that nobody has seen.
    scene.git("game.git", &["update-ref", "-d", "refs/heads/rampe/look/1"]);
    assert_eq!(scene.status("look")["unsent"], 0);
    scene.json(0, &["close", "game", "look"]);
    assert!(!scene.path(&tree).exists());
    // Another one takes its place, inside of the name.
    scene.git(
        "agent",
        &["push", "--quiet", "origin", "look:refs/heads/look/new"],
    );
    scene.open("look/new", "echo x > x.txt");
    assert_eq!(
        scene.json(0, &["send", "game", "look/new"])["side"],
        "rampe/look/new/1"
    );
}

#[test]
fn a_worktree_goes_only_when_everything_was_sent() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > mine.txt; echo x > a.cache");
    let files = scene.files(&tree);
    for command in [&["close", "game", "look"][..], &["remove", "game"]] {
        scene.fails(8, command, "mine.txt");
        assert_eq!(scene.files(&tree), files);
    }
    // A commit that nobody sent.
    scene.git(&tree, &["add", "mine.txt"]);
    scene.git(&tree, &["commit", "--quiet", "-m", "By hand"]);
    assert_eq!(scene.status("look")["unsent"], 1);
    scene.fails(8, &["close", "game", "look"], "never sent");
    // Another branch in the same worktree.
    scene.git(&tree, &["switch", "--quiet", "-c", "own"]);
    for command in ["close", "send", "get", "again"] {
        scene.fails(8, &[command, "game", "look"], "it is on `own`");
    }
    assert!(
        scene.status("look")["trouble"]
            .as_str()
            .unwrap()
            .contains("own")
    );
    scene.git(&tree, &["switch", "--quiet", "rampe/look/1"]);
    assert_eq!(scene.json(0, &["send", "game", "look"])["files"], 0);
    scene.git(&tree, &["branch", "--quiet", "-D", "own"]);
    // What git ignores is nowhere else, so somebody has to say that it may go.
    scene.write(&format!("{tree}/deep/b.cache"), "12345678");
    let ignored = scene.status("look")["ignored"].clone();
    assert_eq!(
        ignored,
        serde_json::json!([
            {"branch": "look", "path": "a.cache", "size": 2, "repository": false},
            {"branch": "look", "path": "deep/", "size": 8, "repository": false},
        ])
    );
    for command in [&["close", "game", "look"][..], &["remove", "game"]] {
        let error = scene.fails(
            8,
            command,
            "a.cache (2 B), deep/ (8 B). Nothing was removed",
        );
        assert!(error.contains("--yes"), "{error}");
    }
    fs::remove_dir_all(scene.path(&format!("{tree}/deep"))).unwrap();
    let closed = scene.json(0, &["close", "game", "look", "--yes"]);
    assert_eq!(closed["ignored"], serde_json::json!(["a.cache"]));
    assert!(!scene.path(&tree).exists());
    // The next time it is another side branch.
    assert_eq!(
        scene.open("look", "echo stash > look.txt")["side"],
        "rampe/look/2"
    );
    // What is only stashed or in another branch is in no worktree.
    scene.git(&tree, &["stash", "push", "--quiet"]);
    scene.fails(8, &["remove", "game"], "git stash");
    scene.git(&tree, &["stash", "drop", "--quiet"]);
    scene.git(&tree, &["branch", "own", "rampe/look/1"]);
    scene.git(&tree, &["worktree", "add", "--quiet", "../by-hand", "own"]);
    scene.fails(8, &["remove", "game"], "didn't make");
    scene.git(&tree, &["worktree", "remove", "../by-hand"]);
    scene.git("agent", &["fetch", "--quiet"]);
    let removed = scene.json(0, &["remove", "game"]);
    assert_eq!(removed["closed"][0]["branch"], "look");
    assert_eq!(
        fs::read_dir(scene.path("store/projects")).unwrap().count(),
        0
    );
    assert!(!scene.path("home/Rampe/game").exists());
}

#[test]
fn a_directory_that_is_gone_or_another_one_is_not_mistaken() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open(
        "look",
        "echo mine > mine.txt; git add .; git commit -qm mine",
    );
    // Around the worktree is a repository of something else.
    scene.git("home", &["init", "--quiet"]);
    let before = scene.git("home", &["status", "--porcelain"]);
    fs::remove_file(scene.path(&format!("{tree}/.git"))).unwrap();
    for command in ["send", "get", "again", "close", "open"] {
        scene.fails(5, &[command, "game", "look"], "no worktree of this project");
    }
    assert_eq!(scene.git("home", &["status", "--porcelain"]), before);
    assert_eq!(scene.read(&format!("{tree}/mine.txt")), "mine\n");

    fs::remove_dir_all(scene.path(&tree)).unwrap();
    assert!(
        scene.status("look")["trouble"]
            .as_str()
            .unwrap()
            .contains("isn't there")
    );
    scene.fails(8, &["close", "game", "look"], "never sent");
    // Opening brings back what was committed.
    let opened = scene.open("look", "true");
    assert_eq!(
        (&opened["unsent"], &opened["changed"]),
        (&1.into(), &serde_json::json!([]))
    );
    assert_eq!(scene.read(&format!("{tree}/mine.txt")), "mine\n");
    scene.json(0, &["send", "game", "look"]);
    fs::remove_dir_all(scene.path(&tree)).unwrap();
    scene.json(0, &["close", "game", "look"]);
}

#[test]
fn a_program_runs_once_and_outlives_rampe() {
    let scene = Scene::new();
    let gate = scene.path("gate");
    let script = format!(
        "echo $$ > ../../../pid; while ! test -e '{}'; do sleep 0.05; done; echo last words; echo saved > late.txt",
        gate.display()
    );
    let args = ["open", "game", "look"];
    let mut child = scene
        .project(&args)
        .env("DO", script)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    until("the program runs", || scene.path("home/pid").exists());
    scene.fails(8, &args, "open already");
    let words = "Close it first, then get the new commits";
    scene.fails(8, &["get", "game", "look"], words);
    for command in [
        &["again", "game", "look"][..],
        &["close", "game", "look"],
        &["remove", "game"],
    ] {
        scene.fails(8, command, "still open");
    }
    assert_eq!(scene.status("look")["running"], true);
    // Sending works meanwhile.
    scene.write(&format!("{}/mine.txt", scene.tree("look")), "mine\n");
    scene.json(0, &["send", "game", "look"]);

    kill("-INT", &child);
    assert_eq!(child.wait().unwrap().code(), Some(0));
    assert_eq!(scene.status("look")["running"], true);
    scene.fails(8, &args, "open already");
    fs::write(&gate, "").unwrap();
    until("it has ended", || scene.status("look")["running"] == false);
    // It could go on printing.
    let status = scene.status("look");
    assert!(
        fs::read_to_string(status["log"].as_str().unwrap())
            .unwrap()
            .contains("last words")
    );
    assert_eq!(status["changed"][0]["path"], "late.txt");

    let output = scene
        .project(&args)
        .env("DO", "exit 3")
        .arg("--json")
        .output()
        .unwrap();
    check(7, &args, &output);
}

#[test]
fn only_a_program_in_the_worktree_is_started() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    let edit = format!("{tree}/tools/edit");
    scene.open("look", "true");
    let original = scene.read(&edit);
    fs::remove_file(scene.path(&edit)).unwrap();
    scene.fails(5, &["open", "game", "look"], "isn't there");
    symlink("/bin/sh", scene.path(&edit)).unwrap();
    scene.fails(5, &["open", "game", "look"], "somewhere else");
    fs::remove_file(scene.path(&edit)).unwrap();
    scene.write(&edit, &original);
    scene.fails(5, &["open", "game", "look"], "not executable");
    // The manifest is that of the worktree, as it is now.
    let manifest = format!("{tree}/rampe.toml");
    let text = scene.read(&manifest);
    let (start, _) = text.split_once("[checkout]").unwrap();
    scene.write(&manifest, start);
    scene.fails(5, &["open", "game", "look"], "no [checkout]");
    fs::remove_file(scene.path(&manifest)).unwrap();
    scene.fails(5, &["open", "game", "look"], "no rampe.toml");
}

#[test]
fn compiled_files_come_from_a_release_that_fits() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    let lib = format!("{tree}/bin/lib");
    scene.write("agent/rampe.toml", &manifest(&library("bin/lib")));
    scene.push("The library");
    let args = ["open", "game", "look"];
    scene.fails(5, &args, "knows no release");
    let first = scene.publish();
    // Something else changes, and the release still fits.
    scene.write("agent/world.txt", "other\n");
    scene.push("Not native");
    let opened = scene.open("look", "cat bin/lib");
    assert_eq!(
        opened["files"]["bin/lib"]["release"]["release"],
        first.as_str()
    );
    assert_eq!(opened["files"]["bin/lib"]["fit"], "same");
    assert_eq!(opened["changed"], serde_json::json!([]));
    assert_eq!(scene.read(&lib), "engine one\n");

    // The branch gets another engine, and there is no release of it.
    scene.write("agent/native/lib.txt", "engine two\n");
    scene.push("Native");
    scene.json(0, &["get", "game", "look"]);
    let error = scene.fails(5, &args, "made from what this branch has in native");
    assert!(error.contains(&first), "{error}");
    let anyway = scene.json(0, &["open", "game", "look", "--anyway"]);
    assert_eq!(anyway["files"]["bin/lib"]["fit"], "other");
    assert!(
        anyway["remarks"][0]
            .as_str()
            .unwrap()
            .contains("something else")
    );

    // The nearest is one that the branch goes on from, and not the newest of all.
    scene.git("agent", &["switch", "--quiet", "--detach", "main"]);
    scene.write("agent/native/lib.txt", "engine elsewhere\n");
    scene.commit("Elsewhere");
    let elsewhere = scene.publish();
    scene.git("agent", &["switch", "--quiet", "look"]);
    let error = scene.fails(5, &args, "made from what this branch has in native");
    assert!(
        error.contains(&first) && !error.contains(&elsewhere),
        "{error}"
    );

    // One with changes that nobody has committed counts only while there is no other.
    scene.write("agent/world.txt", "not committed\n");
    let dirty = scene.publish();
    let opened = scene.open("look", "true");
    assert_eq!(opened["files"]["bin/lib"]["fit"], "uncommitted");
    assert_eq!(
        opened["files"]["bin/lib"]["release"]["release"],
        dirty.as_str()
    );
    assert!(
        opened["remarks"][0]
            .as_str()
            .unwrap()
            .contains("nobody has committed")
    );
    assert_eq!(scene.read(&lib), "engine two\n");
    scene.git("agent", &["checkout", "--quiet", "world.txt"]);
    let clean = scene.publish();
    scene.write("agent/world.txt", "not committed again\n");
    scene.publish();
    scene.git("agent", &["checkout", "--quiet", "world.txt"]);
    let opened = scene.open("look", "true");
    assert_eq!(
        opened["files"]["bin/lib"]["release"]["release"],
        clean.as_str()
    );
    assert_eq!(opened["remarks"], serde_json::json!([]));

    // A person who changes the source of it has none that fits.
    scene.write(&format!("{tree}/native/lib.txt"), "mine\n");
    scene.fails(5, &args, "there are changes in");
    scene.git(&tree, &["checkout", "--quiet", "native"]);
    // One that they made is theirs.
    scene.write(&lib, "my own\n");
    let opened = scene.open("look", "true");
    assert!(
        opened["remarks"][0]
            .as_str()
            .unwrap()
            .contains("so it stays")
    );
    assert_eq!(opened["files"], serde_json::json!({}));
    assert_eq!(scene.read(&lib), "my own\n");
    fs::remove_file(scene.path(&lib)).unwrap();
    scene.open("look", "true");
    assert_eq!(scene.read(&lib), "engine two\n");
}

#[test]
fn a_release_fits_after_its_commit_was_rewritten() {
    let scene = Scene::new();
    scene.write("agent/rampe.toml", &manifest(&library("bin/lib")));
    scene.commit("The library");
    // This commit is somewhere at the remote and on no branch that a clone gets.
    scene.git(
        "agent",
        &["push", "--quiet", "origin", "HEAD:refs/pull/1/head"],
    );
    scene.git(
        "game.git",
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );
    let release = scene.publish();
    scene.git(
        "agent",
        &[
            "commit",
            "--quiet",
            "--amend",
            "-m",
            "The library, in other words",
        ],
    );
    scene.git("agent", &["push", "--quiet", "origin", "look"]);
    let opened = scene.open("look", "true");
    assert_eq!(
        opened["files"]["bin/lib"]["release"]["release"],
        release.as_str()
    );
}

#[test]
fn a_file_from_a_release_goes_only_where_it_may() {
    for (to, prepare, words) in [
        ("lib", "true", "doesn't ignore"),
        ("world.txt", "true", "git tracks that"),
        (
            "bin/lib",
            "ln -s ../../../../elsewhere bin",
            "a link on the way",
        ),
        (
            "bin/lib",
            "mkdir bin; ln -s ../../../../elsewhere/lib bin/lib",
            "a link on the way",
        ),
        ("bin/lib", "mkdir -p bin/lib", "no file there"),
        ("bin/lib", "echo x > bin", "no directory"),
        (
            "bin/tracked",
            "mkdir bin; echo x > bin/tracked; git add -f bin/tracked",
            "git tracks that",
        ),
    ] {
        let scene = Scene::new();
        fs::create_dir(scene.path("elsewhere")).unwrap();
        scene.open("look", prepare);
        scene.write("agent/rampe.toml", &manifest(&library(to)));
        scene.push("The library");
        scene.publish();
        let tree = scene.tree("look");
        // Without a commit, because some of what is there can't be sent.
        fs::copy(
            scene.path("agent/rampe.toml"),
            scene.path(&format!("{tree}/rampe.toml")),
        )
        .unwrap();
        let error = scene.fails(4, &["open", "game", "look", "--anyway"], words);
        assert!(error.contains(to), "{error}");
        assert_eq!(fs::read_dir(scene.path("elsewhere")).unwrap().count(), 0);
    }
}

#[test]
fn whoever_git_doesnt_know_hears_that_before_anything_is_committed() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > mine.txt");
    let head = scene.git(&tree, &["rev-parse", "HEAD"]);
    for config in [
        None,
        Some("[user]\nname = Person\n"),
        Some("[user]\nemail = p@example.com\n"),
    ] {
        scene.know(config);
        scene.fails(
            2,
            &["send", "game", "look"],
            "git config --global user.name",
        );
        assert_eq!(scene.git(&tree, &["rev-parse", "HEAD"]), head);
        assert_eq!(scene.git(&tree, &["status", "--porcelain"]), "?? mine.txt");
    }
}

#[test]
fn large_files_and_repositories_are_named_and_not_sent() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open(
        "look",
        "echo mine > mine.txt; truncate -s 50000001 big.bin; truncate -s 50000000 ok.bin",
    );
    let error = scene.fails(2, &["send", "game", "look"], "big.bin (50.0 MB)");
    assert!(!error.contains("ok.bin"), "{error}");
    // Whoever only ignores it has to know what that means.
    assert!(error.contains("stays on this computer only"), "{error}");
    assert_eq!(
        scene.git(&tree, &["log", "--format=%s", "-1"]),
        "Warmer light"
    );
    fs::remove_file(scene.path(&format!("{tree}/ok.bin"))).unwrap();
    assert_eq!(
        scene.json(0, &["send", "game", "look", "--large"])["files"],
        2
    );

    scene.git(&tree, &["init", "--quiet", "inner"]);
    scene.write(&format!("{tree}/inner/work.txt"), "mine\n");
    scene.git(&format!("{tree}/inner"), &["add", "."]);
    scene.git(&format!("{tree}/inner"), &["commit", "--quiet", "-m", "x"]);
    scene.fails(2, &["send", "game", "look"], "repository of its own");
    scene.fails(8, &["close", "game", "look"], "inner");
    assert_eq!(scene.read(&format!("{tree}/inner/work.txt")), "mine\n");
}

#[test]
fn a_merge_that_somebody_began_is_theirs_to_finish() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > look.txt; git commit -qam mine");
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    scene.git(&tree, &["fetch", "--quiet"]);
    let merge = Command::new("git")
        .args([
            "-c",
            "user.name=x",
            "-c",
            "user.email=x@example.com",
            "merge",
            "origin/look",
        ])
        .current_dir(scene.path(&tree))
        .output()
        .unwrap();
    assert!(!merge.status.success());
    let text = scene.read(&format!("{tree}/look.txt"));
    for command in ["send", "get", "again", "close"] {
        scene.fails(8, &[command, "game", "look"], "both sides of look.txt");
    }
    assert_eq!(scene.read(&format!("{tree}/look.txt")), text);
}

#[test]
fn ssh_is_told_not_to_ask() {
    let scene = Scene::new();
    // Does what a server would, and writes down how it was called.
    scene.write(
        "bin/ssh",
        "#!/bin/sh\necho \"$*\" >> \"$SSH_LOG\"\nfor last; do :; done\nexec sh -c \"$last\"\n",
    );
    fs::set_permissions(scene.path("bin/ssh"), fs::Permissions::from_mode(0o755)).unwrap();
    let mut dirs = vec![scene.path("bin")];
    dirs.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let path = std::env::join_paths(dirs).unwrap();
    let url = format!(
        "ssh://git@example.invalid{}",
        scene.path("game.git").display()
    );
    let log = scene.path("ssh.log");
    let run = |args: &[&str]| {
        answer(
            0,
            args,
            scene
                .project(args)
                .env("PATH", &path)
                .env("SSH_LOG", &log)
                .env("DO", "echo x > x.txt"),
        )
    };
    run(&["add", &url, "--name", "far", "--yes"]);
    run(&["open", "far", "look"]);
    run(&["send", "far", "look"]);
    let said = scene.read("ssh.log");
    let calls: Vec<_> = said.lines().filter(|line| line.contains("git-")).collect();
    assert!(calls.len() >= 4, "{said}");
    for call in calls {
        assert!(call.contains("BatchMode=yes"), "{call}");
    }
}

#[test]
fn logins_are_in_no_error() {
    let scene = Scene::new();
    // The person's git turns the address into one with a password. Nobody listens there.
    scene.know(Some(
        "[url \"https://me:hunter2@127.0.0.1:1/\"]\ninsteadOf = https://example.invalid/\n",
    ));
    let error = scene.fails(
        9,
        &["add", "https://example.invalid/x", "--yes"],
        "127.0.0.1",
    );
    assert!(!error.contains("hunter2"), "{error}");
}

#[test]
fn a_remote_that_is_away_stops_only_what_needs_it() {
    let scene = Scene::new();
    scene.open("look", "echo mine > mine.txt");
    fs::rename(scene.path("game.git"), scene.path("away.git")).unwrap();
    let error = scene.fails(
        9,
        &["send", "game", "look"],
        "committed here and not sent yet",
    );
    assert!(error.contains("git could not"), "{error}");
    let status = scene.status("look");
    assert_eq!(
        (&status["unsent"], &status["changed"]),
        (&1.into(), &serde_json::json!([]))
    );
    let opened = scene.open("look", "true");
    assert!(
        opened["remarks"][0]
            .as_str()
            .unwrap()
            .contains("opened as it was")
    );
    scene.fails(9, &["open", "game", "main"], "git could not fetch");
    scene.fails(8, &["close", "game", "look"], "never sent");
    fs::rename(scene.path("away.git"), scene.path("game.git")).unwrap();
    let sent = scene.json(0, &["send", "game", "look"]);
    assert_eq!((&sent["done"], &sent["files"]), (&"sent".into(), &0.into()));
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn sending_that_is_killed_loses_nothing() {
    killed("send", &["send", "game", "look"], |scene| {
        assert_eq!(scene.status("look")["unsent"], 0);
        let sides = scene.remote().into_iter();
        let sides: Vec<_> = sides.filter(|(name, _)| name.contains("rampe/")).collect();
        let (name, _) = sides.last().unwrap();
        let mine = format!("{name}:mine.txt");
        assert_eq!(scene.git("game.git", &["show", &mine]), "mine");
    });
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn getting_that_is_killed_loses_nothing() {
    killed("moved", &["get", "game", "look"], |scene| {
        let here = scene.git(&scene.tree("look"), &["rev-parse", "HEAD"]);
        assert_eq!(here, scene.git("game.git", &["rev-parse", "look"]));
    });
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn a_merge_that_is_killed_loses_nothing() {
    killed("merged", &["get", "game", "look"], |scene| {
        let mine = format!("{}/mine.txt", scene.tree("look"));
        assert_eq!(scene.read(&mine), "mine\n");
    });
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn starting_again_that_is_killed_loses_nothing() {
    killed("again", &["again", "game", "look"], |scene| {
        let mine = format!("{}/mine.txt", scene.tree("look"));
        assert!(!scene.path(&mine).exists());
        assert_ne!(scene.status("look")["side"], "rampe/look/1");
        assert_eq!(
            scene.git("game.git", &["show", "rampe/look/1:mine.txt"]),
            "mine"
        );
    });
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn opening_that_is_killed_loses_nothing() {
    killed("new", &["open", "game", "main"], |_| {});
}

/// Kills Rampe before and after each thing that it asks git to do, and at each point where it
/// changes files itself. Then the same command is given again, and must come to the same end.
fn killed(what: &str, args: &[&str], is_done: fn(&Scene)) {
    for kind in ["before", "after", "middle"] {
        // Sending changes no files.
        if (what, kind) == ("send", "middle") {
            continue;
        }
        for step in 1.. {
            assert!(step < 100, "{what} never ends");
            let scene = Scene::new();
            if what != "new" {
                scene.open("look", "true");
                if what != "moved" {
                    scene.write(&format!("{}/mine.txt", scene.tree("look")), "mine\n");
                }
                if matches!(what, "merged" | "again") {
                    scene.json(0, &["send", "game", "look"]);
                }
                if what != "send" {
                    scene.write("agent/look.txt", "theirs\n");
                    scene.write("agent/deep/new.txt", "theirs\n");
                    scene.write("agent/world.txt", "a long text of theirs\n");
                    fs::remove_file(scene.path("agent/old.txt")).unwrap();
                    scene.push("Theirs");
                }
            }
            let killed = scene.kill_at(step, kind, args);
            if !killed {
                // It must have been killed at least once, or this shows nothing.
                assert!(step > 1, "{what} was never killed {kind} something");
                break;
            }
            let context = format!("{what}, killed {kind} step {step}");
            eprintln!("{context}");
            if what == "send" {
                let tree = scene.tree("look");
                assert_eq!(
                    scene.read(&format!("{tree}/mine.txt")),
                    "mine\n",
                    "{context}"
                );
            }
            scene.json(0, args);
            is_done(&scene);
            let branch = args[2];
            let status = scene.status(branch);
            assert_eq!(status["changed"], serde_json::json!([]), "{context}");
            assert_eq!(status["trouble"], Value::Null, "{context}");
            let tree = scene.tree(branch);
            assert_eq!(status["kept"], serde_json::json!([]), "{context}");
            assert!(!scene.stage(branch).exists(), "{context}");
            if what != "send" {
                // Every file is as the commit has it, and the empty directories are gone.
                assert_eq!(
                    scene.git(&tree, &["status", "--porcelain"]),
                    "",
                    "{context}"
                );
                assert_eq!(scene.git(&tree, &["diff", "HEAD"]), "", "{context}");
            }
        }
    }
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn what_a_person_does_after_an_interruption_is_theirs() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    scene.write("agent/look.txt", "theirs\n");
    scene.write("agent/world.txt", "a long text of theirs\n");
    scene.write("agent/deep/new.txt", "theirs\n");
    scene.write("agent/woods/one.txt", "theirs\n");
    scene.push("Theirs");
    let get = ["get", "game", "look"];
    scene.kill_when("traded", "look.txt", &get);
    assert_eq!(scene.read(&format!("{tree}/deep/new.txt")), "theirs\n");
    assert!(scene.status("look")["trouble"].is_string());
    // Nothing that git could merge, a file where a directory comes, and one of their own.
    scene.write(&format!("{tree}/world.txt"), "mine\n");
    scene.write(&format!("{tree}/deep/new.txt"), "mine too\n");
    scene.write(&format!("{tree}/woods"), "a file of mine\n");
    scene.write(&format!("{tree}/more.txt"), "mine as well\n");
    let got = scene.json(0, &get);
    assert_eq!(got["done"], "moved");
    // The new files are all there, and theirs are next to the folder.
    let files = scene.files(&scene.kept("look"));
    let expected = [
        ("deep/new.txt", "mine too\n"),
        ("woods", "a file of mine\n"),
        ("world.txt", "mine\n"),
    ];
    assert_eq!(files, expected.map(|(a, b)| (a.to_owned(), b.to_owned())));
    let named = got["kept"].as_array().unwrap();
    assert_eq!(named.len(), 3);
    for (path, (name, _)) in named.iter().zip(expected) {
        assert!(
            path.as_str()
                .unwrap()
                .ends_with(&format!("look (kept)/{name}"))
        );
    }
    let output = scene.project(&["status", "game", "look"]).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("these files of yours could not stay in the folder"),
        "{text}"
    );
    for (name, text) in [
        ("world.txt", "a long text of theirs\n"),
        ("deep/new.txt", "theirs\n"),
        ("woods/one.txt", "theirs\n"),
    ] {
        assert_eq!(scene.read(&format!("{tree}/{name}")), text);
    }
    let changed = scene.git(&tree, &["status", "--porcelain"]);
    assert_eq!(changed, "?? more.txt");
    assert_eq!(scene.json(0, &["send", "game", "look"])["files"], 1);
    // They are named until somebody has seen to them.
    let closed = scene.json(0, &["close", "game", "look"]);
    assert_eq!(closed["kept"].as_array().unwrap().len(), 3);
    assert_eq!(scene.files(&scene.kept("look")).len(), 3);
    fs::remove_dir_all(scene.path(&scene.kept("look"))).unwrap();
    assert_eq!(scene.open("look", "true")["kept"], serde_json::json!([]));
}

#[test]
fn placing_a_file_that_is_killed_goes_on() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.write("agent/rampe.toml", &manifest(&library("bin/lib")));
    scene.push("The library");
    scene.publish();
    scene.open("look", "true");
    let trees = scene.path("store/projects/game/trees");
    let record = fs::read_dir(trees).unwrap().next().unwrap().unwrap();
    let record = record.path().join("tree.json");
    let lib = scene.path(&format!("{tree}/bin/lib"));
    let new = scene.path(&format!("{tree}/bin/lib.rampe-new"));
    // As it is before the file has its name, and right after that.
    for has_name in [false, true] {
        let text = fs::read_to_string(&record).unwrap();
        let mut value: Value = serde_json::from_str(&text).unwrap();
        let file = value["placed"]
            .as_object_mut()
            .unwrap()
            .remove("bin/lib")
            .unwrap();
        value["placing"] = serde_json::json!({ "to": "bin/lib", "new": new, "file": file });
        fs::write(&record, value.to_string()).unwrap();
        if !has_name {
            fs::remove_file(&lib).unwrap();
            fs::write(&new, "engi").unwrap();
        }
        let opened = scene.open("look", "true");
        assert_eq!(opened["remarks"], serde_json::json!([]));
        assert_eq!(opened["files"]["bin/lib"]["fit"], "same");
        assert_eq!(fs::read_to_string(&lib).unwrap(), "engine one\n");
        assert!(!new.exists());
    }
}

impl Scene {
    /// Runs a command that is killed at the given step: before or after something that it asks git
    /// to do, or in the middle of changing files itself. Whether it got that far.
    fn kill_at(&self, step: usize, kind: &str, args: &[&str]) -> bool {
        let count = self.path("count");
        let _ = fs::remove_file(&count);
        let count = count.display();
        let body = match kind {
            "before" => {
                format!("test $n = {step} && {{ kill -9 $PPID; exit 1; }}\nexec \"$REAL\" \"$@\"")
            }
            "after" => format!(
                "test $n = {step} || exec \"$REAL\" \"$@\"\n\"$REAL\" \"$@\" > /dev/null; kill -9 $PPID; exit 1"
            ),
            _ => format!("test $n = {step} && kill -9 $PPID"),
        };
        let script =
            format!("n=$(($(cat '{count}' 2>/dev/null) + 1)); echo $n > '{count}'\n{body}");
        let mut command = self.project(args);
        match kind {
            "middle" => command.env("RAMPE_TEST_HOOK", self.hook(&script)),
            _ => command.env("PATH", self.shim(&script)),
        };
        // Git may still be at it.
        command.output().unwrap().status.code().is_none()
    }

    /// A program that Rampe runs at each point where it changes files, with the name of the point
    /// and the path that it is about.
    fn hook(&self, script: &str) -> PathBuf {
        let path = self.path("hook");
        self.write("hook", &format!("#!/bin/sh\n{script}\n"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// Runs a command, and this at one point of it.
    fn at_point(&self, point: &str, file: &str, script: &str, args: &[&str]) -> Output {
        let hook = self.hook(&format!(
            "case \"$1 $2\" in '{point} '*'{file}') {script};; esac"
        ));
        let mut command = self.project(args);
        let output = command.env("RAMPE_TEST_HOOK", hook).arg("--json").output();
        output.unwrap()
    }

    /// Kills a command at one point.
    #[track_caller]
    fn kill_when(&self, point: &str, file: &str, args: &[&str]) {
        let killed = self.at_point(point, file, "kill -9 $PPID", args);
        assert_eq!(killed.status.code(), None, "{point} {file}");
    }

    /// Where Rampe has files for a moment.
    fn stage(&self, branch: &str) -> PathBuf {
        self.path(&format!("home/Rampe/game/.{branch}.rampe"))
    }

    /// Where it puts files of the person's that can't stay in the worktree.
    fn kept(&self, branch: &str) -> String {
        format!("home/Rampe/game/{branch} (kept)")
    }
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn closing_that_was_interrupted_goes_on() {
    let close = ["close", "game", "look"];
    for point in ["closing", "away"] {
        let scene = Scene::new();
        let tree = scene.tree("look");
        scene.open("look", "true");
        for command in ["send", "open", "get", "close"] {
            scene.kill_when(point, "", &close);
            let trouble = scene.status("look")["trouble"].to_string();
            assert!(trouble.contains("closing it was interrupted"), "{trouble}");
            scene.json(0, &[command, "game", "look"]);
            assert_eq!(scene.path(&tree).exists(), command != "close");
            assert!(!scene.stage("look").exists());
            if command != "close" {
                let status = scene.status("look");
                assert_eq!(status["trouble"], Value::Null);
                assert_eq!(status["changed"], serde_json::json!([]));
                assert_eq!(status["side"], "rampe/look/1");
            }
        }
    }
    // Everything was looked at, so nobody needs it any more, whatever is asked next.
    let scene = Scene::new();
    let tree = scene.tree("look");
    for command in ["send", "open", "close", "get"] {
        scene.open("look", "true");
        scene.kill_when("closed", "", &close);
        let code = if matches!(command, "send" | "get") {
            3
        } else {
            0
        };
        scene.json(code, &[command, "game", "look"]);
        assert!(!scene.stage("look").exists());
        assert_eq!(scene.path(&tree).exists(), command == "open");
        if command == "open" {
            scene.json(0, &close);
        }
    }
    let left = fs::read_dir(scene.path("store/projects/game/repository/worktrees"));
    assert_eq!(left.map_or(0, Iterator::count), 0);
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn what_is_saved_while_a_worktree_goes_stays() {
    let close = ["close", "game", "look", "--yes"];
    // Until Rampe has looked a second time it all comes back.
    for (point, script, name) in [
        ("closing", "echo mine > \"$2/mine.txt\"", "look/mine.txt"),
        ("closing", "echo mine >> \"$2/look.txt\"", "look/look.txt"),
        (
            "away",
            "echo mine >> \"$(dirname \"$2\")/.look.rampe/closing/look.txt\"",
            "look/look.txt",
        ),
    ] {
        let scene = Scene::new();
        scene.open("look", "echo x > a.cache");
        let refused = scene.at_point(point, "", script, &close);
        assert_eq!(refused.status.code(), Some(8));
        let text = scene.read(&format!("home/Rampe/game/{name}"));
        assert!(text.ends_with("mine\n"), "{text}");
        assert_eq!(scene.status("look")["changed"].as_array().unwrap().len(), 1);
        assert_eq!(
            scene.read(&format!("{}/a.cache", scene.tree("look"))),
            "x\n"
        );
    }
    // Right after the first look, whose last question to git is what it ignores.
    for change in [
        "echo mine >> look.txt",
        "echo mine > a; \"$REAL\" add a; \"$REAL\" commit -qm Mine",
    ] {
        let scene = Scene::new();
        scene.open("look", "true");
        scene.write("agent/look.txt", "theirs\n");
        scene.push("Theirs");
        scene.json(0, &["get", "game", "look"]);
        let tree = scene.path(&scene.tree("look"));
        let script = format!(
            "\"$REAL\" \"$@\"; case \"$*\" in *--ignored*) cd '{}'; {change};; esac; exit",
            tree.display()
        );
        let refused = scene.with_git("ls-files", &script, &close);
        let words = String::from_utf8_lossy(&refused.stderr).into_owned();
        assert_eq!(refused.status.code(), Some(8), "{words}");
        assert!(words.contains("has just changed something"), "{words}");
        assert!(tree.join("look.txt").exists());
    }
    // What appears in the old place after that is no part of it.
    let save = "mkdir -p \"$2\"; echo mine > \"$2/mine.txt\"";
    for point in ["away", "closed"] {
        let scene = Scene::new();
        scene.open("look", "true");
        let closed = scene.at_point(point, "", save, &close);
        assert_eq!(closed.status.code(), Some(0));
        let closed: Value = serde_json::from_slice(&closed.stdout).unwrap();
        assert_eq!(closed["saved_since"], serde_json::json!(["mine.txt"]));
        let mine = format!("{}/mine.txt", scene.tree("look"));
        assert_eq!(scene.read(&mine), "mine\n");
        // The next worktree gets another place.
        let opened = scene.open("look", "true");
        assert!(opened["dir"].as_str().unwrap().ends_with("look-2"));
    }
    // And if closing is interrupted then, both are there.
    let scene = Scene::new();
    scene.open("look", "true");
    scene.kill_when("away", "", &close);
    scene.write(&format!("{}/mine.txt", scene.tree("look")), "mine\n");
    let status = scene.open("look", "true");
    assert_eq!(status["changed"], serde_json::json!([]));
    assert_eq!(
        scene.files(&scene.kept("look")),
        [("look/mine.txt".to_owned(), "mine\n".to_owned())]
    );
    // Something that git ignores and nobody has agreed to, although they have to something else.
    scene.write(&format!("{}/a.cache", scene.tree("look")), "x\n");
    let hook = scene.hook("test $1 = closing && echo x > \"$2/b.cache\"");
    let output = scene.project(&["close", "game", "look"]);
    let mut output = output;
    let output = output.env("RAMPE_TEST_HOOK", hook).output().unwrap();
    assert_eq!(output.status.code(), Some(8));
    assert!(scene.path(&scene.tree("look")).exists());
}

#[test]
fn a_release_without_its_branch_says_nothing_about_opening_one() {
    let scene = Scene::new();
    answer(0, &["key"], &mut scene.rampe(&["key", "create"]));
    let with = manifest(&library("bin/lib"));
    let (without, _) = with.split_once("[checkout]").unwrap();
    scene.write("agent/with.toml", &with);
    scene.write("agent/without.toml", without);
    scene.commit("Two manifests");
    let record = |file: &str| {
        let release = answer(
            0,
            &["publish"],
            &mut scene.rampe(&["publish", "--no-branch", "--manifest", file]),
        );
        let id = release["release"].as_str().unwrap();
        let record = scene.read(&format!("store/releases/local/game/{id}/release.json"));
        let created = release["created"].as_str().unwrap();
        assert!(record.contains(created));
        record.replace(id, "ID").replace(created, "TIME")
    };
    let (with, without) = (record("with.toml"), record("without.toml"));
    assert_eq!(with, without);
    assert!(
        with.contains("\"format\":1") || with.contains("\"format\": 1"),
        "{with}"
    );
    assert!(!with.contains("checkout"));
}

impl Scene {
    fn index_lock(&self, branch: &str) -> PathBuf {
        let tree = self.tree(branch);
        let path = self.git(&tree, &["rev-parse", "--git-path", "index.lock"]);
        self.path(&tree).join(path)
    }

    /// Runs a command once with a git that does this when it is asked for `what`.
    fn with_git(&self, what: &str, script: &str, args: &[&str]) -> Output {
        let shim = format!("case \" $* \" in *' {what} '*) {script};; esac\nexec \"$REAL\" \"$@\"");
        let path = self.shim(&shim);
        let mut command = self.project(args);
        command.env("PATH", path).output().unwrap()
    }
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn what_is_new_after_an_interrupted_close_stays() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    let close = ["close", "game", "look"];
    scene.kill_when("closing", "", &close);
    // Everything is still there, and somebody goes on.
    scene.write(&format!("{tree}/precious.txt"), "mine\n");
    scene.git(&tree, &["add", "--all"]);
    scene.git(&tree, &["commit", "--quiet", "-m", "Precious"]);
    scene.write(&format!("{tree}/keep.cache"), "mine\n");
    scene.fails(8, &close, "never sent");
    let opened = scene.open("look", "true");
    assert_eq!(
        (&opened["unsent"], &opened["trouble"]),
        (&1.into(), &Value::Null)
    );
    assert_eq!(scene.git(&tree, &["log", "-1", "--format=%s"]), "Precious");
    assert_eq!(scene.read(&format!("{tree}/keep.cache")), "mine\n");
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn a_commit_after_an_interrupted_get_stays() {
    for switches in [false, true] {
        let scene = Scene::new();
        let tree = scene.tree("look");
        scene.open("look", "true");
        scene.write("agent/new.txt", "theirs\n");
        scene.push("Theirs");
        let get = ["get", "game", "look"];
        scene.kill_when("after", "new.txt", &get);
        // As git tells everybody to do.
        fs::remove_file(scene.index_lock("look")).unwrap();
        scene.write(&format!("{tree}/precious.txt"), "mine\n");
        scene.git(&tree, &["add", "--all"]);
        scene.git(&tree, &["commit", "--quiet", "-m", "Precious"]);
        let precious = scene.git(&tree, &["rev-parse", "HEAD"]);
        if switches {
            scene.git(&tree, &["switch", "--quiet", "-c", "experiment", "HEAD~1"]);
            scene.fails(8, &["send", "game", "look"], "it is on `experiment`");
            scene.fails(8, &["close", "game", "look"], "it is on `experiment`");
            scene.git(&tree, &["switch", "--quiet", "rampe/look/1"]);
        }
        assert_eq!(scene.git(&tree, &["rev-parse", "rampe/look/1"]), precious);
        let status = scene.status("look");
        assert_eq!((&status["own"], &status["unsent"]), (&1.into(), &1.into()));
        scene.json(0, &["send", "game", "look"]);
        assert_eq!(
            scene.git("game.git", &["rev-parse", "rampe/look/1"]),
            precious
        );
        assert_eq!(scene.status("look")["trouble"], Value::Null);
    }
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn git_that_is_used_while_files_are_missing_is_not_guessed_about() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    scene.write("agent/world.txt", "theirs\n");
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    let get = ["get", "game", "look"];
    scene.kill_when("traded", "look.txt", &get);
    scene.write(&format!("{tree}/mine.txt"), "mine\n");
    // While the files are half way, nobody commits them by mistake.
    let add = Command::new("git")
        .args(["add", "mine.txt"])
        .current_dir(scene.path(&tree))
        .output();
    assert!(!add.unwrap().status.success());
    fs::remove_file(scene.index_lock("look")).unwrap();
    scene.git(&tree, &["add", "mine.txt"]);
    scene.git(&tree, &["commit", "--quiet", "-m", "Mine"]);
    scene.fails(
        8,
        &["send", "game", "look"],
        "are: look.txt. Commit them with git",
    );
    scene.git(&tree, &["restore", "look.txt"]);
    assert_eq!(scene.json(0, &["send", "game", "look"])["done"], "sent");
    assert_eq!(scene.json(0, &get)["done"], "merged");
    assert_eq!(scene.read(&format!("{tree}/world.txt")), "theirs\n");
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn an_edit_during_an_interruption_undoes_nothing() {
    // At whatever point Rampe is killed, somebody then edits a file that the branch has changed.
    for kind in ["before", "after"] {
        for step in 1.. {
            let scene = Scene::new();
            let tree = scene.tree("look");
            scene.open("look", "true");
            scene.write(
                "agent/world.txt",
                "one\ntwo\nTHREE\nfour\nfive\nsix\nseven\n",
            );
            scene.write("agent/look.txt", "theirs\n");
            scene.push("Theirs");
            if !scene.kill_at(step, kind, &["get", "game", "look"]) {
                assert!(step > 1);
                break;
            }
            let world = format!("{tree}/world.txt");
            scene.write(&world, &(scene.read(&world) + "mine\n"));
            for command in ["get", "send", "get", "send"] {
                let code = scene.project(&[command, "game", "look"]).output().unwrap();
                let code = code.status.code().unwrap();
                assert!(
                    [0, 8].contains(&code),
                    "{kind} {step}: {command} ends with {code}"
                );
                assert!(
                    scene.read(&world).ends_with("seven\nmine\n"),
                    "{kind} {step}"
                );
            }
            for (side, _) in scene.remote().iter().filter(|(n, _)| n.contains("rampe/")) {
                let base = scene.git("game.git", &["merge-base", side, "look"]);
                let changes = scene.git("game.git", &["diff", "--numstat", &base, side]);
                assert_eq!(changes, "1\t0\tworld.txt", "{kind} {step}");
            }
        }
    }
}

/// An editor can save at any moment, also while a file is being replaced.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn what_is_saved_while_files_change_is_merged_or_kept() {
    let new = "one\ntwo\nTHREE\nfour\nfive\nsix\nseven\n";
    let old = new.to_lowercase();
    let stage = "\"$(dirname \"$2\")/../.look.rampe\"";
    for (point, script) in [
        ("before", "echo mine >> \"$2\"".to_owned()),
        ("traded", "echo mine >> \"$2\"".to_owned()),
        ("after", "echo mine >> \"$2\"".to_owned()),
        // As many editors do it: another file gets the name. This one has the old version.
        (
            "before",
            "cp ../old \"$2.new\"; mv \"$2.new\" \"$2\"".to_owned(),
        ),
        // One that still has the old file open and goes on writing into it.
        ("traded", format!("echo mine >> {stage}/new/world.txt")),
        (
            "after",
            format!("for f in {stage}/old/*; do echo mine >> \"$f\"; done"),
        ),
    ] {
        let scene = Scene::new();
        let tree = scene.tree("look");
        scene.open("look", "true");
        scene.write("agent/world.txt", new);
        scene.push("Theirs");
        scene.write("old", &format!("{old}mine\n"));
        // Only the first time, or it would never end.
        let once = format!("test -e once || {{ : > once; {script}; }}");
        let got = scene.at_point(point, "world.txt", &once, &["get", "game", "look"]);
        let words = String::from_utf8_lossy(&got.stderr).into_owned();
        assert_eq!(got.status.code(), Some(0), "{point} {script}: {words}");
        let world = scene.read(&format!("{tree}/world.txt"));
        assert_eq!(world, format!("{new}mine\n"), "{point} {script}");
        assert_eq!(scene.status("look")["kept"], serde_json::json!([]));
        let changed = scene.git(&tree, &["status", "--porcelain"]);
        assert_eq!(changed.trim(), "M world.txt", "{point} {script}");
        fs::remove_file(scene.path("agent/once")).unwrap();
    }
    // One program still writes into the old file, and an editor saves another one in its place.
    let scene = Scene::new();
    let tree = scene.tree("look");
    let world = format!("{tree}/world.txt");
    scene.open("look", "true");
    scene.write("agent/world.txt", new);
    scene.push("Theirs");
    let late = format!("echo late >> {stage}/new/world.txt; kill -9 $PPID");
    let get = ["get", "game", "look"];
    assert_eq!(
        scene
            .at_point("traded", "world.txt", &late, &get)
            .status
            .code(),
        None
    );
    scene.write(&world, &format!("mine\n{old}"));
    scene.json(0, &get);
    assert_eq!(scene.read(&world), format!("mine\n{new}late\n"));

    // The same line, so nobody can merge that.
    for point in ["before", "traded", "after"] {
        let scene = Scene::new();
        let tree = scene.tree("look");
        scene.open("look", "true");
        scene.write("agent/look.txt", "theirs\n");
        scene.push("Theirs");
        let file = match point {
            "before" => "\"$2\"".to_owned(),
            "traded" => format!("{stage}/new/look.txt"),
            _ => format!("\"$(echo {stage}/old/*)\""),
        };
        let once = format!("test -e once || {{ : > once; echo mine > {file}; }}");
        let got = scene.at_point(point, "look.txt", &once, &["get", "game", "look"]);
        assert_eq!(got.status.code(), Some(0));
        let got: Value = serde_json::from_slice(&got.stdout).unwrap();
        assert_eq!(got["kept"].as_array().unwrap().len(), 1, "{point}");
        assert_eq!(
            scene.read(&format!("{}/look.txt", scene.kept("look"))),
            "mine\n"
        );
        assert_eq!(scene.read(&format!("{tree}/look.txt")), "theirs\n");
        assert_eq!(got["changed"], serde_json::json!([]));
    }
    // It doesn't matter whether git would take the lines of one side.
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.write("agent/.gitattributes", "world.txt -merge\n");
    scene.push("Not to be merged");
    scene.open("look", "true");
    scene.write("agent/world.txt", new);
    scene.push("Theirs");
    let save = "test -e once || { : > once; echo mine >> \"$2\"; }";
    scene.at_point("before", "world.txt", save, &["get", "game", "look"]);
    assert_eq!(scene.read(&format!("{tree}/world.txt")), new);
    assert_eq!(
        scene.read(&format!("{}/world.txt", scene.kept("look"))),
        format!("{old}mine\n")
    );
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn work_after_an_interruption_is_merged_and_what_came_is_named() {
    let new = "one\ntwo\nTHREE\nfour\nfive\nsix\nseven\n";
    for command in ["get", "send", "open"] {
        let scene = Scene::new();
        let tree = scene.tree("look");
        scene.open("look", "true");
        scene.write("agent/world.txt", new);
        scene.write("agent/look.txt", "theirs\n");
        scene.push("Theirs");
        scene.kill_when("traded", "look.txt", &["get", "game", "look"]);
        let world = format!("{tree}/world.txt");
        scene.write(&world, &(scene.read(&world) + "mine\n"));
        let done = scene.json(0, &[command, "game", "look"]);
        assert_eq!(scene.read(&world), format!("{new}mine\n"));
        match command {
            "get" => assert_eq!(done["done"], "moved"),
            _ => assert!(
                done["remarks"][0]
                    .as_str()
                    .unwrap()
                    .contains("2 files are here now"),
                "{done:#}"
            ),
        }
    }
}

/// Somebody uses git while the files are half way. What they commit then would undo the other half.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn a_commit_that_undoes_something_is_not_sent() {
    let new = "one\ntwo\nTHREE\nfour\nfive\nsix\nseven\n";
    let commit = |scene: &Scene, tree: &str| {
        scene.git(tree, &["add", "--all"]);
        scene.git(tree, &["commit", "--quiet", "-m", "By hand"]);
    };
    // A new worktree that isn't all there: the commit would remove the others.
    let scene = Scene::new();
    scene.kill_when("before", "world.txt", &["open", "game", "look"]);
    let tree = scene.tree("look");
    fs::remove_file(scene.index_lock("look")).unwrap();
    commit(&scene, &tree);
    let before = scene.remote();
    let error = scene.fails(
        8,
        &["send", "game", "look"],
        "old ones would undo newer ones: world.txt",
    );
    assert_eq!(scene.remote(), before);
    let (_, way) = error.split_once("`git restore --source=").unwrap();
    let source = format!("--source={}", way.split_once(' ').unwrap().0);
    scene.git(&tree, &["restore", &source, "--", "world.txt"]);
    assert_eq!(scene.json(0, &["send", "game", "look"])["done"], "sent");
    let changes = scene.git("game.git", &["diff", "--stat", "look", "rampe/look/1"]);
    assert_eq!(changes, "");

    // Somebody goes to the new commit by hand, with half of the files.
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    scene.write("agent/world.txt", new);
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    scene.kill_when("traded", "look.txt", &["get", "game", "look"]);
    fs::remove_file(scene.index_lock("look")).unwrap();
    scene.git(&tree, &["reset", "--quiet", "origin/look"]);
    scene.write(&format!("{tree}/mine.txt"), "mine\n");
    commit(&scene, &tree);
    scene.fails(8, &["send", "game", "look"], "newer ones: world.txt");
    scene.git(
        &tree,
        &["restore", "--source=origin/look", "--", "world.txt"],
    );
    scene.json(0, &["send", "game", "look"]);
    let changes = scene.git("game.git", &["diff", "--name-only", "look", "rampe/look/1"]);
    assert_eq!(changes, "mine.txt");

    // The branch itself can go back to what it had, and then nothing is undone.
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    let old = scene.read("agent/world.txt");
    scene.write("agent/world.txt", new);
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    scene.kill_when("traded", "look.txt", &["get", "game", "look"]);
    fs::remove_file(scene.index_lock("look")).unwrap();
    commit(&scene, &tree);
    scene.write("agent/world.txt", &old);
    scene.push("As it was");
    scene.json(0, &["get", "game", "look"]);
    scene.json(0, &["send", "game", "look"]);

    // Starting again takes back what the person had, and they commit that on top of theirs.
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > a.txt; echo mine > look.txt");
    scene.json(0, &["send", "game", "look"]);
    scene.kill_when("before", "look.txt", &["again", "game", "look"]);
    fs::remove_file(scene.index_lock("look")).unwrap();
    commit(&scene, &tree);
    scene.fails(8, &["send", "game", "look"], "newer ones: a.txt");

    // The newer commit doesn't have a file any more, so there is nothing to restore it from.
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "rm look.txt world.txt");
    scene.json(0, &["send", "game", "look"]);
    scene.kill_when("before", "world.txt", &["again", "game", "look"]);
    fs::remove_file(scene.index_lock("look")).unwrap();
    commit(&scene, &tree);
    let words = "doesn't have any more: look.txt. Delete them";
    scene.fails(8, &["send", "game", "look"], words);
    fs::remove_file(scene.path(&format!("{tree}/look.txt"))).unwrap();
    scene.json(0, &["send", "game", "look"]);

    // What the person had is as good as gone from there, and then new commits come on top. After
    // that it would be a change like any other.
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > a.txt; echo mine > look.txt");
    scene.json(0, &["send", "game", "look"]);
    scene.write("agent/world.txt", new);
    scene.push("Theirs");
    scene.kill_when("before", "look.txt", &["again", "game", "look"]);
    fs::remove_file(scene.index_lock("look")).unwrap();
    commit(&scene, &tree);
    let error = scene.fails(8, &["get", "game", "look"], "newer ones: a.txt");
    assert!(error.contains("nothing was changed"), "{error}");
    // Somebody who merges them with git hears of it when they send.
    let merge = ["merge", "--quiet", "--no-edit", "origin/look"];
    scene.git(&tree, &merge);
    let error = scene.fails(8, &["send", "game", "look"], "newer ones: a.txt");
    let (_, way) = error.split_once("`git restore --source=").unwrap();
    let source = format!("--source={}", way.split_once(' ').unwrap().0);
    scene.git(&tree, &["restore", &source, "--", "a.txt"]);
    scene.json(0, &["send", "game", "look"]);
    scene.json(0, &["get", "game", "look"]);
    assert_eq!(scene.read(&format!("{tree}/a.txt")), "mine\n");
    assert_eq!(scene.read(&format!("{tree}/world.txt")), new);
}

/// All new files are there, and then somebody goes to another branch with git and comes back.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn going_back_to_the_old_files_undoes_nothing() {
    for point in ["changed", "after"] {
        let scene = Scene::new();
        let tree = scene.tree("look");
        scene.open("look", "echo mine > mine.txt");
        scene.json(0, &["send", "game", "look"]);
        scene.write("agent/look.txt", "theirs\n");
        scene.write("agent/new.txt", "theirs\n");
        scene.push("Theirs");
        scene.kill_when(point, "", &["again", "game", "look"]);
        fs::remove_file(scene.index_lock("look")).unwrap();
        scene.git(&tree, &["switch", "--quiet", "-c", "own"]);
        scene.write(&format!("{tree}/look.txt"), "both\n");
        scene.git(&tree, &["add", "--all"]);
        scene.git(&tree, &["commit", "--quiet", "-m", "Mine"]);
        scene.git(&tree, &["switch", "--quiet", "rampe/look/1"]);
        assert_eq!(scene.read(&format!("{tree}/look.txt")), "warm\n");
        scene.json(0, &["get", "game", "look"]);
        let status = scene.status("look");
        assert_eq!(status["changed"], serde_json::json!([]), "{point}");
        assert_eq!(
            scene.json(0, &["send", "game", "look"])["done"],
            "unchanged"
        );
        assert_eq!(scene.read(&format!("{tree}/look.txt")), "theirs\n");
        assert_eq!(scene.git(&tree, &["show", "own:look.txt"]), "both");
    }
}

/// Nobody but the person knows whether a file without the last changes of the branch is meant so.
#[test]
fn a_change_to_what_has_just_come_needs_no_remark() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    let send = ["send", "game", "look"];
    scene.open("look", "true");
    scene.write("agent/look.txt", "warm 7\n");
    scene.push("Theirs");
    scene.json(0, &["get", "game", "look"]);
    for text in ["warm 8\n", "warm\n"] {
        scene.write(&format!("{tree}/look.txt"), text);
        let sent = scene.json(0, &send);
        assert_eq!(sent["remarks"], serde_json::json!([]));
        assert_eq!(sent["pushed"], true);
    }
}

#[test]
fn files_that_git_could_not_write_change_nothing() {
    // On a full disk git leaves files cut off or empty, says so, and ends with 0.
    let full = "\"$REAL\" \"$@\"; echo 'error: No space left on device' >&2; \
                for one; do case $one in --work-tree=*) cd \"${one#*=}\";; esac; done; \
                test -e world.txt && printf 'a long' > world.txt; exit 0";
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    scene.write("agent/look.txt", "theirs\n");
    scene.write("agent/world.txt", "a long text of theirs\n");
    scene.push("Theirs");
    let files = scene.files(&tree);
    let get = ["get", "game", "look"];
    let failed = scene.with_git("read-tree", full, &get);
    let words = String::from_utf8_lossy(&failed.stderr).into_owned();
    assert_eq!(failed.status.code(), Some(1), "{words}");
    assert!(words.contains("nothing was changed: world.txt"), "{words}");
    assert_eq!(scene.files(&tree), files);
    assert_eq!(scene.status("look")["trouble"], Value::Null);
    assert!(!scene.stage("look").exists());
    assert_eq!(
        scene.json(0, &["send", "game", "look"])["done"],
        "unchanged"
    );
    assert_eq!(scene.json(0, &get)["done"], "moved");

    // The same for a new worktree.
    let open = ["open", "game", "main"];
    let failed = scene.with_git("read-tree", full, &open);
    assert_eq!(failed.status.code(), Some(1));
    assert_eq!(scene.open("main", "true")["changed"], serde_json::json!([]));
}

/// Git can go on by itself when Rampe is killed, so it writes no file of the person's.
#[test]
fn a_git_that_goes_on_alone_changes_nothing() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    let get = ["get", "game", "look"];
    let slow = "kill -9 $PPID; sleep 0.3; exec \"$REAL\" \"$@\"";
    assert_eq!(scene.with_git("read-tree", slow, &get).status.code(), None);
    scene.write(&format!("{tree}/look.txt"), "mine\n");
    std::thread::sleep(std::time::Duration::from_millis(600));
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "mine\n");
    assert_eq!(scene.json(0, &["send", "game", "look"])["files"], 1);
    assert_eq!(scene.json(8, &get)["done"], "conflict");
}

/// Git tidies up in the background, and one version of it loses commits by that. And by itself it
/// doesn't wait until something is on the disk.
#[test]
fn every_clone_is_set_up_so_that_nothing_is_lost() {
    let scene = Scene::new();
    let clone = "store/projects/game/repository";
    let settings = [
        ("maintenance.auto", "false"),
        ("gc.auto", "0"),
        ("core.fsync", "all"),
        ("core.fsyncMethod", "batch"),
        ("fetch.unpackLimit", "1"),
    ];
    let check = || {
        for (name, value) in settings {
            assert_eq!(scene.git(clone, &["config", name]), value);
        }
    };
    check();
    // A clone that an earlier Rampe has made.
    scene.open("look", "echo mine > mine.txt");
    for (args, code) in [
        (&["send", "game", "look"][..], 0),
        (&["get", "game", "look"], 0),
        (&["branches", "game"], 0),
        (&["open", "game", "look"], 0),
        (&["close", "game", "look"], 0),
    ] {
        for (name, _) in settings {
            scene.git(clone, &["config", "--unset", name]);
        }
        scene.json(code, args);
        check();
    }
}

#[test]
fn line_ends_that_git_would_change_stop_nothing() {
    let scene = Scene::new();
    scene.open("look", "true");
    // Somebody has committed a file that its own attributes would change.
    scene.write("agent/dos.txt", "one\r\ntwo\r\n");
    scene.commit("With the wrong line ends");
    scene.write("agent/.gitattributes", "*.txt text eol=lf\n");
    scene.git("agent", &["add", ".gitattributes"]);
    scene.git("agent", &["commit", "--quiet", "-m", "Attributes"]);
    scene.git("agent", &["push", "--quiet", "origin", "look"]);
    assert_eq!(scene.json(0, &["get", "game", "look"])["done"], "moved");
    assert_eq!(scene.status("look")["trouble"], Value::Null);
    scene.git("agent", &["push", "--quiet", "origin", "look:dos"]);
    scene.open("dos", "true");
}

#[test]
fn a_repository_that_git_ignores_is_not_removed() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open(
        "look",
        "mkdir -p out/deep; for i in $(seq 60); do echo > $i.cache; done",
    );
    let addon = format!("{tree}/out/deep/addon");
    scene.git(&tree, &["init", "--quiet", "out/deep/addon"]);
    scene.git(
        &addon,
        &["commit", "--quiet", "--allow-empty", "-m", "Precious"],
    );
    for command in [
        &["close", "game", "look", "--yes"][..],
        &["remove", "game", "--yes"],
    ] {
        scene.fails(8, command, "out/deep/addon. Move them somewhere else");
    }
    assert_eq!(scene.git(&addon, &["log", "--format=%s"]), "Precious");
    // And nobody is told to ignore one.
    scene.git(&tree, &["init", "--quiet", "addon"]);
    let error = scene.fails(2, &["send", "game", "look"], "Move it somewhere else");
    assert!(!error.contains(".gitignore"), "{error}");
    fs::remove_dir_all(scene.path(&format!("{tree}/addon"))).unwrap();
    fs::rename(scene.path(&addon), scene.path("addon")).unwrap();
    // All that goes is named.
    let closed = scene.json(0, &["close", "game", "look", "--yes"]);
    assert_eq!(closed["ignored"].as_array().unwrap().len(), 60);
    assert_eq!(closed["was_there"], true);
}

/// Git says nothing of a repository whose files the outer one has as well.
#[test]
fn a_repository_in_a_directory_that_is_sent_is_not_removed() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "mkdir addon; echo mine > addon/code.txt");
    scene.json(0, &["send", "game", "look"]);
    let addon = format!("{tree}/addon");
    scene.git(&addon, &["init", "--quiet", "-b", "main"]);
    scene.git(&addon, &["add", "--all"]);
    let commit = ["commit", "--quiet", "-m", "Precious"];
    scene.git(&addon, &commit);
    assert_eq!(scene.git(&tree, &["status", "--porcelain"]), "");
    let commands = [
        &["close", "game", "look", "--yes"][..],
        &["remove", "game", "--yes"],
    ];
    let refused = || {
        for command in commands {
            scene.fails(8, command, "what only they have: addon. Move them");
        }
        assert_eq!(scene.git(&addon, &["log", "-1", "--format=%s"]), "Precious");
    };
    refused();
    // Once its own remote has everything, a person can say that it may go.
    scene.git(".", &["init", "--quiet", "--bare", "addon.git"]);
    let url = scene.path("addon.git");
    scene.git(&addon, &["remote", "add", "origin", url.to_str().unwrap()]);
    scene.git(&addon, &["push", "--quiet", "origin", "main"]);
    // Not while it has something else: a branch, a stash, a commit on no branch.
    scene.git(&addon, &["branch", "own"]);
    scene.git(&addon, &["switch", "--quiet", "own"]);
    scene.git(
        &addon,
        &["commit", "--quiet", "--allow-empty", "-m", "Precious"],
    );
    refused();
    scene.git(&addon, &["switch", "--quiet", "--detach"]);
    scene.git(&addon, &["branch", "-D", "own"]);
    refused();
    scene.git(&addon, &["switch", "--quiet", "main"]);
    scene.write(&format!("{addon}/code.txt"), "stashed\n");
    scene.git(&addon, &["stash", "push", "--quiet"]);
    refused();
    scene.git(&addon, &["stash", "drop", "--quiet"]);
    let close = ["close", "game", "look"];
    let own = "this is a repository of its own, whose commits are all at its own remote: addon (";
    let error = scene.fails(8, &close, own);
    assert!(!error.contains("ignores"), "{error}");
    scene.write(&format!("{tree}/a.cache"), "x");
    let error = scene.fails(8, &close, own);
    let ignored = "git ignores this, so it was never sent and is only here: a.cache (1 B)";
    assert!(error.contains(ignored), "{error}");
    scene.json(0, &["close", "game", "look", "--yes"]);
    assert!(!scene.path(&tree).exists());
}

#[test]
fn a_folder_without_its_git_says_what_is_only_there() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open(
        "look",
        "echo x > a.cache; echo mine > mine.txt; echo mine >> look.txt",
    );
    let dot = scene.path(&format!("{tree}/.git"));
    fs::remove_file(&dot).unwrap();
    for command in ["close", "open", "send"] {
        let error = scene.fails(5, &[command, "game", "look"], "is in no commit: ");
        for name in ["look.txt", "mine.txt", "a.cache"] {
            assert!(error.contains(name), "{error}");
        }
        assert!(!error.contains("world.txt"), "{error}");
        assert!(
            error.contains("remove the folder. `rampe project open game look`"),
            "{error}"
        );
    }
    fs::remove_file(scene.path(&format!("{tree}/mine.txt"))).unwrap();
    fs::remove_file(scene.path(&format!("{tree}/a.cache"))).unwrap();
    scene.write(&format!("{tree}/look.txt"), "warm\n");
    scene.fails(
        5,
        &["open", "game", "look"],
        "is as it was committed, so remove the folder",
    );
    fs::remove_dir_all(scene.path(&tree)).unwrap();
    assert_eq!(scene.open("look", "true")["changed"], serde_json::json!([]));
}

#[test]
fn a_change_that_git_overlooks_is_not_removed() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    for flag in ["skip-worktree", "assume-unchanged"] {
        let world = format!("{tree}/world.txt");
        let text = scene.read(&world);
        let on = format!("--{flag}");
        scene.git(&tree, &["update-index", &on, "world.txt", "look.txt"]);
        scene.write(&world, &(text + "mine\n"));
        assert_eq!(scene.git(&tree, &["status", "--porcelain"]), "");
        let error = scene.fails(
            8,
            &["close", "game", "look", "--yes"],
            "never sent: world.txt.",
        );
        assert!(error.contains("--no-skip-worktree"), "{error}");
        let off = format!("--no-{flag}");
        scene.git(&tree, &["update-index", &off, "world.txt"]);
        assert_eq!(scene.json(0, &["send", "game", "look"])["files"], 1);
    }
    scene.json(0, &["close", "game", "look"]);
}

#[test]
fn many_files_are_all_named_somewhere() {
    let scene = Scene::new();
    scene.open("look", "for i in $(seq 30); do echo > file-$i.txt; done");
    let error = scene.fails(8, &["close", "game", "look"], " and 20 more, ");
    let (_, rest) = error.split_once(" more, ").unwrap();
    let (list, _) = rest.split_once(" has them all").unwrap();
    assert_eq!(fs::read_to_string(list).unwrap().lines().count(), 30);
}

#[test]
fn another_file_of_the_same_release_takes_the_place_of_the_first() {
    let scene = Scene::new();
    let lib = format!("{}/bin/lib", scene.tree("look"));
    let build = scene.read("agent/build.sh");
    scene.write("agent/build.sh", &(build + "echo wrong > out/bin/debug\n"));
    let wrong = library("bin/lib").replace("from = \"bin/lib\"", "from = \"bin/debug\"");
    scene.write("agent/rampe.toml", &manifest(&wrong));
    scene.push("The library");
    scene.publish();
    scene.open("look", "true");
    assert_eq!(scene.read(&lib), "wrong\n");
    scene.write("agent/rampe.toml", &manifest(&library("bin/lib")));
    scene.push("The right library");
    scene.json(0, &["get", "game", "look"]);
    // Of the release that is there, and also once there is a newer one.
    let opened = scene.open("look", "true");
    assert_eq!(opened["files"]["bin/lib"]["from"], "bin/lib");
    assert_eq!(scene.read(&lib), "engine one\n");
}

/// Whether the disk of the tests can't tell upper from lower case, as that of most Macs.
fn folds(scene: &Scene) -> bool {
    scene.path("AGENT").exists()
}

/// Shows something only on a disk of that kind. Linux has them too: a tmpfs with `casefold`, and
/// `TMPDIR` in a directory with `chattr +F`.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn a_name_in_another_case_is_the_same_file_on_some_disks() {
    let scene = Scene::new();
    if !folds(&scene) {
        eprintln!("this disk can tell upper from lower case, so nothing was tested");
        return;
    }
    let tree = scene.tree("look");
    let names = |dir: &str| -> Vec<String> {
        let files = scene.files(dir).into_iter().map(|(name, _)| name);
        files
            .filter(|name| name.eq_ignore_ascii_case("zed.txt"))
            .collect()
    };
    scene.write("agent/Zed.txt", "zed\n");
    scene.push("Zed");
    scene.open("look", "true");
    for (kind, from, to) in [
        ("before", "Zed.txt", "zed.txt"),
        ("after", "zed.txt", "ZED.txt"),
    ] {
        scene.git("agent", &["mv", from, to]);
        scene.push("Another case");
        let get = ["get", "game", "look"];
        scene.kill_when(kind, to, &get);
        scene.json(0, &get);
        assert_eq!(names(&tree), [to]);
        assert_eq!(scene.status("look")["changed"], serde_json::json!([]));
    }
    // The files are half there, and this one still has its old name.
    scene.git("agent", &["mv", "ZED.txt", "Zed.txt"]);
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Another case and more");
    let get = ["get", "game", "look"];
    scene.kill_when("traded", "look.txt", &get);
    scene.json(0, &get);
    assert_eq!(names(&tree), ["Zed.txt"]);
    assert_eq!(scene.status("look")["changed"], serde_json::json!([]));

    // A person renames one, and changes it too.
    let path = |name: &str| scene.path(&format!("{tree}/{name}"));
    fs::rename(path("look.txt"), path("between")).unwrap();
    fs::rename(path("between"), path("Look.txt")).unwrap();
    fs::write(path("Look.txt"), "mine\n").unwrap();
    assert_eq!(scene.status("look")["changed"].as_array().unwrap().len(), 2);
    scene.fails(8, &["close", "game", "look"], "Look.txt");
    scene.json(0, &["send", "game", "look"]);
    let sent = scene.git("game.git", &["ls-tree", "--name-only", "rampe/look/1"]);
    assert!(sent.lines().any(|name| name == "Look.txt"), "{sent}");
    assert!(!sent.lines().any(|name| name == "look.txt"), "{sent}");
    assert_eq!(scene.status("look")["changed"], serde_json::json!([]));
}

#[test]
fn submodules_have_a_way_out() {
    let scene = Scene::new();
    scene.git(".", &["init", "--quiet", "-b", "main", "module"]);
    scene.git(
        "module",
        &["commit", "--quiet", "--allow-empty", "-m", "Module"],
    );
    let module = scene.path("module");
    let allow = ["-c", "protocol.file.allow=always", "submodule", "--quiet"];
    let add = ["add", module.to_str().unwrap(), "addons/module"];
    scene.git("agent", &["switch", "--quiet", "-c", "zoo"]);
    scene.git("agent", &[&allow[..], &add].concat());
    scene.push("A submodule");
    scene.open("look", "true");
    // Nobody has to care about one that is empty.
    scene.open("zoo", "true");
    scene.json(0, &["close", "game", "zoo"]);
    scene.open("zoo", "true");
    let tree = scene.tree("zoo");
    scene.git(&tree, &[&allow[..], &["update", "--init"]].concat());
    // What somebody changes in it goes to another remote.
    let inner = format!("{tree}/addons/module");
    scene.write(&format!("{inner}/mine.txt"), "mine\n");
    for command in ["send", "again", "close"] {
        let error = scene.fails(8, &[command, "game", "zoo"], "Rampe doesn't send those");
        assert!(error.contains("addons/module"), "{error}");
    }
    fs::remove_file(scene.path(&format!("{inner}/mine.txt"))).unwrap();
    let words = "remove the folder";
    let error = scene.fails(8, &["close", "game", "zoo"], words);
    assert!(error.contains("addons/module"), "{error}");
    // All of them are looked at before the first one goes.
    scene.fails(8, &["remove", "game"], words);
    assert_eq!(scene.status("look")["trouble"], Value::Null);
    fs::remove_dir_all(scene.path(&tree)).unwrap();
    assert_eq!(scene.json(0, &["close", "game", "zoo"])["was_there"], false);
    scene.json(0, &["remove", "game"]);
}

/// Git takes a repository inside for a submodule of which it knows only the commit.
#[test]
fn a_repository_that_somebody_has_committed_is_not_sent() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    let inner = format!("{tree}/inner");
    scene.git(".", &["init", "--quiet", &inner]);
    let empty = ["commit", "--quiet", "--allow-empty", "-m", "Inner"];
    scene.git(&inner, &empty);
    scene.git(&tree, &["add", "--all"]);
    scene.git(&tree, &["commit", "--quiet", "-m", "By hand"]);
    let before = scene.remote();
    scene.fails(8, &["send", "game", "look"], "only the names: inner. Move");
    assert_eq!(scene.remote(), before);
    fs::rename(scene.path(&inner), scene.path("aside")).unwrap();
    scene.git(&tree, &["rm", "--quiet", "--cached", "inner"]);
    scene.git(&tree, &["commit", "--quiet", "-m", "Without it"]);
    scene.json(0, &["send", "game", "look"]);
    let names = ["ls-tree", "--name-only", "rampe/look/1"];
    assert!(!scene.git("game.git", &names).contains("inner"));

    // A submodule of the person's own says where it comes from.
    let from = scene.path("aside");
    let add = [
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "--quiet",
        "add",
    ];
    let add = [&add[..], &[from.to_str().unwrap(), "real module"]].concat();
    scene.git(&tree, &add);
    scene.json(0, &["send", "game", "look"]);
}

/// Ctrl-C comes too late once the files have begun to change.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn whoever_stops_too_late_hears_what_was_done() {
    let scene = Scene::new();
    scene.open("look", "true");
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    let stop = "kill -INT $PPID; sleep 0.2";
    let get = ["get", "game", "look"];
    let output = scene.at_point("traded", "look.txt", stop, &get);
    let said: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{said}");
    assert_eq!((&said["done"], &said["new"]), (&"moved".into(), &0.into()));
    assert_eq!(said["trouble"], Value::Null);
    let look = format!("{}/look.txt", scene.tree("look"));
    assert_eq!(scene.read(&look), "theirs\n");
    scene.write(&look, "mine\n");
    scene.json(0, &["send", "game", "look"]);
    let again = ["again", "game", "look"];
    let output = scene.at_point("traded", "look.txt", stop, &again);
    let said: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{said}");
    assert_eq!(said["done"], "started");
    // In time, nothing has changed.
    scene.write("agent/look.txt", "newer\n");
    scene.push("Theirs");
    let output = scene.at_point("locked", "", stop, &get);
    let said = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(said.contains("stopped before it was done"), "{said}");
    assert_eq!(scene.read(&look), "theirs\n");
    assert_eq!(scene.json(0, &get)["done"], "moved");
}

/// A computer that goes off can leave empty files where git has written something.
#[test]
fn a_clone_that_git_cant_read_has_a_way_out() {
    let clone = "store/projects/game/repository";
    let object = |scene: &Scene, what: &str| {
        let hash = scene.git(clone, &["rev-parse", what]);
        format!("{clone}/objects/{}/{}", &hash[..2], &hash[2..])
    };
    let head = "refs/heads/rampe/look/1".to_owned();
    for damaged in ["commit", "tree", "ref", "index"] {
        let scene = Scene::new();
        let tree = scene.tree("look");
        scene.open("look", "echo mine > mine.txt");
        scene.json(0, &["send", "game", "look"]);
        scene.write(&format!("{tree}/look.txt"), "more of mine\n");
        let file = match damaged {
            "commit" => object(&scene, &head),
            "tree" => object(&scene, &format!("{head}^{{tree}}")),
            "ref" => format!("{clone}/{head}"),
            _ => format!("{clone}/worktrees/look/index"),
        };
        fs::remove_file(scene.path(&file)).unwrap();
        scene.write(&file, "");
        let mut said = String::new();
        for command in [
            &["status", "game", "look", "--offline"][..],
            &["send", "game", "look"],
            &["get", "game", "look"],
            &["close", "game", "look", "--yes"],
            &["remove", "game", "--yes"],
            &["open", "game", "look"],
        ] {
            said = scene.fails(1, command, "Your files are all there");
            assert!(
                said.contains("git could not"),
                "{damaged} {command:?}: {said}"
            );
        }
        assert_eq!(scene.read(&format!("{tree}/look.txt")), "more of mine\n");

        // What it says works.
        let home = scene.path("store/projects/game");
        // The temporary directory of a Mac is behind a link, and Rampe says where that leads.
        let real = fs::canonicalize(&home).unwrap();
        assert!(said.contains(&format!("give {} another name", real.display())));
        fs::rename(&home, scene.path("store/projects/game-before")).unwrap();
        let add = said
            .lines()
            .find_map(|l| l.strip_prefix("  rampe project "));
        let add: Vec<_> = add.unwrap().split(' ').chain(["--yes"]).collect();
        scene.json(0, &add);
        let opened = scene.open("look", "true");
        let new = scene.tree("look-2");
        let real = fs::canonicalize(scene.path(&new)).unwrap();
        assert_eq!(opened["dir"], real.to_str().unwrap());
        let mine = scene.read(&format!("{tree}/look.txt"));
        scene.write(&format!("{new}/look.txt"), &mine);
        let sent = scene.json(0, &["send", "game", "look"]);
        assert_eq!(sent["side"], "rampe/look/2");
    }

    // One that has another name and another place for its folders.
    let scene = Scene::new();
    let url = scene.path("game.git");
    let dir = scene.path("my work");
    let add = ["add", url.to_str().unwrap(), "--yes", "--name", "other"];
    scene.json(0, &[&add[..], &["--dir", dir.to_str().unwrap()]].concat());
    let open = ["open", "other", "look"];
    answer(0, &open, &mut scene.project(&open));
    scene.write("store/projects/other/repository/worktrees/look/index", "");
    let said = scene.fails(1, &["send", "other", "look"], "Your files are all there");
    let more = format!("--name other --dir \"{}\"\n", dir.display());
    assert!(said.contains(&more), "{said}");

    // The remote is the one that is broken.
    scene.open("look", "echo mine > mine.txt");
    let hash = scene.git("game.git", &["rev-parse", "main"]);
    let file = format!("game.git/objects/{}/{}", &hash[..2], &hash[2..]);
    fs::remove_file(scene.path(&file)).unwrap();
    scene.write(&file, "");
    scene.write("agent/look.txt", "theirs\n");
    let output = scene.project(&["get", "game", "look", "--json"]).output();
    let said = String::from_utf8(output.unwrap().stdout).unwrap();
    assert!(!said.contains("Your files are all there"), "{said}");
}

#[test]
fn a_lock_that_is_in_the_way_is_named() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > mine.txt");
    let lock = scene.index_lock("look");
    fs::write(&lock, "").unwrap();
    let words = format!("{} is in the way", lock.display());
    let error = scene.fails(1, &["send", "game", "look"], &words);
    assert!(error.contains("delete that file"), "{error}");
    // Somebody's git can still be at work, so it stays.
    assert!(lock.exists());
    fs::remove_file(&lock).unwrap();
    scene.json(0, &["send", "game", "look"]);
    let lock = scene.path("store/projects/game/repository/refs/remotes/origin/look.lock");
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    fs::write(&lock, "").unwrap();
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    scene.fails(9, &["get", "game", "look"], "look.lock is in the way");
    fs::remove_file(&lock).unwrap();
    assert_eq!(scene.json(0, &["get", "game", "look"])["done"], "merged");
    assert_eq!(scene.read(&format!("{tree}/mine.txt")), "mine\n");
}

/// Git's exit status is about the address that it pushed to, and agents look at the other one.
#[test]
fn changes_that_went_somewhere_else_were_not_sent() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > mine.txt");
    scene.git(".", &["init", "--quiet", "--bare", "elsewhere.git"]);
    let elsewhere = scene.path("elsewhere.git");
    let elsewhere = elsewhere.to_str().unwrap();
    scene.git(&tree, &["config", "remote.origin.pushurl", elsewhere]);
    let args = ["send", "game", "look"];
    scene.fails(9, &args, "another address for pushing");
    assert_eq!(scene.status("look")["unsent"], 1);
    scene.git(&tree, &["config", "--unset", "remote.origin.pushurl"]);
    scene.json(0, &args);
    assert_eq!(scene.status("look")["unsent"], 0);
}

#[test]
fn a_missing_login_says_what_to_do() {
    let scene = Scene::new();
    let args = ["add", "ssh://git@example.invalid/x", "--yes"];
    for (said, words) in [
        ("Host key verification failed.", "doesn't know the server"),
        (
            "git@example.invalid: Permission denied (publickey).",
            "has no login",
        ),
    ] {
        let script = format!("#!/bin/sh\necho '{said}' >&2; exit 255\n");
        scene.write("bin/ssh", &script);
        let ssh = scene.path("bin/ssh");
        fs::set_permissions(ssh, fs::Permissions::from_mode(0o755)).unwrap();
        let mut dirs = vec![scene.path("bin")];
        dirs.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        let path = std::env::join_paths(dirs).unwrap();
        let answer = answer(9, &args, scene.project(&args).env("PATH", path));
        let message = answer["error"]["message"].as_str().unwrap();
        let (ours, gits) = message.split_once("git could not").unwrap();
        assert!(ours.contains(words), "{message}");
        assert!(
            ours.contains("git ls-remote ssh://git@example.invalid/x"),
            "{message}"
        );
        assert!(gits.contains(said), "{message}");
    }
}

#[test]
fn words_that_go_nowhere_are_said_to() {
    let scene = Scene::new();
    let words = ["send", "game", "look", "-m", "Important"];
    scene.open("look", "true");
    let sent = scene.json(0, &words);
    assert_eq!(
        (&sent["done"], &sent["message_unused"]),
        (&"unchanged".into(), &true.into())
    );
    // Somebody has committed it before.
    let tree = scene.tree("look");
    scene.git(&tree, &["commit", "--quiet", "--allow-empty", "-m", "x"]);
    let sent = scene.project(&words).output().unwrap();
    let text = String::from_utf8_lossy(&sent.stdout).into_owned();
    assert!(text.contains("your message was not used"), "{text}");
    scene.write(&format!("{tree}/mine.txt"), "mine\n");
    assert_eq!(scene.json(0, &words)["message_unused"], false);
}

#[test]
fn a_folder_with_another_name_is_not_taken_for_a_removed_one() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > mine.txt");
    let (here, renamed) = (scene.path(&tree), scene.path("home/Rampe/game/my look"));
    fs::rename(&here, &renamed).unwrap();
    for command in [
        &["close", "game", "look"][..],
        &["remove", "game"],
        &["open", "game", "look"],
    ] {
        let error = scene.fails(5, command, "has another name now");
        assert!(error.contains("my look"), "{error}");
    }
    let trouble = scene.status("look")["trouble"].to_string();
    assert!(trouble.contains("my look"), "{trouble}");
    fs::rename(&renamed, &here).unwrap();
    scene.json(0, &["send", "game", "look"]);
    // Somewhere else it can't be found, and closing says only what it knows.
    fs::rename(&here, scene.path("somewhere")).unwrap();
    let closed = scene.project(&["close", "game", "look"]).output().unwrap();
    let text = String::from_utf8_lossy(&closed.stdout).into_owned();
    assert!(
        text.contains("wasn't there") && !text.contains("removed"),
        "{text}"
    );
    assert_eq!(scene.read("somewhere/mine.txt"), "mine\n");
}

#[test]
fn a_new_folder_says_where_the_changes_before_are() {
    let scene = Scene::new();
    scene.open("look", "echo mine > mine.txt");
    scene.json(0, &["send", "game", "look"]);
    scene.json(0, &["close", "game", "look"]);
    let opened = scene.open("look", "true");
    let remark = opened["remarks"][0].as_str().unwrap();
    assert!(
        remark.contains("not in it") && remark.contains("rampe/look/1"),
        "{remark}"
    );
    scene.json(0, &["close", "game", "look"]);
    scene.git("agent", &["fetch", "--quiet"]);
    scene.git(
        "agent",
        &["merge", "--quiet", "--ff-only", "origin/rampe/look/1"],
    );
    scene.git("agent", &["push", "--quiet", "origin", "look"]);
    assert_eq!(scene.open("look", "true")["remarks"], serde_json::json!([]));
}

#[test]
fn a_project_that_cant_be_read_stops_no_other() {
    let scene = Scene::new();
    scene.open("look", "true");
    scene.write("store/projects/broken/project.toml", "url = 1");
    for command in ["list", "status"] {
        let all = scene.json(0, &[command]);
        assert_eq!(all["projects"].as_array().unwrap().len(), 1);
        assert_eq!(all["unreadable"][0]["project"], "broken");
    }
    scene.fails(2, &["status", "broken"], "project.toml");
}

/// The files of a message. If there are many, it says where all of them are.
fn all_names(said: &str) -> Vec<String> {
    let all = said.strip_suffix(" has them all");
    let all = all.map(|said| fs::read_to_string(said.rsplit(", ").next().unwrap()).unwrap());
    match all {
        Some(all) => all.lines().map(str::to_owned).collect(),
        None => said.split(", ").map(str::to_owned).collect(),
    }
}

/// A person, an agent and an editor who do whatever comes to their minds, and a Rampe that is
/// killed now and then. After each step everything that the person has saved must be somewhere, and
/// nothing that the agent has made may be undone.
struct Chance<'a> {
    scene: &'a Scene,
    seed: u64,
    state: u64,
    count: usize,
    kills: usize,
    /// Lines that the person has saved.
    mine: BTreeSet<String>,
    ignored: BTreeSet<String>,
}

impl Chance<'_> {
    fn below(&mut self, limit: usize) -> usize {
        // xorshift64*
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        (self.state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % limit
    }

    fn line(&mut self, who: &str) -> String {
        self.count += 1;
        format!("{who}-{}-", self.count)
    }

    /// Puts a line into one of the files of a directory, or into a new one.
    fn edit(&mut self, dir: &str, who: &str) -> Option<String> {
        if !self.scene.path(dir).is_dir() {
            return None;
        }
        let files = self.scene.files(dir).into_iter();
        let files: Vec<_> = files.filter(|(name, _)| name.ends_with(".txt")).collect();
        let line = self.line(who);
        let (name, text) = match self.below(4) {
            0 => (format!("{who}/{}.txt", self.count), String::new()),
            _ => files.get(self.below(files.len().max(1)))?.clone(),
        };
        let mut lines: Vec<&str> = text.lines().collect();
        lines.insert(self.below(lines.len() + 1), &line);
        let text = lines.join("\n") + "\n";
        // Some editors write into the file, and some give its name to another one.
        let path = format!("{dir}/{name}");
        if self.below(2) == 0 {
            self.scene.write(&path, &text);
        } else {
            let new = format!("{path}.new");
            self.scene.write(&new, &text);
            fs::rename(self.scene.path(&new), self.scene.path(&path)).unwrap();
        }
        Some(line)
    }

    fn agent(&mut self) {
        self.scene.git("agent", &["fetch", "--quiet"]);
        self.scene
            .git("agent", &["reset", "--quiet", "--hard", "origin/look"]);
        for _ in 0..3 {
            self.edit("agent", "theirs");
        }
        self.scene.push("Theirs");
    }

    /// Gives a command while something happens at one of its points.
    fn disturbed(&mut self, command: &[&str]) {
        let scene = self.scene;
        let line = self.line("mine");
        let kill = "kill -9 $PPID";
        let save = format!(
            "test -f \"$2\" && echo {line} >> \"$2\" && echo {line} >> '{}'",
            scene.path("saved").display()
        );
        // A program that still has a file open that was just taken out of the worktree.
        let late = format!(
            "for f in '{}'/old/* \"$(dirname \"$2\")/../.look.rampe/new/${{2##*/}}\"; do \
             if test $1 != before && test -f \"$f\"; then \
             echo {line} >> \"$f\"; echo {line} >> '{}'; break; fi; done; {kill}",
            scene.stage("look").display(),
            scene.path("saved").display()
        );
        let what = match self.below(5) {
            0 | 1 => kill.to_owned(),
            2 => save,
            3 => late,
            _ => format!("{{ {save}; }}; {kill}"),
        };
        let count = scene.path("count");
        let _ = fs::remove_file(&count);
        let count = count.display();
        let step = 1 + self.below(12);
        let hook = scene.hook(&format!(
            "n=$(($(cat '{count}' 2>/dev/null) + 1)); echo $n > '{count}'\n\
             if test $n = {step}; then {what}; fi"
        ));
        let args = [&[command[0], "game", "look"], &command[1..]].concat();
        let mut command = scene.project(&args);
        let output = command.env("RAMPE_TEST_HOOK", hook).output().unwrap();
        self.kills += usize::from(output.status.code().is_none());
        if fs::remove_file(scene.path("saved")).is_ok() {
            self.mine.insert(line);
        }
    }

    /// Does what Rampe says until the command works.
    fn settle(&mut self, command: &str) {
        self.settle_all(&[command]);
    }

    fn settle_all(&mut self, all: &[&str]) {
        let command = all[0];
        let tree = self.scene.tree("look");
        let mut said = String::new();
        for _ in 0..12 {
            let args = [&[command, "game", "look"], &all[1..]].concat();
            let output = self.scene.project(&args).arg("--json").output().unwrap();
            let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
            if output.status.success() {
                if command == "close" {
                    assert!(self.ignored.is_empty(), "nobody was asked");
                }
                return;
            }
            said = answer["error"]["message"].to_string();
            if command == "bring-back" && answer["done"] == "conflict" {
                self.settle("send-aside");
                return;
            } else if said.contains("nothing is set aside") {
                return;
            } else if said.contains("nothing was changed in") {
                // What an interrupted command had left was seen to first.
                return;
            } else if command == "close" && said.contains("set aside") {
                self.settle("send-aside");
            } else if answer["done"] == "conflict" || answer["done"] == "rewritten" {
                self.settle("again");
            } else if said.contains("Send them first") || said.contains("sends it") {
                self.settle("send");
            } else if said.contains("so nothing was started") {
                // Somebody has committed the folder before all of it was there.
                self.settle("send");
            } else if said.contains("is not open here") {
                self.settle("open");
            } else if said.contains("With --yes it goes too") {
                let ignored = std::mem::take(&mut self.ignored);
                assert!(ignored.iter().all(|name| said.contains(name)), "{said}");
                self.scene.json(0, &["close", "game", "look", "--yes"]);
                return;
            } else if let Some((names, way)) = said.split_once(". `git restore --source=") {
                let source = format!("--source={}", way.split_once(' ').unwrap().0);
                let (_, names) = names.split_once("would undo newer ones: ").unwrap();
                for name in all_names(names) {
                    self.scene.git(&tree, &["restore", &source, "--", &name]);
                }
            } else if let Some((_, names)) = said.split_once("doesn't have any more: ") {
                let (names, _) = names.split_once(". Delete them").unwrap();
                for name in all_names(names) {
                    fs::remove_file(self.scene.path(&tree).join(name)).unwrap();
                }
            } else if said.contains("Commit them with git if they are yours") {
                self.scene.git(&tree, &["add", "--all"]);
                self.scene
                    .git(&tree, &["commit", "--quiet", "-m", "By hand"]);
            } else {
                break;
            }
        }
        panic!("seed {}: {command} doesn't get on: {said}", self.seed);
    }

    fn step(&mut self) {
        let tree = self.scene.tree("look");
        match self.below(12) {
            0..3 => {
                let line = self.edit(&tree, "mine");
                self.mine.extend(line);
            }
            3 if self.scene.path(&tree).is_dir() => {
                let name = format!("{}.cache", self.line("ignored"));
                self.scene.write(&format!("{tree}/{name}"), "mine\n");
                self.ignored.insert(name);
            }
            4..6 => self.agent(),
            6 if self.scene.path(&tree).join(".git").exists() => {
                // Plain git, also while files are half way. Git says itself to remove the lock.
                let _ = fs::remove_file(self.scene.index_lock("look"));
                self.scene.git(&tree, &["add", "--all"]);
                let args = ["commit", "--quiet", "--allow-empty", "-m", "By hand"];
                self.scene.git(&tree, &args);
            }
            _ => {
                let all = [
                    "send",
                    "get",
                    "get",
                    "get",
                    "again",
                    "open",
                    "close",
                    "get --set-aside",
                    "get --set-aside",
                    "set-aside",
                    "discard",
                    "discard one",
                    "bring-back",
                    "bring-back",
                    "send-aside",
                ];
                let mut command: Vec<&str> = all[self.below(all.len())].split(' ').collect();
                let one;
                if command[1..] == ["one"] {
                    let changed = self.scene.json(0, &["status", "game"]);
                    let changed = &changed["projects"][0]["worktrees"][0]["changed"];
                    let changed = changed.as_array().cloned().unwrap_or_default();
                    let at = self.below(changed.len().max(1));
                    let Some(file) = changed.get(at) else {
                        return;
                    };
                    one = file["path"].as_str().unwrap().to_owned();
                    command[1] = &one;
                }
                if self.below(3) > 0 {
                    self.agent();
                    self.disturbed(&command);
                } else {
                    self.settle_all(&command);
                }
            }
        }
    }

    fn check(&self) {
        let scene = self.scene;
        // The folder, and what Rampe has next to it.
        let mut found = String::new();
        for entry in fs::read_dir(scene.path("home/Rampe/game"))
            .into_iter()
            .flatten()
        {
            let name = entry.unwrap().file_name().into_string().unwrap();
            for (name, text) in scene.files(&format!("home/Rampe/game/{name}")) {
                found += &format!("{name}\n{text}");
            }
        }
        let clone = "store/projects/game/repository";
        found += &scene.git(
            clone,
            &["log", "--all", "-m", "-p", "--format=", "--unified=0"],
        );
        for line in self.mine.iter().chain(&self.ignored) {
            assert!(
                found.contains(line),
                "seed {}: {line} is nowhere",
                self.seed
            );
        }
        for (side, _) in scene.remote().iter().filter(|(n, _)| n.contains("rampe/")) {
            let base = scene.git("game.git", &["merge-base", side, "look"]);
            let lines = |commit: &str| -> BTreeSet<String> {
                let args = ["grep", "-h", "theirs", commit];
                let mut found = Command::new("git");
                let found = found
                    .args(args)
                    .current_dir(scene.path("game.git"))
                    .output();
                let found = String::from_utf8(found.unwrap().stdout).unwrap();
                let found = found.lines().map(|line| line.rsplit(':').next().unwrap());
                found.map(str::to_owned).collect()
            };
            let (before, after) = (lines(&base), lines(side));
            let undone: Vec<_> = before.difference(&after).collect();
            assert!(
                undone.is_empty(),
                "seed {}: {side} undoes {undone:?}",
                self.seed
            );
        }
    }
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn work_survives_whatever_happens() {
    let run = |seed: u64| {
        let scene = Scene::new();
        scene.open("look", "true");
        let mut chance = Chance {
            scene: &scene,
            seed,
            state: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15),
            count: 0,
            kills: 0,
            mine: BTreeSet::new(),
            ignored: BTreeSet::new(),
        };
        for _ in 0..25 {
            chance.step();
            chance.check();
        }
        for command in ["send", "get", "send", "close"] {
            chance.settle(command);
            chance.check();
        }
        // What was discarded is still there, and that is asked about.
        scene.json(0, &["remove", "game", "--yes"]);
        assert!(!scene.stage("look").exists());
        chance.kills
    };
    let kills: usize = std::thread::scope(|scope| {
        let all = [1, 2, 3, 4, 1113].map(|seed| scope.spawn(move || run(seed)));
        all.into_iter().map(|one| one.join().unwrap()).sum()
    });
    // Or this shows less than it says.
    assert!(kills >= 5, "{kills}");
}

// Releases that are a branch

/// What publishing with a branch says when it refuses, and nothing was published.
#[track_caller]
fn refuses(scene: &Scene, code: i32, words: &[&str]) {
    let answer = scene.publish_with(code, &["--build"]);
    let message = answer["error"]["message"].as_str().unwrap_or_default();
    for words in words {
        assert!(message.contains(words), "{words}: {message}");
    }
    assert!(message.contains("--no-branch"), "{message}");
    assert_eq!(releases(scene), 0);
}

fn releases(scene: &Scene) -> usize {
    let list = answer(0, &["releases"], &mut scene.rampe(&["releases", "list"]));
    list["releases"].as_array().unwrap().len()
}

impl Scene {
    /// One that a person with the project can open as a branch, by its id.
    #[track_caller]
    fn release(&self) -> String {
        let release = self.publish_with(0, &[]);
        assert_eq!(release["format"], 4, "{release:#}");
        release["release"].as_str().unwrap().to_owned()
    }

    #[track_caller]
    fn open_release(&self, release: &str, script: &str) -> Value {
        let args = ["open", "--release", release];
        answer(0, &args, self.project(&args).env("DO", script))
    }

    fn standing(&self, release: &str) -> Value {
        self.json(0, &["status", "--release", release])
    }

    /// Whether the store remembers that somebody opened it.
    fn was_opened(&self, release: &str) -> bool {
        let store = rampe_core::store::Store::open(&self.path("store")).unwrap();
        store.is_opened(&store.find(release).unwrap())
    }

    fn head(&self, dir: &str) -> String {
        self.git(dir, &["rev-parse", "HEAD"])
    }
}

#[test]
fn a_release_is_published_only_if_everybody_can_get_its_branch() {
    let scene = Scene::new();
    // Not pushed yet.
    scene.write("agent/look.txt", "warmer\n");
    scene.commit("Warmer");
    refuses(
        &scene,
        2,
        &["isn't on `look` at `origin`", "`git push origin look`"],
    );
    scene.git("agent", &["push", "--quiet", "origin", "look"]);

    // Something that isn't committed, also if git doesn't know it.
    scene.write("agent/new.txt", "new\n");
    let push = "`git push origin look`";
    refuses(&scene, 2, &["not in the commit", "new.txt", push]);
    fs::remove_file(scene.path("agent/new.txt")).unwrap();
    scene.write("agent/world.txt", "other\n");
    refuses(&scene, 2, &["not in the commit", "world.txt", push]);
    scene.git("agent", &["checkout", "--quiet", "world.txt"]);

    // On no branch.
    scene.git("agent", &["checkout", "--quiet", "--detach"]);
    refuses(
        &scene,
        2,
        &[
            "on no branch",
            "git switch -c NAME",
            "git push -u origin NAME",
        ],
    );

    // One that is only here, and one with a name for the shell.
    scene.git("agent", &["switch", "--quiet", "-c", "it's;new"]);
    refuses(&scene, 2, &["`git push origin 'it'\\''s;new'`"]);
    // On another branch at the remote is not on this one.
    scene.git("agent", &["switch", "--quiet", "-c", "rampe/look/1"]);
    refuses(&scene, 2, &["rampe/look/1", "git switch -c NAME"]);

    // Somebody else has gone on, and nothing here says whether from this commit.
    scene.git("agent", &["switch", "--quiet", "look"]);
    let url = scene.path("game.git");
    scene.git(
        ".",
        &[
            "clone",
            "--quiet",
            "-b",
            "look",
            url.to_str().unwrap(),
            "other",
        ],
    );
    scene.git(
        "other",
        &["commit", "--quiet", "--allow-empty", "-m", "More"],
    );
    scene.git("other", &["push", "--quiet", "origin", "look"]);
    refuses(&scene, 2, &["not here", "`git fetch origin look`"]);
    scene.git("agent", &["fetch", "--quiet", "origin", "look"]);
    scene.release();
    // Rewritten, so that it isn't there any more.
    scene.git(
        "other",
        &[
            "commit",
            "--quiet",
            "--amend",
            "--allow-empty",
            "-m",
            "Else",
        ],
    );
    scene.git("other", &["reset", "--quiet", "--hard", "HEAD~2"]);
    scene.git("other", &["push", "--quiet", "--force", "origin", "look"]);
    let refused = scene.publish_with(2, &[]);
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.contains("isn't on `look`"), "{message}");

    // Away, and none at all.
    scene.git("agent", &["push", "--quiet", "--force", "origin", "look"]);
    fs::rename(&url, scene.path("away.git")).unwrap();
    let refused = scene.publish_with(9, &[]);
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.contains("can't be asked"), "{message}");
    assert!(message.contains("--no-branch"), "{message}");
    scene.git("agent", &["remote", "remove", "origin"]);
    let refused = scene.publish_with(2, &[]);
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.contains("has no remote"), "{message}");
    assert_eq!(releases(&scene), 1);
    // As before, for the rare case.
    scene.write("agent/new.txt", "new\n");
    let release = scene.publish_with(0, &["--no-branch"]);
    assert_eq!(
        (&release["format"], &release["checkout"]),
        (&1.into(), &Value::Null)
    );
}

#[test]
fn an_address_that_can_have_a_login_in_it_is_left_out() {
    let scene = Scene::new();
    let real = scene.path("game.git");
    let mut release = String::new();
    for (url, says) in [
        ("https://me:hunter2@example.invalid/game", None),
        ("https://example.invalid/game?token=hunter2", None),
        ("https://example.invalid/game#hunter2", None),
        (
            "https://example.invalid/game",
            Some("https://example.invalid/game"),
        ),
    ] {
        // The person's own settings lead to the repository.
        scene.know(Some(&format!(
            "[url \"{}\"]\ninsteadOf = \"{url}\"\n",
            real.display()
        )));
        scene.git("agent", &["config", "remote.origin.url", url]);
        let done = scene.publish_with(0, &[]);
        assert_eq!(done["checkout"]["branch"], "look");
        assert_eq!(done["checkout"]["repository"].as_str(), says, "{url}");
        assert!(!done.to_string().contains("hunter2"), "{done:#}");
        release = done["release"].as_str().unwrap().to_owned();
    }
    // Whoever has no project for it hears where it is from.
    scene.json(0, &["remove", "game"]);
    let standing = scene.standing(&release);
    assert_eq!(standing["repository"], "https://example.invalid/game");
    let text = scene.project(&["status", "--release", &release]).output();
    let text = String::from_utf8(text.unwrap().stdout).unwrap();
    let add = "`rampe project add https://example.invalid/game`";
    assert!(text.contains(add), "{text}");
}

#[test]
fn nothing_that_the_repository_names_is_started_for_publishing() {
    let scene = Scene::new();
    let ran = scene.path("ran");
    let run = scene.path("run");
    scene.write(
        "run",
        &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", ran.display()),
    );
    fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).unwrap();
    let run = run.to_str().unwrap();
    for (name, value) in [
        ("core.sshCommand", run),
        ("core.fsmonitor", run),
        ("credential.helper", run),
        ("remote.origin.uploadpack", run),
    ] {
        scene.git("agent", &["config", name, value]);
    }
    let release = scene.publish_with(0, &["--dry-run"]);
    assert_eq!(release["checkout"]["branch"], "look");
    assert!(!ran.exists());
    // One that is a program is no address.
    scene.git(
        "agent",
        &["config", "remote.origin.url", &format!("ext::{run}")],
    );
    let refused = scene.publish_with(9, &["--dry-run"]);
    assert!(refused["error"]["message"].is_string(), "{refused:#}");
    assert!(!ran.exists());
}

#[test]
fn what_an_earlier_release_has_is_not_built_again() {
    let scene = Scene::new();
    let target = target();
    let other = if target == "linux-x86_64" {
        "macos-arm64"
    } else {
        "linux-x86_64"
    };
    let more = format!(
        "[[checkout.file]]\ntarget = \"{other}\"\nfrom = \"bin/lib\"\nto = \"bin/lib\"\nmade_from = [\"native\"]\n\
         [build.{other}]\ncommand = [\"sh\", \"build.sh\"]\noutput = \"out\"\n"
    );
    let both = manifest(&(library("bin/lib") + &more));
    let runs = format!(
        "run.{other}.command = [\"app\"]\n[checkout]\nopen.{other}.command = [\"tools/edit\"]\n"
    );
    scene.write("agent/rampe.toml", &both.replace("[checkout]\n", &runs));
    scene.push("The library");
    let plan = scene.publish_with(0, &["--dry-run"]);
    assert_eq!(plan["builds"].as_array().unwrap().len(), 2);
    let why = plan["checkout_files"][0]["why"].as_str().unwrap();
    assert!(why.contains("no release has a build for"), "{why}");
    let first = scene.publish_with(0, &[]);
    let first_id = first["release"].as_str().unwrap();
    assert_eq!(first["payloads"].as_array().unwrap().len(), 2);
    assert_eq!(first["checkout"]["branch"], "look");
    // A directory on this computer says nothing to anybody else.
    assert_eq!(first["checkout"]["repository"], Value::Null);

    // Something else changes.
    scene.write("agent/world.txt", "other\n");
    scene.push("The world");
    let plan = scene.publish_with(0, &["--dry-run"]);
    assert_eq!(plan["builds"], serde_json::json!([]));
    fs::remove_file(scene.path("agent/build.sh")).unwrap();
    scene.push("Nobody can build it");
    let mut text = scene.rampe(&["publish", "--title", "Try the world"]);
    let text = text.output().unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    for words in [
        "nothing was built",
        &format!("is in game/{first_id}"),
        "the button \"Open in the editor\"",
        "rampe project open --release game/",
        "`rampe/look/…`",
        "`git fetch`",
        "Go on in `look`",
    ] {
        assert!(text.contains(words), "{words}: {text}");
    }
    let second = scene.release();
    let shown = answer(
        0,
        &["show"],
        &mut scene.rampe(&["releases", "show", &second]),
    );
    assert_eq!(shown["payloads"], serde_json::json!([]));
    assert_eq!(shown["actions"], serde_json::json!([]));
    assert_eq!(shown["state"], "only-branch");
    // It has what the first one has, also through the second.
    let opened = scene.open_release(&second, "cat bin/lib");
    assert_eq!(opened["files"]["bin/lib"]["release"]["release"], first_id);
    assert_eq!(opened["files"]["bin/lib"]["fit"], "same");

    // What it is made from has changed, and there is no way to build it.
    scene.write("agent/native/lib.txt", "engine two\n");
    scene.push("Native");
    let plan = scene.publish_with(0, &["--dry-run"]);
    assert_eq!(
        plan["checkout_files"][0]["changed"],
        serde_json::json!(["native"])
    );
    let why = plan["checkout_files"][0]["why"].as_str().unwrap();
    assert_eq!(why, format!("`native` has changed since game/{first_id}"));
    scene.publish_with(6, &[]);
    scene.git(
        "agent",
        &["checkout", "--quiet", "HEAD~2", "--", "build.sh"],
    );
    scene.push("Build it again");
    let third = scene.publish_with(0, &[]);
    assert_eq!(third["payloads"].as_array().unwrap().len(), 2);

    // Somebody wants builds, and one of a platform.
    assert_eq!(
        scene.publish_with(0, &["--dry-run"])["builds"],
        serde_json::json!([])
    );
    let plan = scene.publish_with(0, &["--dry-run", "--build"]);
    assert_eq!(plan["builds"].as_array().unwrap().len(), 2);
    let plan = scene.publish_with(0, &["--dry-run", "--target", &target]);
    assert_eq!(plan["builds"].as_array().unwrap().len(), 1);

    // A build that doesn't leave the file is no use to whoever opens the branch.
    scene.write(
        "agent/build.sh",
        "rm -rf out; mkdir out; echo app > out/app; chmod +x out/app\n",
    );
    scene.push("No library");
    let refused = scene.publish_with(2, &["--build"]);
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.contains("[[checkout.file]]"), "{message}");

    // The files of the third are gone.
    let id = third["release"].as_str().unwrap();
    answer(
        0,
        &["remove"],
        &mut scene.rampe(&["releases", "remove", id]),
    );
    let plan = scene.publish_with(0, &["--dry-run"]);
    assert_eq!(plan["builds"].as_array().unwrap().len(), 2);
}

/// The command and what the manifest says about the file count like the files that it is made from.
#[test]
fn a_changed_build_is_noticed_and_reaches_the_folder() {
    let scene = Scene::new();
    let lib = format!("{}/bin/lib", scene.tree("look"));
    let script = "mkdir -p out/bin; echo \"$(cat native/lib.txt) $1\" > out/bin/lib; cp build.sh out/app; chmod +x out/app\n";
    scene.write("agent/build.sh", script);
    let with = |command: &str, files: &str| {
        let manifest = manifest(files);
        let build = format!("command = [\"sh\", \"build.sh\", \"{command}\"]");
        manifest.replace("command = [\"sh\", \"build.sh\"]", &build)
    };
    let files = library("bin/lib");
    scene.write("agent/rampe.toml", &with("debug", &files));
    scene.push("The library");
    let first = scene.release();
    scene.open_release(&first, "true");
    assert_eq!(scene.read(&lib), "engine one debug\n");
    let why = |words: &str| {
        let plan = scene.publish_with(0, &["--dry-run"]);
        let why = plan["checkout_files"][0]["why"]
            .as_str()
            .unwrap_or_default();
        assert!(why.contains(words), "{words}: {plan:#}");
        assert_eq!(plan["builds"].as_array().unwrap().len(), 1);
    };

    scene.write("agent/rampe.toml", &with("release", &files));
    scene.push("Build it as a release");
    why(&format!(
        "`[build.{}]` has changed since game/{first}",
        target()
    ));
    let second = scene.release();
    let opened = scene.open_release(&second, "true");
    assert_eq!(
        opened["files"]["bin/lib"]["release"]["release"],
        second.as_str()
    );
    assert_eq!(scene.read(&lib), "engine one release\n");

    // Something else in the manifest makes no other file.
    let text = with("release", &files).replace("name = \"Game\"", "name = \"Another name\"");
    scene.write("agent/rampe.toml", &text);
    scene.push("Another name");
    let third = scene.publish_with(0, &[]);
    assert_eq!(third["payloads"], serde_json::json!([]));
    let third = third["release"].as_str().unwrap();

    // One who never opened the second one gets its file with the third.
    scene.json(0, &["close", "game", "look"]);
    scene.git("agent", &["branch", "--quiet", "before", "HEAD~2"]);
    scene.git(
        "agent",
        &["push", "--quiet", "--force", "origin", "before:look"],
    );
    scene.open_release(&first, "true");
    scene.git("agent", &["push", "--quiet", "origin", "look"]);
    assert_eq!(scene.read(&lib), "engine one debug\n");
    let opened = scene.open_release(third, "true");
    assert_eq!(
        opened["files"]["bin/lib"]["release"]["release"],
        second.as_str()
    );
    assert_eq!(scene.read(&lib), "engine one release\n");

    // What the file is made from is in another place, or there is more of it.
    let more = files.replace("[\"native\"]", "[\"native\", \"build.sh\"]");
    scene.write("agent/rampe.toml", &with("release", &more));
    scene.push("The script counts too");
    why(&format!(
        "the `[[checkout.file]]` for `bin/lib` has changed since game/{second}"
    ));

    // Nobody can say what a manifest means that can't be read.
    scene.write("agent/rampe.toml", &with("release", &files));
    scene.push("As before");
    assert_eq!(
        scene.publish_with(0, &["--dry-run"])["builds"],
        serde_json::json!([])
    );
    scene.write("agent/rampe.toml", "[app]\nsomething = \"else\"\n");
    scene.push("For another Rampe");
    let strange = scene.head("agent");
    scene.write("agent/rampe.toml", &with("release", &files));
    scene.push("As before again");
    for release in [&first, &second] {
        scene.sign_changed(release, |r| r["commit"]["id"] = strange.clone().into());
    }
    why("nobody can read the rampe.toml of game/");
}

/// `--build` is the way out for an agent whose manifest doesn't name all that the file is made
/// from.
#[test]
fn a_release_brings_the_file_of_its_own_build() {
    let scene = Scene::new();
    let lib = format!("{}/bin/lib", scene.tree("look"));
    let build = scene.read("agent/build.sh");
    scene.write("agent/rampe.toml", &manifest(&library("bin/lib")));
    scene.push("The library");
    let first = scene.release();
    scene.open_release(&first, "true");
    assert_eq!(scene.read(&lib), "engine one\n");
    scene.write("agent/build.sh", &(build + "echo another > out/bin/lib\n"));
    scene.push("Another script");
    // Nobody can see that here.
    assert_eq!(
        scene.publish_with(0, &["--dry-run"])["builds"],
        serde_json::json!([])
    );
    let second = scene.publish_with(0, &["--build"]);
    let second = second["release"].as_str().unwrap();
    let from = |opened: &Value| opened["files"]["bin/lib"]["release"]["release"].clone();
    let opened = scene.open_release(second, "true");
    assert_eq!(
        (&opened["done"], from(&opened)),
        (&"moved".into(), second.into())
    );
    assert_eq!(scene.read(&lib), "another\n");
    // The folder stays at the second one, so its file does too.
    let opened = scene.open_release(&first, "true");
    assert_eq!(
        (&opened["done"], from(&opened)),
        (&"unchanged".into(), second.into())
    );
    // As a branch it gets the newest.
    fs::remove_file(scene.path(&lib)).unwrap();
    assert_eq!(from(&scene.open("look", "true")), second);
    assert_eq!(scene.read(&lib), "another\n");
    // One that the person has put there stays.
    scene.write(&lib, "mine\n");
    let opened = scene.open_release(second, "true");
    assert!(
        opened["remarks"][0]
            .as_str()
            .unwrap()
            .contains("so it stays")
    );
    assert_eq!(scene.read(&lib), "mine\n");
}

/// It would be in the build, and the release would say that it is that of the commit. Every later
/// one would take the compiled file from it.
#[test]
fn what_somebody_changes_during_the_build_is_said() {
    let scene = Scene::new();
    scene.write("agent/rampe.toml", &manifest(&library("bin/lib")));
    let build = scene.read("agent/build.sh");
    let during = scene.path("during");
    let script = format!("{build}. '{}'\n", during.display());
    scene.write("agent/build.sh", &script);
    scene.push("The library");
    for (what, words) in [
        ("echo edited > native/lib.txt", "native/lib.txt"),
        ("echo new > native/new.txt", "native/new.txt"),
        (
            "git -c user.name=A -c user.email=a@example.com commit -q --allow-empty -m More",
            "committed or switched",
        ),
    ] {
        scene.write("during", what);
        let refused = scene.publish_with(2, &[]);
        let message = refused["error"]["message"].as_str().unwrap();
        assert!(message.contains(words), "{message}");
        assert!(message.contains("nothing was published"), "{message}");
        assert_eq!(releases(&scene), 0);
        scene.git("agent", &["reset", "--quiet", "--hard", "origin/look"]);
        scene.git("agent", &["clean", "--quiet", "-fd"]);
    }
    // Without the branch it is published and says so, and nobody takes the file from it.
    scene.write("during", "echo edited > native/lib.txt");
    let dirty = scene.publish_with(0, &["--no-branch"]);
    assert_eq!(dirty["commit"]["dirty"], true);
    let version = dirty["version"].as_str().unwrap();
    assert!(version.ends_with("+changes"), "{version}");
    scene.git("agent", &["checkout", "--quiet", "native"]);
    let plan = scene.publish_with(0, &["--dry-run"]);
    assert_eq!(plan["checkout_files"][0]["release"], Value::Null);
    // What the build leaves is no change, also if git doesn't ignore it.
    scene.write("during", "true");
    scene.write("agent/.gitignore", "bin/\n*.cache\n");
    fs::remove_dir_all(scene.path("agent/out")).unwrap();
    scene.push("Nothing is ignored");
    scene.release();
}

/// Whoever opens the branch compares the commits, and can't with one that they can't get.
#[test]
fn a_build_whose_commit_was_never_pushed_is_no_use_to_others() {
    let scene = Scene::new();
    scene.write("agent/rampe.toml", &manifest(&library("bin/lib")));
    scene.push("The library");
    // Something goes on beside the branch, and never leaves the agent's computer.
    scene.git("agent", &["switch", "--quiet", "-c", "own"]);
    scene.write("agent/native/lib.txt", "engine two\n");
    scene.git("agent", &["commit", "--quiet", "-am", "Native"]);
    let own = scene.publish_with(0, &["--no-branch"]);
    let own = own["release"].as_str().unwrap();
    // The same change comes to the branch as another commit.
    scene.git("agent", &["switch", "--quiet", "look"]);
    scene.write("agent/native/lib.txt", "engine two\n");
    scene.write("agent/world.txt", "other\n");
    scene.push("Native and the world");
    let plan = scene.publish_with(0, &["--dry-run"]);
    let why = plan["checkout_files"][0]["why"].as_str().unwrap();
    let words = "its commit is on no branch at the remote";
    assert!(why.contains(words) && why.contains(own), "{why}");
    assert_eq!(plan["builds"].as_array().unwrap().len(), 1);
    // Once it is there, it counts, also if it is on another branch.
    scene.git("agent", &["push", "--quiet", "origin", "own"]);
    let plan = scene.publish_with(0, &["--dry-run"]);
    assert_eq!(plan["checkout_files"][0]["release"]["release"], own);
    let release = scene.release();
    let opened = scene.open_release(&release, "cat bin/lib");
    assert_eq!(opened["files"]["bin/lib"]["release"]["release"], own);
    assert_eq!(opened["files"]["bin/lib"]["fit"], "same");
}

#[test]
fn a_release_opens_at_its_commit_and_not_at_the_tip() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.write("agent/look.txt", "one\n");
    scene.push("One");
    let first = scene.release();
    let first_commit = scene.head("agent");
    scene.write("agent/look.txt", "two\n");
    scene.push("Two");
    let second = scene.release();
    let second_commit = scene.head("agent");
    scene.write("agent/look.txt", "half done\n");
    scene.push("Half done");

    // Without a folder.
    let standing = scene.standing(&first);
    assert_eq!(standing["commit"], "not-here");
    assert_eq!(standing["project"], "game");
    assert!(!scene.was_opened(&first));
    let opened = scene.open_release(&first, "true");
    assert_eq!(
        (&opened["done"], &opened["branch"]),
        (&"made".into(), &"look".into())
    );
    assert!(scene.was_opened(&first) && !scene.was_opened(&second));
    assert_eq!(opened["side"], "rampe/look/1");
    assert_eq!(scene.head(&tree), first_commit);
    assert_eq!((&opened["new"], &opened["own"]), (&2.into(), &0.into()));
    assert_eq!(opened["release"]["release"], first.as_str());
    let standing = scene.standing(&second);
    assert_eq!(
        (&standing["commit"], &standing["brings"]),
        (&"on-branch".into(), &1.into())
    );
    assert_eq!(standing["label"], "Open in the editor");
    assert_eq!(standing["worktree"]["branch"], "look");

    // With one that is behind it.
    let opened = scene.open_release(&second, "true");
    assert_eq!(opened["done"], "moved");
    assert_eq!(scene.head(&tree), second_commit);
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "two\n");
    assert_eq!(opened["release"]["release"], second.as_str());
    assert_eq!(scene.standing(&second)["brings"], 0);
    // With one that has it already, whatever is in it and whatever is new.
    for release in [&first, &second] {
        let opened = scene.open_release(release, "echo mine > mine.txt");
        assert_eq!(opened["done"], "unchanged");
        assert_eq!(scene.head(&tree), second_commit);
        assert_eq!(opened["changed"].as_array().unwrap().len(), 1);
    }

    // The next one has to wait for what isn't sent.
    let third = scene.release();
    let third_commit = scene.head("agent");
    let open = ["open", "--release", &third];
    scene.fails(8, &open, "mine.txt");
    assert_eq!(scene.head(&tree), second_commit);
    let standing = scene.standing(&third);
    assert_eq!(standing["worktree"]["changed"][0]["path"], "mine.txt");
    scene.json(0, &["send", "game", "look"]);
    let opened = scene.open_release(&third, "true");
    assert_eq!(opened["done"], "merged");
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "half done\n");
    assert_eq!(scene.read(&format!("{tree}/mine.txt")), "mine\n");
    scene.git(
        &tree,
        &["merge-base", "--is-ancestor", &third_commit, "HEAD"],
    );

    // A list of branches says what a release said about them, also behind the tip.
    scene.write("agent/look.txt", "later\n");
    scene.push("Bookkeeping");
    let branches = scene.json(0, &["branches", "game"]);
    let branches = branches["branches"].as_array().unwrap();
    let look = branches.iter().find(|b| b["branch"] == "look").unwrap();
    assert_eq!(look["release"]["release"], third.as_str());
    let main = branches.iter().find(|b| b["branch"] == "main").unwrap();
    assert_eq!(main["release"], Value::Null);
}

#[test]
fn a_release_that_conflicts_or_was_left_behind_changes_nothing() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > look.txt");
    scene.json(0, &["send", "game", "look"]);
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    let release = scene.release();
    let before = (scene.head(&tree), scene.files(&tree));
    let open = ["open", "--release", &release];
    let answer = scene.json(8, &open);
    assert_eq!(answer["done"], "conflict");
    assert_eq!(answer["files"], serde_json::json!(["look.txt"]));
    assert_eq!((scene.head(&tree), scene.files(&tree)), before);
    let text = scene.project(&open).output().unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("rampe project again game look"), "{text}");
    assert!(!scene.was_opened(&release));
    scene.json(0, &["again", "game", "look"]);
    assert_eq!(scene.open_release(&release, "true")["done"], "unchanged");
    assert!(scene.was_opened(&release));

    // The branch goes on without it.
    scene.git("agent", &["reset", "--quiet", "--hard", "HEAD~1"]);
    scene.write("agent/look.txt", "another\n");
    scene.push("Another");
    let open_now = "`rampe project again game look`";
    let said = scene.fails(5, &open, "doesn't have the commit");
    assert!(said.contains(open_now), "{said}");
    assert_eq!(scene.standing(&release)["commit"], "not-on-branch");
    // One of the new branch, with commits of the person on the old one.
    scene.write(&format!("{tree}/mine.txt"), "mine\n");
    scene.json(0, &["send", "game", "look"]);
    let release = scene.release();
    let before = (scene.head(&tree), scene.files(&tree));
    let open = ["open", "--release", &release];
    assert_eq!(scene.json(8, &open)["done"], "rewritten");
    assert_eq!((scene.head(&tree), scene.files(&tree)), before);
    scene.json(0, &["again", "game", "look"]);
    let opened = scene.open_release(&release, "true");
    assert_eq!(
        (&opened["done"], &opened["side"]),
        (&"unchanged".into(), &"rampe/look/3".into())
    );
}

#[test]
fn a_release_waits_for_the_program_only_if_it_brings_something() {
    let scene = Scene::new();
    let old = scene.release();
    scene.open("look", "true");
    scene.write("agent/look.txt", "new\n");
    scene.push("New");
    let new = scene.release();
    let mut editor = scene.project(&["open", "game", "look"]);
    let gate = scene.path("gate");
    let wait = format!("while ! test -e '{}'; do sleep 0.05; done", gate.display());
    let mut editor = editor
        .env("DO", wait)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    until("it runs", || scene.status("look")["running"] == true);
    scene.fails(8, &["open", "--release", &new], "Close it first");
    scene.fails(8, &["open", "--release", &old], "open already");
    fs::write(&gate, "").unwrap();
    editor.wait().unwrap();
    assert_eq!(scene.open_release(&new, "true")["done"], "moved");
}

#[test]
fn a_release_adds_no_trust_and_no_project() {
    let scene = Scene::new();
    let url = scene.path("game.git").to_str().unwrap().to_owned();
    // Before the person has the commit, and with the remote away.
    scene.write("agent/look.txt", "one\n");
    scene.push("One");
    let release = scene.release();
    let open = ["open", "--release", &release];
    fs::rename(&url, scene.path("away.git")).unwrap();
    scene.fails(9, &open, "game.git");
    fs::rename(scene.path("away.git"), &url).unwrap();

    // Without the project.
    scene.json(0, &["remove", "game"]);
    let said = scene.fails(3, &open, "no project on this computer");
    assert!(said.contains("rampe project add"), "{said}");
    assert_eq!(scene.standing(&release)["commit"], "no-project");
    assert_eq!(scene.json(0, &["list"])["projects"], serde_json::json!([]));

    // Another repository with the same app.
    scene.git(
        ".",
        &[
            "clone",
            "--quiet",
            "--bare",
            "-b",
            "main",
            "--single-branch",
            &url,
            "fork.git",
        ],
    );
    let fork = scene.path("fork.git");
    scene.json(0, &["add", fork.to_str().unwrap(), "--yes"]);
    scene.fails(5, &open, "has the commit");
    assert_eq!(scene.standing(&release)["commit"], "not-here");
    // The same with another commit on a branch with this name.
    scene.git(
        "agent",
        &["push", "--quiet", fork.to_str().unwrap(), "main:look"],
    );
    scene.fails(5, &open, "has the commit");
    // It has the commit, and only on a side branch, which anybody can have filled.
    scene.git(
        "agent",
        &[
            "push",
            "--quiet",
            fork.to_str().unwrap(),
            "look:rampe/look/1",
        ],
    );
    scene.fails(
        5,
        &open,
        "`look` at the remote of `fork` doesn't have the commit",
    );
    scene.git("fork.git", &["branch", "-D", "look"]);
    scene.fails(
        5,
        &open,
        "on no branch at the remote of `fork` that people work on",
    );
    assert_eq!(scene.standing(&release)["commit"], "on-no-branch");
    scene.git("fork.git", &["tag", "v1", "rampe/look/1"]);
    scene.fails(5, &open, "on no branch");
    assert!(!scene.path("home/Rampe/fork/look").exists());

    // The one that it is from is found next to it.
    scene.json(0, &["add", &url, "--yes"]);
    let opened = scene.open_release(&release, "true");
    assert_eq!(opened["project"], "game");
    // The branch is removed after its merge.
    scene.json(0, &["close", "game", "look"]);
    scene.git("agent", &["push", "--quiet", "origin", "look:main"]);
    scene.git("agent", &["push", "--quiet", "origin", ":look"]);
    let opened = scene.open_release(&release, "true");
    assert_eq!(
        (&opened["project"], &opened["gone"]),
        (&"game".into(), &true.into())
    );
    assert_eq!(opened["branch"], "look");
}

/// Many repositories merge like this. The commit is on no branch then, and the folder is still
/// there with what the person has in it.
#[test]
fn a_folder_of_a_squashed_branch_is_named_and_opens() {
    let scene = Scene::new();
    let release = scene.release();
    let commit = scene.head("agent");
    scene.open_release(&release, "echo mine > mine.txt");
    assert_eq!(scene.standing(&release)["in_folder"], true);
    let squash = |message: &str| {
        scene.git("agent", &["switch", "--quiet", "main"]);
        scene.git("agent", &["merge", "--quiet", "--squash", "look"]);
        scene.push(message);
        scene.git("agent", &["push", "--quiet", "origin", ":look"]);
    };
    squash("Warmer light, squashed");
    let open = ["open", "--release", &release];
    let said = scene.fails(5, &open, "on no branch at the remote of `game`");
    assert!(said.contains("`rampe project open game look`"), "{said}");
    let standing = scene.standing(&release);
    assert_eq!(standing["commit"], "on-no-branch");
    assert_eq!(standing["in_folder"], true);
    let text = scene.project(&["status", "--release", &release]).output();
    let text = String::from_utf8(text.unwrap().stdout).unwrap();
    assert!(text.contains("`rampe project open game look`"), "{text}");
    // And that works, with everything that wasn't sent.
    let opened = scene.open("look", "cat mine.txt");
    assert_eq!(opened["commit"], commit.as_str());
    assert_eq!(opened["changed"][0]["path"], "mine.txt");

    // Without the folder nobody is sent there.
    scene.json(0, &["send", "game", "look"]);
    scene.json(0, &["close", "game", "look"]);
    let said = scene.fails(5, &open, "on no branch at the remote of `game`");
    assert!(!said.contains("rampe project open"), "{said}");
    assert_eq!(scene.standing(&release)["in_folder"], false);
}

/// `again` starts where the branch is, and there is none any more.
#[test]
fn a_release_of_a_branch_that_was_rewritten_merged_and_removed_has_a_way_on() {
    for is_sent in [true, false] {
        let scene = Scene::new();
        let tree = scene.tree("look");
        scene.open("look", "echo mine > mine.txt");
        scene.json(0, &["send", "game", "look"]);
        if !is_sent {
            scene.write(&format!("{tree}/more.txt"), "more\n");
            scene.git(&tree, &["add", "more.txt"]);
            scene.git(&tree, &["commit", "--quiet", "-m", "By hand"]);
        }
        scene.git("agent", &["reset", "--quiet", "--hard", "main"]);
        scene.write("agent/look.txt", "another\n");
        scene.push("Another");
        let release = scene.release();
        let commit = scene.head("agent");
        scene.git("agent", &["switch", "--quiet", "main"]);
        scene.git(
            "agent",
            &["merge", "--quiet", "--no-ff", "-m", "Merge", "look"],
        );
        scene.git("agent", &["push", "--quiet", "origin", "main", ":look"]);

        let open = ["open", "--release", &release];
        let before = (scene.head(&tree), scene.files(&tree));
        let text = scene.project(&open).output().unwrap();
        assert_eq!(text.status.code(), Some(8));
        let text = String::from_utf8(text.stdout).unwrap();
        assert_eq!((scene.head(&tree), scene.files(&tree)), before);
        assert!(!text.contains("rampe project again"), "{text}");
        assert_eq!(text.contains("`rampe project send game look`"), !is_sent);
        assert!(text.contains("`rampe project close game look`"), "{text}");
        let answer = scene.json(8, &open);
        assert_eq!(
            (&answer["done"], &answer["gone"]),
            (&"rewritten".into(), &true.into())
        );
        // What it says works.
        if !is_sent {
            scene.json(0, &["send", "game", "look"]);
        }
        scene.json(0, &["close", "game", "look"]);
        let opened = scene.open_release(&release, "true");
        assert_eq!(opened["done"], "made");
        assert_eq!(scene.head(&tree), commit);
        let side = scene.git("game.git", &["show", "rampe/look/1:mine.txt"]);
        assert_eq!(side, "mine");
    }
}

impl Scene {
    /// Changes a record and signs it again with the key that the person trusts, as a publisher
    /// could who isn't Rampe.
    fn sign_changed(&self, release: &str, change: impl FnOnce(&mut Value)) {
        use ed25519_dalek::Signer;
        let dir = self.path(&format!("store/releases/local/game/{release}"));
        let record = fs::read(dir.join("release.json")).unwrap();
        let mut record: Value = serde_json::from_slice(&record).unwrap();
        change(&mut record);
        let app = record["app"]["id"].as_str().unwrap().to_owned();
        let record = record.to_string();
        let key = self.read("store/keys/publish.key");
        let (_, seed) = key.trim().rsplit_once(':').unwrap();
        let seed: [u8; 32] = hex::decode(seed).unwrap().try_into().unwrap();
        let key = ed25519_dalek::SigningKey::from_bytes(&seed);
        let signature = key.sign(format!("rampe release v1\0{record}").as_bytes());
        let shown = answer(0, &["key"], &mut self.rampe(&["key", "show"]));
        let signature = serde_json::json!({
            "key": shown["id"], "signature": hex::encode(signature.to_bytes())
        });
        let dir = format!("store/releases/local/{app}/{release}");
        self.write(&format!("{dir}/release.json"), &record);
        self.write(&format!("{dir}/release.sig"), &signature.to_string());
    }
}

#[test]
fn a_record_that_lies_opens_nothing() {
    let scene = Scene::new();
    let release = scene.release();
    let commit = scene.head("agent");
    let open = ["open", "--release", &release];
    // Nobody has this commit.
    scene.sign_changed(&release, |r| r["commit"]["id"] = "ab".repeat(20).into());
    scene.fails(5, &open, "has the commit abababab");
    // It is there, on another branch.
    let other = scene.git("agent", &["rev-parse", "main"]);
    scene.git("agent", &["switch", "--quiet", "main"]);
    scene.write("agent/world.txt", "main\n");
    scene.push("Only on main");
    let on_main = scene.head("agent");
    scene.sign_changed(&release, |r| r["commit"]["id"] = on_main.clone().into());
    scene.fails(
        5,
        &open,
        "`look` at the remote of `game` doesn't have the commit",
    );
    // An older one of both branches is on this one too.
    scene.sign_changed(&release, |r| r["commit"]["id"] = other.clone().into());
    assert_eq!(scene.standing(&release)["commit"], "on-branch");

    // Names that git, a shell or a disk would take for something else.
    for name in [
        "",
        "HEAD",
        "--upload-pack=touch x",
        "-f",
        "look:main",
        "../look",
        "/look",
        "look/",
        "look//x",
        "look..main",
        "look@{1}",
        "@",
        "look^",
        "look~1",
        "look*",
        "look x",
        "look\n",
        "look.lock",
        ".look",
        "look\\main",
        "rampe",
        "rampe/look/1",
        "look\u{202e}",
    ] {
        scene.sign_changed(&release, |r| r["checkout"]["branch"] = name.into());
        let answer = scene.json(4, &open);
        assert_eq!(answer["error"]["kind"], "refused", "{name:?}: {answer:#}");
    }
    // Names that are only unusual are data and no more.
    for name in [
        "refs/heads/look",
        "refs/remotes/origin/look",
        "origin/look",
        "+x",
        "$(id)",
    ] {
        scene.sign_changed(&release, |r| {
            r["checkout"]["branch"] = name.into();
            r["commit"]["id"] = "ab".repeat(20).into();
        });
        let answer = scene.json(5, &open);
        assert!(answer["error"]["message"].is_string(), "{answer:#}");
    }

    // An address in a record is text. Nobody asks it for anything.
    for (url, code) in [
        ("https://127.0.0.1:1/x/game", 5),
        ("ext::sh -c id", 4),
        ("https://token@127.0.0.1/x/game", 4),
        ("/etc", 4),
    ] {
        scene.sign_changed(&release, |r| {
            r["checkout"] = serde_json::json!({"branch": "look", "repository": url});
            r["commit"]["id"] = "ab".repeat(20).into();
        });
        let answer = scene.json(code, &open);
        let message = answer["error"]["message"].as_str().unwrap();
        assert!(!message.contains("127.0.0.1:1"), "{message}");
    }

    // Another app, from a repository that has both.
    scene.sign_changed(&release, |r| {
        r["checkout"] = serde_json::json!({"branch": "look"});
        r["commit"]["id"] = commit.clone().into();
        r["app"]["id"] = "other".into();
    });
    let open = ["open", "--release", &format!("other/{release}")];
    scene.fails(3, &open, "no project on this computer is about this app");
    let text = scene.read("agent/rampe.toml");
    let text = text.replace("id = \"game\"", "id = \"other\"");
    scene.write("agent/rampe.toml", &text);
    scene.push("Main is another app now");
    scene.json(0, &["branches", "game"]);
    scene.fails(5, &open, "is about the app `game` and not `other`");
    assert!(!scene.path("home/Rampe").exists());
}

#[test]
fn opening_a_release_that_is_killed_before_a_step_loses_nothing() {
    opening_a_release_is_killed("before");
}

#[test]
fn opening_a_release_that_is_killed_after_a_step_loses_nothing() {
    opening_a_release_is_killed("after");
}

#[cfg(debug_assertions)]
#[test]
fn opening_a_release_that_is_killed_in_the_middle_loses_nothing() {
    opening_a_release_is_killed("middle");
}

fn opening_a_release_is_killed(kind: &str) {
    let mut step = 1;
    loop {
        let scene = Scene::new();
        let tree = scene.tree("look");
        scene.open("look", "true");
        scene.write(
            "agent/world.txt",
            "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\n",
        );
        scene.write("agent/deep/new.txt", "new\n");
        fs::remove_file(scene.path("agent/old.txt")).unwrap();
        scene.push("The release");
        let release = scene.release();
        let commit = scene.head("agent");
        scene.write("agent/world.txt", "half done\n");
        scene.push("Half done");
        let was_killed = scene.kill_at(step, kind, &["open", "--release", &release]);
        // Whatever it was in the middle of, the same command goes on.
        let opened = scene.open_release(&release, "true");
        assert_eq!(scene.head(&tree), commit, "{kind} {step}");
        assert_eq!(opened["changed"], serde_json::json!([]), "{kind} {step}");
        assert_eq!(opened["trouble"], Value::Null, "{kind} {step}");
        assert_eq!((&opened["own"], &opened["new"]), (&0.into(), &1.into()));
        assert_eq!(scene.read(&format!("{tree}/deep/new.txt")), "new\n");
        assert!(!scene.path(&format!("{tree}/old.txt")).exists());
        assert!(!scene.stage("look").exists(), "{kind} {step}");
        if !was_killed {
            assert!(step > 3, "{kind} was never killed");
            break;
        }
        step += 1;
    }
}

#[test]
fn a_release_without_a_build_is_answered_everywhere() {
    let scene = Scene::new();
    let release = scene.release();
    let name = format!("game/{release}");
    let way = format!("rampe project open --release {name}");
    for args in [
        &["run", "game"][..],
        &["run", "game", &release],
        &["run", "game", &release, "--fetch"],
        &["fetch", &release],
        &["build", &release],
    ] {
        let answer = answer(5, args, &mut scene.rampe(args));
        let message = answer["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("rampe project open --release"),
            "{args:?}: {message}"
        );
        assert!(!message.contains("expired"), "{message}");
    }
    let refused = scene.rampe(&["run", "game", &release]).output().unwrap();
    assert!(String::from_utf8_lossy(&refused.stderr).contains(&way));
    for args in [
        &["fetch", &release, "--source"][..],
        &["releases", "unpack", &release, "unpacked"],
    ] {
        let output = scene.rampe(args).output().unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && !errors.contains("panicked"),
            "{errors}"
        );
        assert!(!errors.contains("expired"), "{errors}");
    }
    for args in [
        &["releases", "verify"][..],
        &["releases", "pin", &release],
        &["storage", "show"],
        &["storage", "clean"],
        &["releases", "list"],
        &["releases", "show", &release],
    ] {
        let output = scene.rampe(args).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert!(
            !text.contains("expired") && !text.contains("not here"),
            "{args:?}: {text}"
        );
    }
    let exported = scene.path("exported");
    let export = ["releases", "export", &release, exported.to_str().unwrap()];
    answer(0, &export, &mut scene.rampe(&export));
    let mut files: Vec<_> = fs::read_dir(&exported)
        .unwrap()
        .map(|f| f.unwrap().file_name())
        .collect();
    files.sort();
    assert_eq!(files, ["release.json", "release.sig"]);
}

#[test]
fn cleanup_keeps_the_build_that_a_branch_needs() {
    let scene = Scene::new();
    let blobs = || fs::read_dir(scene.path("store/blobs")).unwrap().count();
    let clean = || {
        let cleaned = answer(0, &["clean"], &mut scene.rampe(&["storage", "clean"]));
        let all = cleaned["releases"].as_array().unwrap().clone();
        move |id: &str| {
            let one = all.iter().find(|r| r["release"] == id)?;
            let detail = one["detail"].as_str().or(one["reason"].as_str());
            Some((one["keep"] == true, detail.unwrap().to_owned()))
        }
    };
    let policy = [
        "storage",
        "policy",
        "--keep-newest",
        "1",
        "--keep-days",
        "0",
    ];
    answer(0, &policy, &mut scene.rampe(&policy));
    scene.write("agent/rampe.toml", &manifest(&library("bin/lib")));
    scene.push("The library");
    scene.git("agent", &["branch", "--quiet", "old"]);
    let first = scene.release();
    scene.write("agent/native/lib.txt", "engine two\n");
    scene.push("Native");
    let second = scene.release();
    assert_eq!(blobs(), 2);
    scene.git("agent", &["switch", "--quiet", "old"]);
    scene.write("agent/look.txt", "with the old engine\n");
    scene.push("Old");
    let old = scene.release();
    // The newest build stays, and the one that the newest release is opened with.
    let cleaned = clean();
    assert_eq!(cleaned(&first), Some((true, "needed".to_owned())));
    assert_eq!(cleaned(&second), Some((true, "newest".to_owned())));
    assert_eq!(cleaned(&old), None);
    assert_eq!(blobs(), 2);

    // A release without a note needs all of them.
    let note = format!("store/releases/local/game/{old}/checkout.json");
    let text = scene.read(&note);
    fs::remove_file(scene.path(&note)).unwrap();
    assert_eq!(clean()(&first), Some((true, "needed".to_owned())));
    scene.write(&note, &text);

    // Many without a build push none out, and the old one is needed no longer.
    scene.git("agent", &["switch", "--quiet", "look"]);
    for _ in 0..3 {
        scene.release();
    }
    let cleaned = clean();
    assert_eq!(cleaned(&second), Some((true, "newest".to_owned())));
    assert_eq!(cleaned(&first), Some((false, "old".to_owned())));
    assert_eq!(blobs(), 1);
    // Whoever publishes it again needs a new build.
    scene.git("agent", &["switch", "--quiet", "old"]);
    let plan = scene.publish_with(0, &["--dry-run"]);
    let why = plan["checkout_files"][0]["why"].as_str().unwrap();
    assert!(why.contains("have expired"), "{why}");

    // One that was built in another way is no other place for the same file.
    let third = scene.release();
    let text = scene.read("agent/rampe.toml");
    let other = "[\"sh\", \"-c\", \". ./build.sh; echo x > out/x\"]";
    let other = text.replace("[\"sh\", \"build.sh\"]", other);
    scene.write("agent/rampe.toml", &other);
    scene.push("Another way");
    let fourth = scene.release();
    scene.write("agent/rampe.toml", &text);
    scene.push("As before");
    scene.release();
    let cleaned = clean();
    assert_eq!(cleaned(&fourth), Some((true, "newest".to_owned())));
    assert_eq!(cleaned(&third), Some((true, "needed".to_owned())));
}

/// Ends with the test, also with a failed one.
struct Ends(std::process::Child);

impl Drop for Ends {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Shows the store to other computers. Returns where, and the link to trust it.
fn serve(scene: &Scene) -> (Ends, String, String) {
    use std::io::{BufRead, BufReader};
    let serve = ["serve", "--listen", "127.0.0.1:0"];
    let mut server =
        scene.rampe(&[&serve[..], &["--unauthenticated-for-development", "--json"]].concat());
    let mut server = Ends(server.stdout(Stdio::piped()).spawn().unwrap());
    let mut line = String::new();
    let mut lines = BufReader::new(server.0.stdout.take().unwrap());
    lines.read_line(&mut line).unwrap();
    let said: Value = serde_json::from_str(&line).unwrap();
    let url = said["listening"].as_str().unwrap().to_owned();
    let invite = ["server", "invite", "--url", &url, "--name", "lab"];
    let link = answer(0, &invite, &mut scene.rampe(&invite))["link"].clone();
    (server, url, link.as_str().unwrap().to_owned())
}

/// Two people have the same file for the same branch, whatever they had before.
#[test]
fn a_new_folder_gets_the_newest_file_that_fits() {
    let scene = Scene::new();
    let build =
        "mkdir -p out/bin; echo first > out/bin/lib; cp build.sh out/app; chmod +x out/app\n";
    scene.write("agent/build.sh", build);
    scene.write("agent/rampe.toml", &manifest(&library("bin/lib")));
    scene.push("The library");
    scene.git("agent", &["push", "--quiet", "origin", "look:main"]);
    let first = scene.release();
    let (server, _, link) = serve(&scene);
    let there = |code: i32, args: &[&str]| {
        let mut command = scene.rampe(args);
        answer(code, args, command.env("RAMPE_STORE", scene.path("person")))
    };
    let (url, dir) = (scene.path("game.git"), scene.path("trees"));
    let (url, dir) = (url.to_str().unwrap(), dir.to_str().unwrap());
    there(0, &["source", "add", &link, "--yes"]);
    there(0, &["sync"]);
    there(0, &["project", "add", url, "--dir", dir, "--yes"]);
    there(0, &["project", "open", "--release", &first]);
    assert_eq!(scene.read("trees/look/bin/lib"), "first\n");

    // The script isn't in `made_from`, so nothing but the release says that this one is another.
    scene.write("agent/build.sh", &build.replace("first", "second"));
    scene.push("Another script");
    let second = scene.publish_with(0, &["--build"]);
    let second = second["release"].as_str().unwrap();
    there(0, &["sync"]);
    // While nobody can be asked, one that is here is better than none. It says so.
    drop(server);
    let open = ["project", "open", "game", "main"];
    let opened = there(0, &open);
    assert_eq!(scene.read("trees/main/bin/lib"), "first\n");
    let remarks = opened["remarks"].to_string();
    assert!(remarks.contains("and not from lab/game/"), "{remarks}");
    assert!(remarks.contains(second), "{remarks}");
    // The same for the release itself, where the older one is in place.
    let release = ["project", "open", "--release", second];
    let opened = there(0, &release);
    assert_eq!(opened["done"], "moved");
    let remarks = opened["remarks"].to_string();
    assert!(remarks.contains("and not from lab/game/"), "{remarks}");

    // With the server the newest one comes, although the first is here.
    let (_server, _, link) = serve(&scene);
    there(0, &["source", "remove", "lab"]);
    there(0, &["source", "add", &link, "--yes"]);
    there(0, &["sync"]);
    fs::remove_file(scene.path("trees/main/bin/lib")).unwrap();
    let opened = there(0, &open);
    assert_eq!(opened["files"]["bin/lib"]["release"]["release"], second);
    assert_eq!(opened["remarks"], serde_json::json!([]));
    assert_eq!(scene.read("trees/main/bin/lib"), "second\n");
    there(0, &release);
    assert_eq!(scene.read("trees/look/bin/lib"), "second\n");
}

#[test]
fn a_branch_travels_to_another_computer() {
    use std::io::{Read, Write};
    let scene = Scene::new();
    scene.write("agent/rampe.toml", &manifest(&library("bin/lib")));
    scene.push("The library");
    let first = scene.release();
    scene.write("agent/world.txt", "other\n");
    scene.push("The world");
    let second = scene.release();

    let (_server, url, link) = serve(&scene);
    // The computer of a person who has the project.
    let there = |code: i32, args: &[&str]| {
        let mut command = scene.rampe(args);
        let store = scene.path("person");
        answer(
            code,
            args,
            command.env("RAMPE_STORE", store).env("DO", "cat bin/lib"),
        )
    };
    there(0, &["source", "add", &link, "--yes"]);
    let synced = there(0, &["sync"]);
    let new = synced["sources"][0]["new"].as_array().unwrap();
    let state = |id: &str| new.iter().find(|r| r["release"] == id).unwrap()["state"].clone();
    assert_eq!(state(&first), "available");
    assert_eq!(state(&second), "only-branch");
    let error = there(5, &["run", "game", "--fetch"]);
    let message = error["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("rampe project open --release"),
        "{message}"
    );
    assert_eq!(
        there(5, &["fetch", &second])["error"]["kind"],
        "unavailable"
    );
    let open = ["project", "open", "--release", &second];
    there(3, &open);
    let url_of_game = scene.path("game.git");
    let dir = scene.path("trees");
    let add = [
        "project",
        "add",
        url_of_game.to_str().unwrap(),
        "--dir",
        dir.to_str().unwrap(),
    ];
    there(0, &[&add[..], &["--yes"]].concat());
    // The compiled file is downloaded with the build of the first.
    let opened = there(0, &open);
    assert_eq!(
        opened["files"]["bin/lib"]["release"]["release"],
        first.as_str()
    );
    assert_eq!(opened["files"]["bin/lib"]["release"]["source"], "lab");
    // It doesn't count as expired, also after the next look.
    there(0, &["sync"]);
    assert_eq!(
        there(0, &["releases", "show", &second])["state"],
        "only-branch"
    );

    let address = url.trim_start_matches("http://");
    let mut stream = std::net::TcpStream::connect(address).unwrap();
    let ask = format!(
        "GET /releases/game/{second} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(ask.as_bytes()).unwrap();
    let mut page = String::new();
    stream.read_to_string(&mut page).unwrap();
    assert!(page.contains("Rampe opens it as the branch look"), "{page}");
    assert!(
        page.contains("rampe://release?") && !page.contains("expired"),
        "{page}"
    );
}

// Changes that are set aside

/// A file as somebody finds it: its name, whether it is a link or can be run, and what it has.
type Found = (PathBuf, char, Vec<u8>);

impl Scene {
    /// All files of a worktree but `.git`, whatever they are called.
    fn found(&self, dir: &str) -> Vec<Found> {
        fn list(top: &Path, dir: &Path, all: &mut Vec<Found>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(top).unwrap().to_owned();
                let meta = fs::symlink_metadata(&path).unwrap();
                if name == Path::new(".git") {
                    continue;
                }
                if meta.is_dir() {
                    list(top, &path, all);
                } else if meta.is_symlink() {
                    let to = fs::read_link(&path).unwrap();
                    all.push((name, 'l', to.into_os_string().into_encoded_bytes()));
                } else {
                    let kind = match meta.permissions().mode() & 0o100 {
                        0 => 'f',
                        _ => 'x',
                    };
                    all.push((name, kind, fs::read(&path).unwrap()));
                }
            }
        }
        let mut all = Vec::new();
        let top = self.path(dir);
        list(&top, &top, &mut all);
        all.sort();
        all
    }

    /// What is set aside of a branch, the newest first.
    fn aside(&self, branch: &str) -> Vec<Value> {
        let listed = self.json(0, &["aside", "game", branch]);
        let listed = listed["aside"].as_array().unwrap().clone();
        // Both ways to ask know the same.
        let status = self.json(0, &["status", "game"]);
        let trees = status["projects"][0]["worktrees"].as_array().unwrap();
        if let Some(tree) = trees.iter().find(|tree| tree["branch"] == branch) {
            assert_eq!(tree["aside"], Value::Array(listed.clone()));
        }
        listed
    }

    /// What Rampe names in the clone so that git keeps it.
    fn asides_in_clone(&self) -> Vec<String> {
        let args = [
            "for-each-ref",
            "--format=%(refname)",
            "refs/rampe/aside",
            "refs/rampe/changing",
        ];
        let refs = self.git("store/projects/game/repository", &args);
        refs.lines().map(str::to_owned).collect()
    }

    /// Nothing is left of a step that takes files out or brings them.
    #[track_caller]
    fn is_tidy(&self, branch: &str, context: &str) {
        let status = self.status(branch);
        assert_eq!(status["trouble"], Value::Null, "{context}");
        assert_eq!(status["kept"], serde_json::json!([]), "{context}");
        assert!(!self.stage(branch).exists(), "{context}");
        let changing = self.asides_in_clone();
        let changing = changing.iter().find(|name| name.contains("changing"));
        assert_eq!(changing, None, "{context}");
        let left = self.files("store/projects/game/trees");
        let left = left.iter().find(|(name, _)| name.contains("aside.index"));
        assert_eq!(left, None, "{context}");
    }
}

/// The names of the files, of a list in JSON.
fn paths(files: &Value) -> Vec<String> {
    let files = files.as_array().unwrap().iter();
    let name = |file: &Value| file["path"].as_str().unwrap().to_owned();
    let mut names: Vec<_> = files.map(name).collect();
    names.sort();
    names
}

/// Everything that somebody can do to files.
fn play_around(scene: &Scene, tree: &str) {
    let path = |name: &str| scene.path(&format!("{tree}/{name}"));
    scene.write(&format!("{tree}/world.txt"), "one\nmine\nthree\n");
    fs::set_permissions(path("build.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_file(path("old.txt")).unwrap();
    // A link where a file was, a file where a directory was, and the other way round.
    fs::remove_file(path("look.txt")).unwrap();
    symlink("world.txt", path("look.txt")).unwrap();
    symlink("nowhere/at all", path("link")).unwrap();
    fs::remove_dir_all(path("native")).unwrap();
    scene.write(&format!("{tree}/native"), "a file\n");
    fs::remove_file(path("tools/edit")).unwrap();
    scene.write(&format!("{tree}/tools/edit/one"), "a directory\n");
    scene.write(&format!("{tree}/empty"), "");
    fs::write(path("bytes"), [0, 255, 13, 10, 0]).unwrap();
    for name in [
        "-x",
        ":(top)y",
        "a \"b\"\tc\\d",
        "new\nline",
        " ends ",
        "*.txt",
        "ünï/çödé",
        "deep/er/file",
    ] {
        scene.write(&format!("{tree}/{name}"), "mine\n");
    }
}

#[test]
fn changes_go_aside_and_come_back() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    // Nothing is published, so git needs to know nobody. And nothing of the repository's is run.
    scene.know(Some("[commit]\ngpgSign = true\n[gpg]\nprogram = false\n"));
    scene.open("look", "true");
    let clean = scene.found(&tree);
    let head = scene.head(&tree);
    let set_aside = ["set-aside", "game", "look"];
    assert_eq!(scene.json(0, &set_aside)["done"], "unchanged");
    assert_eq!(scene.aside("look"), Vec::<Value>::new());
    let hooks = scene.path("store/projects/game/repository/hooks");
    fs::create_dir_all(&hooks).unwrap();
    for hook in [
        "reference-transaction",
        "post-index-change",
        "post-checkout",
    ] {
        let hook = hooks.join(hook);
        let script = format!("#!/bin/sh\ntouch '{}'\n", scene.path("hooked").display());
        fs::write(&hook, script).unwrap();
        fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
    }

    play_around(&scene, &tree);
    scene.write(&format!("{tree}/warm.cache"), "ignored\n");
    let mine = scene.found(&tree);
    let _ = fs::remove_file(scene.path("hooked"));
    let changed = scene.status("look")["changed"].clone();
    let _ = fs::remove_file(scene.path("hooked"));
    let words = "Lights, -m \"and\" more";
    let done = scene.json(0, &[&set_aside[..], &["-m", words]].concat());
    assert!(!scene.path("hooked").exists());
    assert_eq!(done["done"], "set-aside");
    assert_eq!(done["changed"], serde_json::json!([]));
    let aside = scene.aside("look");
    assert_eq!(aside.len(), 1);
    assert_eq!(aside[0], done["set_aside"]);
    assert_eq!(aside[0]["words"], words);
    assert_eq!(aside[0]["discarded"], Value::Null);
    assert_eq!(aside[0]["commits"], 0);
    assert_eq!(paths(&aside[0]["files"]), paths(&changed));
    // The folder is as if nobody had changed anything, but for what git ignores.
    let without = |mut files: Vec<Found>| {
        files.retain(|(name, _, _)| name != Path::new("warm.cache"));
        files
    };
    assert_eq!(without(scene.found(&tree)), clean);
    assert_eq!(scene.git(&tree, &["status", "--porcelain"]), "");
    assert_eq!(scene.head(&tree), head);
    assert_eq!(scene.status("look")["unsent"], 0);
    scene.is_tidy("look", "aside");
    // No branch has it, and nothing goes to the remote by itself.
    assert_eq!(scene.git(&tree, &["log", "--branches", "--grep=aside"]), "");
    assert_eq!(
        scene.json(0, &["send", "game", "look"])["done"],
        "unchanged"
    );

    let back = scene.json(0, &["bring-back", "game", "look"]);
    assert_eq!(
        (&back["done"], &back["changed"]),
        (&"back".into(), &changed)
    );
    assert_eq!(scene.found(&tree), mine);
    assert_eq!(scene.head(&tree), head);
    assert_eq!(scene.aside("look"), Vec::<Value>::new());
    assert_eq!(scene.asides_in_clone(), Vec::<String>::new());
    scene.is_tidy("look", "back");
    let words = "nothing is set aside for `look`";
    scene.fails(3, &["bring-back", "game", "look"], words);
}

#[test]
fn some_files_go_aside_and_the_others_stay() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    play_around(&scene, &tree);
    // One that is staged stays so.
    scene.git(&tree, &["add", "world.txt", "bytes", "deep/er/file"]);
    let staged = [
        "diff",
        "--cached",
        "--raw",
        "--no-abbrev",
        "world.txt",
        "bytes",
    ];
    let index = scene.git(&tree, &staged);
    let mine = scene.found(&tree);
    let set_aside = ["set-aside", "game", "look"];
    let error = scene.fails(
        2,
        &[&set_aside[..], &["nothing.txt"]].concat(),
        "nothing.txt",
    );
    assert!(error.contains("so nothing was done"), "{error}");
    scene.fails(
        2,
        &[&set_aside[..], &["../look/world.txt"]].concat(),
        "nothing was done",
    );
    assert_eq!(scene.found(&tree), mine);

    let some = [
        ":(top)y", "*.txt", "ünï", "deep", "old.txt", "native", "look.txt",
    ];
    let done = scene.json(0, &[&set_aside[..], &some].concat());
    let files = paths(&done["set_aside"]["files"]);
    let expected = [
        "*.txt",
        ":(top)y",
        "deep/er/file",
        "look.txt",
        "native",
        "native/lib.txt",
        "old.txt",
        "ünï/çödé",
    ];
    assert_eq!(files, expected);
    let is_one = |(name, _, _): &&Found| expected.iter().any(|one| name == Path::new(one));
    let others: Vec<_> = mine.iter().filter(|f| !is_one(f)).cloned().collect();
    let here = scene.found(&tree);
    let of_branch: Vec<_> = here.iter().filter(is_one).cloned().collect();
    let still: Vec<_> = here.iter().filter(|f| !is_one(f)).cloned().collect();
    assert_eq!(still, others);
    let names: Vec<_> = of_branch
        .iter()
        .map(|(name, _, _)| name.to_str().unwrap())
        .collect();
    assert_eq!(names, ["look.txt", "native/lib.txt", "old.txt"]);
    assert_eq!(scene.git(&tree, &staged), index);
    let status = scene.git(
        &tree,
        &["status", "--porcelain", "--", "deep", "old.txt", "native"],
    );
    assert_eq!(status, "");
    scene.is_tidy("look", "some");

    // The rest, and both again in the other order.
    let rest = scene.json(0, &["discard", "game", "look"]);
    assert_eq!(rest["done"], "discarded");
    assert_eq!(rest["changed"], serde_json::json!([]));
    let id = rest["set_aside"]["id"].as_str().unwrap();
    assert_eq!(scene.aside("look").len(), 2);
    // What was discarded comes only if somebody says so, or if there is nothing else.
    let back = scene.json(0, &["bring-back", "game", "look"]);
    assert_eq!(paths(&back["brought"]["files"]), expected);
    scene.json(0, &["bring-back", "game", "look", id]);
    assert_eq!(scene.found(&tree), mine);
    scene.is_tidy("look", "both");
}

#[test]
fn discarded_changes_can_come_back_for_two_weeks() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    let clone = "store/projects/game/repository";
    scene.open("look", "echo mine > world.txt; echo kept > look.txt");
    let discard = ["discard", "game", "look"];
    scene.json(0, &[&discard[..], &["world.txt"]].concat());
    let kept = scene.json(0, &["set-aside", "game", "look"])["set_aside"].clone();
    let kept_id = kept["id"].as_str().unwrap();
    assert_eq!(scene.git(&tree, &["status", "--porcelain"]), "");
    let all = scene.aside("look");
    let of = |id: &str| all.iter().find(|a| a["id"] == id).unwrap().clone();
    assert_eq!(of(kept_id), kept);
    let gone = all.iter().find(|a| a["id"] != kept_id).unwrap().clone();
    assert!(gone["discarded"].is_string());
    let output = scene.project(&["aside", "game"]).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("discarded") && text.contains("Gone after"),
        "{text}"
    );

    // Whatever git tidies up by itself, or somebody makes it.
    scene.git(clone, &["reflog", "expire", "--expire=now", "--all"]);
    scene.git(clone, &["gc", "--quiet", "--prune=now"]);
    scene.git(clone, &["pack-refs", "--all", "--prune"]);
    assert_eq!(scene.aside("look"), all);

    // Two weeks later. When it was is only in the message of the commit.
    let age = |aside: &Value, days: i64| {
        let commit = aside["commit"].as_str().unwrap();
        let message = scene.git(clone, &["log", "-1", "--format=%B", commit]);
        let then = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * days);
        let message = message.replace(aside["discarded"].as_str().unwrap(), &then.to_string());
        let (files, parent) = (format!("{commit}^{{tree}}"), format!("{commit}^"));
        let made = scene.git(
            clone,
            &["commit-tree", "-p", &parent, "-m", &message, &files],
        );
        let name = format!("refs/rampe/aside/{}", aside["id"].as_str().unwrap());
        scene.git(clone, &["update-ref", &name, &made]);
        made
    };
    age(&gone, 13);
    scene.json(0, &["send", "game", "look"]);
    assert_eq!(scene.aside("look").len(), 2);
    let old = age(&gone, 15);
    // Whichever command works on the folder next. But the clock can be wrong now, or have been then,
    // so nothing goes before it was too old for a day.
    let looks = "store/projects/game/aside-old.json";
    let id = gone["id"].as_str().unwrap();
    let seen = |hours: i64| {
        let then = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(hours);
        scene.write(looks, &serde_json::json!({id: then}).to_string());
    };
    let first_seen = || {
        let looks: Value = serde_json::from_str(&scene.read(looks)).unwrap();
        let first = looks[id].as_str().unwrap().parse::<jiff::Timestamp>();
        jiff::Timestamp::now().duration_since(first.unwrap())
    };
    let minute = jiff::SignedDuration::from_mins(1);
    scene.json(0, &["send", "game", "look"]);
    assert_eq!(scene.aside("look").len(), 2);
    assert!(first_seen() < minute);
    seen(23);
    scene.json(0, &["send", "game", "look"]);
    assert_eq!(scene.aside("look").len(), 2);
    assert!(first_seen() > minute);
    // The clock was wrong when somebody looked.
    seen(-1000);
    scene.json(0, &["send", "game", "look"]);
    assert_eq!(scene.aside("look").len(), 2);
    assert!(first_seen() < minute && first_seen() >= jiff::SignedDuration::ZERO);
    // It was wrong before, so it isn't too old any more. Then the day begins again.
    seen(25);
    age(&gone, 1);
    scene.json(0, &["send", "game", "look"]);
    assert_eq!(scene.aside("look").len(), 2);
    assert!(!scene.path(looks).exists());
    assert_eq!(age(&gone, 15).len(), old.len());
    seen(25);
    scene.json(0, &["send", "game", "look"]);
    assert_eq!(scene.aside("look"), std::slice::from_ref(&kept));
    assert!(!scene.path(looks).exists());
    scene.git(clone, &["gc", "--quiet", "--prune=now"]);
    let there = Command::new("git")
        .args(["cat-file", "-e", &old])
        .current_dir(scene.path(clone))
        .output();
    assert!(!there.unwrap().status.success(), "git still has it");

    // Something can also be discarded once it is set aside.
    let done = scene.json(0, &[&discard[..], &["--aside", &kept_id[..18]]].concat());
    assert_eq!(done["done"], "discarded");
    let all = scene.aside("look");
    assert_eq!(all.len(), 1);
    assert_eq!(
        (&all[0]["id"], &all[0]["discarded"]),
        (&kept_id.into(), &done["set_aside"]["discarded"])
    );
    scene.fails(
        3,
        &[&discard[..], &["--aside", "19"]].concat(),
        "nothing with the id `19`",
    );
    scene.json(0, &["bring-back", "game", "look", kept_id]);
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "kept\n");
}

#[test]
fn what_comes_back_is_merged_or_nothing_is_touched() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    let world = format!("{tree}/world.txt");
    scene.open("look", "true");
    scene.write(&world, "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\n");
    scene.write(&format!("{tree}/look.txt"), "mine\n");
    scene.json(0, &["set-aside", "game", "look"]);
    // The branch goes on, and so does the person, at other places of the same file.
    scene.write(
        "agent/world.txt",
        "one\ntwo\nthree\nFOUR\nfive\nsix\nseven\n",
    );
    scene.write("agent/new.cache.txt", "theirs\n");
    scene.push("Theirs");
    scene.json(0, &["get", "game", "look"]);
    scene.write(&world, "one\ntwo\nthree\nFOUR\nfive\nsix\nSEVEN\n");
    scene.write(&format!("{tree}/more.txt"), "more\n");
    let before = scene.found(&tree);
    // One of the files doesn't fit.
    scene.write(&format!("{tree}/look.txt"), "something else\n");
    let conflict = scene.found(&tree);
    let bring = ["bring-back", "game", "look"];
    let answer = scene.json(8, &bring);
    assert_eq!(answer["done"], "conflict");
    assert_eq!(answer["files"], serde_json::json!(["look.txt"]));
    assert_eq!(scene.found(&tree), conflict);
    assert_eq!(scene.aside("look").len(), 1);
    scene.is_tidy("look", "conflict");
    let text = scene.project(&bring).output().unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("send-aside game look"), "{text}");
    scene.json(0, &["discard", "game", "look", "look.txt"]);
    assert_eq!(scene.found(&tree), before);

    let kept = scene.aside("look");
    let kept = kept.iter().find(|a| a["discarded"].is_null()).unwrap();
    scene.json(0, &[&bring[..], &[kept["id"].as_str().unwrap()]].concat());
    assert_eq!(
        scene.read(&world),
        "ONE\ntwo\nthree\nFOUR\nfive\nsix\nSEVEN\n"
    );
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "mine\n");
    assert_eq!(scene.read(&format!("{tree}/more.txt")), "more\n");
    scene.json(0, &["send", "game", "look"]);

    // The branch was made anew and has nothing of what the changes were made on.
    scene.write(&format!("{tree}/more.txt"), "and more\n");
    scene.write(&format!("{tree}/fresh.txt"), "fresh\n");
    scene.json(0, &["set-aside", "game", "look"]);
    scene.git("agent", &["switch", "--quiet", "--orphan", "fresh"]);
    scene.git("agent", &["checkout", "--quiet", "main", "--", "."]);
    scene.git("agent", &["branch", "-M", "look"]);
    scene.push("From the start");
    scene.json(0, &["again", "game", "look"]);
    let answer = scene.json(8, &bring);
    // It changes a file that isn't there any more.
    assert_eq!(answer["files"], serde_json::json!(["more.txt"]));
    scene.write(&format!("{tree}/more.txt"), "more\n");
    let answer = scene.json(0, &bring);
    assert_eq!(scene.read(&format!("{tree}/more.txt")), "and more\n");
    assert_eq!(scene.read(&format!("{tree}/fresh.txt")), "fresh\n");
    assert_eq!(answer["changed"].as_array().unwrap().len(), 2);
    scene.is_tidy("look", "rewritten");
}

/// Somebody can have told git since to ignore what comes back, and has the same file already.
#[test]
fn what_git_ignores_by_now_is_named_and_not_written_over() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > notes.tmp");
    scene.json(0, &["set-aside", "game", "look"]);
    scene.write("agent/.gitignore", "out/\nbin/\n*.cache\n*.tmp\n");
    scene.push("Ignore more");
    scene.json(0, &["get", "game", "look"]);
    scene.write(&format!("{tree}/notes.tmp"), "precious\n");
    let bring = ["bring-back", "game", "look"];
    let error = scene.fails(8, &bring, "notes.tmp");
    assert!(error.contains("Nothing was changed"), "{error}");
    assert_eq!(scene.read(&format!("{tree}/notes.tmp")), "precious\n");
    assert_eq!(scene.aside("look").len(), 1);
    scene.is_tidy("look", "in the way");
    fs::remove_file(scene.path(&format!("{tree}/notes.tmp"))).unwrap();
    let back = scene.json(0, &bring);
    // Or it would go with the folder, and nobody would hear of it.
    assert_eq!(paths(&back["changed"]), ["notes.tmp"]);
    assert_eq!(scene.read(&format!("{tree}/notes.tmp")), "mine\n");
    assert_eq!(scene.json(0, &["send", "game", "look"])["files"], 1);
    let sent = scene.git("game.git", &["show", "rampe/look/1:notes.tmp"]);
    assert_eq!(sent, "mine");
}

#[test]
fn what_is_set_aside_can_be_sent_as_it_is() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    let old = scene.head(&tree);
    scene.write(&format!("{tree}/look.txt"), "mine\n");
    scene.json(0, &["set-aside", "game", "look", "-m", "Colder light"]);
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    scene.json(0, &["get", "game", "look"]);
    scene.write(&format!("{tree}/world.txt"), "going on\n");
    let before = (scene.found(&tree), scene.head(&tree), scene.status("look"));
    // Whoever git doesn't know can't send, and it stays.
    scene.know(None);
    let send = ["send-aside", "game", "look"];
    scene.fails(2, &send, "user.name");
    assert_eq!(scene.aside("look").len(), 1);
    scene.know(Some("[user]\nname = Person\nemail = person@example.com\n"));
    // Somebody else has the first number.
    let main = scene.git("game.git", &["rev-parse", "main"]);
    scene.git(
        "game.git",
        &["update-ref", "refs/heads/rampe/look/1", &main],
    );
    let sent = scene.json(0, &send);
    assert_eq!(sent["side"], "rampe/look/2");
    assert_eq!(scene.git("game.git", &["rev-parse", "rampe/look/1"]), main);
    let log = ["log", "-1", "--format=%an|%s|%b|%P", "rampe/look/2"];
    let log = scene.git("game.git", &log);
    assert!(
        log.starts_with("Person|Colder light|This was set aside at "),
        "{log}"
    );
    assert!(log.contains(&format!("|{old}")), "{log}");
    assert_eq!(
        scene.git("game.git", &["show", "rampe/look/2:look.txt"]),
        "mine"
    );
    assert_eq!(scene.aside("look"), Vec::<Value>::new());
    let mut after = scene.status("look");
    after["aside"] = before.2["aside"].clone();
    assert_eq!((scene.found(&tree), scene.head(&tree), after), before);

    // The folder sends to a number of its own.
    let folder = scene.json(0, &["send", "game", "look"]);
    assert_eq!(folder["side"], "rampe/look/3");
    // Whoever reads the newest first finds each when it was sent, whatever its number is.
    scene.write(&format!("{tree}/world.txt"), "and on\n");
    scene.json(0, &["discard", "game", "look"]);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    // Nobody pushes by accident what somebody has thrown away.
    scene.fails(3, &send, "that needs its id");
    let id = scene.aside("look")[0]["id"].clone();
    let by_id = [&send[..], &[id.as_str().unwrap(), "-m", "For another time"]].concat();
    let sent = scene.json(0, &by_id);
    assert_eq!(sent["side"], "rampe/look/4");
    let sort = [
        "for-each-ref",
        "--sort=-committerdate",
        "--format=%(refname:short)",
        "refs/heads/rampe",
    ];
    let newest = scene.git("game.git", &sort);
    assert_eq!(newest.lines().next(), Some("rampe/look/4"));

    // Files that git keeps for ever.
    let large = scene.path(&format!("{tree}/large.bin"));
    fs::File::create(&large)
        .unwrap()
        .set_len(50_000_001)
        .unwrap();
    scene.json(0, &["set-aside", "game", "look"]);
    scene.fails(2, &send, "large.bin");
    assert_eq!(scene.aside("look").len(), 1);
    scene.json(0, &[&send[..], &["--large"]].concat());
    // A remote that is away.
    scene.write(&format!("{tree}/world.txt"), "once more\n");
    scene.json(0, &["set-aside", "game", "look"]);
    fs::rename(scene.path("game.git"), scene.path("away")).unwrap();
    scene.json(9, &send);
    assert_eq!(scene.aside("look").len(), 1);
}

/// The same commands as before, but nothing is in the way of them.
#[test]
fn new_commits_come_although_there_are_changes() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > look.txt; echo mine > new.txt");
    let mine = scene.found(&tree);
    let get = ["get", "game", "look"];
    let get_aside = ["get", "game", "look", "--set-aside"];
    // Nothing comes, so nothing goes.
    let got = scene.json(0, &get_aside);
    assert_eq!(
        (&got["done"], &got["set_aside"]),
        (&"unchanged".into(), &Value::Null)
    );
    assert_eq!(scene.found(&tree), mine);
    scene.write("agent/look.txt", "theirs\n");
    scene.write("agent/new.txt", "theirs too\n");
    scene.push("Theirs");
    scene.fails(8, &get, "rampe project set-aside game look");
    let got = scene.json(0, &get_aside);
    assert_eq!(got["done"], "moved");
    assert_eq!(paths(&got["set_aside"]["files"]), ["look.txt", "new.txt"]);
    assert_eq!(scene.git(&tree, &["status", "--porcelain"]), "");
    assert_eq!(scene.head(&tree), scene.head("agent"));
    assert_eq!(scene.read(&format!("{tree}/new.txt")), "theirs too\n");
    scene.is_tidy("look", "moved");

    // Commits of the person that go together with the new ones stay on their side branch.
    scene.write(&format!("{tree}/mine.txt"), "sent\n");
    scene.json(0, &["send", "game", "look"]);
    scene.write(&format!("{tree}/mine.txt"), "played with\n");
    scene.write("agent/look.txt", "theirs again\n");
    scene.push("Theirs");
    let got = scene.json(0, &get_aside);
    assert_eq!(
        (&got["done"], &got["side"]),
        (&"merged".into(), &"rampe/look/1".into())
    );
    assert_eq!(scene.read(&format!("{tree}/mine.txt")), "sent\n");
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "theirs again\n");
    assert_eq!(scene.aside("look").len(), 2);

    // And if they don't, it goes on without them. One was sent, one was not.
    scene.write(&format!("{tree}/look.txt"), "sent\n");
    scene.json(0, &["send", "game", "look"]);
    let sent = scene.head(&tree);
    scene.write(&format!("{tree}/by-hand.txt"), "committed\n");
    scene.git(&tree, &["add", "--all"]);
    scene.git(&tree, &["commit", "--quiet", "-m", "By hand"]);
    scene.write(&format!("{tree}/look.txt"), "played with\n");
    scene.write("agent/look.txt", "theirs once more\n");
    scene.push("Theirs");
    scene.fails(8, &get, "Send them first");
    let got = scene.json(0, &get_aside);
    assert_eq!(
        (&got["done"], &got["side"]),
        (&"again".into(), &"rampe/look/2".into())
    );
    assert_eq!(got["before"], "rampe/look/1");
    assert_eq!(scene.head(&tree), scene.head("agent"));
    let aside = &got["set_aside"];
    assert_eq!(paths(&aside["files"]), ["by-hand.txt", "look.txt"]);
    assert_eq!(
        (&aside["commits"], &aside["base"]),
        (&1.into(), &sent.as_str().into())
    );
    // What was sent is where it was, and nobody finds a commit there that wasn't.
    assert_eq!(scene.git(&tree, &["rev-parse", "rampe/look/1"]), sent);
    let status = scene.status("look");
    assert_eq!((&status["unsent"], &status["own"]), (&0.into(), &0.into()));
    scene.is_tidy("look", "again");
    let id = aside["id"].as_str().unwrap();
    let bring = ["bring-back", "game", "look", id];
    assert_eq!(
        scene.json(8, &bring)["files"],
        serde_json::json!(["look.txt"])
    );
    let sent = scene.json(0, &["send-aside", "game", "look", id]);
    let side = sent["side"].as_str().unwrap();
    let log = ["log", "--format=%s", "-3", side];
    let log = scene.git("game.git", &log);
    assert!(log.contains("By hand"), "{log}");

    // Only commits, and the branch was made anew.
    scene.write(&format!("{tree}/by-hand.txt"), "once more\n");
    scene.git(&tree, &["add", "--all"]);
    scene.git(&tree, &["commit", "--quiet", "-m", "By hand again"]);
    let own = scene.head(&tree);
    scene.git("agent", &["reset", "--quiet", "--hard", "HEAD~2"]);
    scene.write("agent/another.txt", "theirs\n");
    scene.push("Another way");
    assert_eq!(scene.json(8, &get)["done"], "rewritten");
    let got = scene.json(0, &get_aside);
    assert_eq!(got["done"], "again");
    assert_eq!(scene.head(&tree), scene.head("agent"));
    assert_eq!(paths(&got["set_aside"]["files"]), ["by-hand.txt"]);
    let id = got["set_aside"]["id"].as_str().unwrap();
    // It is only the commit, so that is sent.
    let sent = scene.json(0, &["send-aside", "game", "look", id]);
    assert_eq!(sent["commit"], own);
}

/// Whatever keeps the new commits out leaves the changes in the folder.
#[test]
fn changes_stay_if_nothing_comes() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > look.txt; echo mine > new.txt");
    scene.write(&format!("{tree}/data.cache"), "precious\n");
    let mine = scene.found(&tree);
    scene.write("agent/look.txt", "theirs\n");
    scene.write("agent/world.txt", "a long text of theirs\n");
    scene.write("agent/data.cache", "theirs\n");
    scene.git("agent", &["add", "--force", "data.cache"]);
    scene.push("Theirs");
    let get = ["get", "game", "look", "--set-aside"];
    let plain = ["get", "game", "look"];
    let untouched = |context: &str| {
        assert_eq!(scene.found(&tree), mine, "{context}");
        if context == "update-ref" {
            // Then it can't be taken back either, before the next command.
            scene.fails(8, &plain, "not sent");
        }
        assert_eq!(scene.asides_in_clone(), Vec::<String>::new(), "{context}");
        scene.is_tidy("look", context);
    };
    scene.fails(8, &get, "data.cache");
    untouched("in the way");
    scene.git("agent", &["rm", "--quiet", "data.cache"]);
    scene.push("Without it");
    // A disk that is full once the files are written, or before the changes are in a commit.
    let full = "echo 'error: No space left on device' >&2; exit 128";
    for what in [
        "add",
        "write-tree",
        "commit-tree",
        "update-ref",
        "read-tree",
    ] {
        let failed = scene.with_git(what, full, &get);
        let words = String::from_utf8_lossy(&failed.stderr).into_owned();
        assert_eq!(failed.status.code(), Some(1), "{what}: {words}");
        untouched(what);
    }
    let cut_off = "\"$REAL\" \"$@\"; echo 'error: No space left on device' >&2; \
                   for one; do case $one in --work-tree=*) cd \"${one#*=}\";; esac; done; \
                   test -e world.txt && printf 'a long' > world.txt; exit 0";
    let failed = scene.with_git("read-tree", cut_off, &get);
    assert_eq!(failed.status.code(), Some(1));
    untouched("cut off");
    fs::rename(scene.path("game.git"), scene.path("away")).unwrap();
    scene.json(9, &get);
    untouched("no remote");
    fs::rename(scene.path("away"), scene.path("game.git")).unwrap();
    // Setting aside by itself is the same.
    for what in [
        "add",
        "write-tree",
        "commit-tree",
        "update-ref",
        "read-tree",
    ] {
        let failed = scene.with_git(what, full, &["set-aside", "game", "look"]);
        assert_eq!(failed.status.code(), Some(1), "{what}");
        untouched(what);
    }
    assert_eq!(scene.json(0, &get)["done"], "moved");

    // And bringing back.
    let clean = scene.found(&tree);
    scene.write(&format!("{tree}/look.txt"), "theirs\n");
    for what in [
        "add",
        "write-tree",
        "commit-tree",
        "update-ref",
        "read-tree",
    ] {
        scene.with_git(what, full, &["bring-back", "game", "look"]);
        assert_eq!(scene.found(&tree), clean, "{what}");
        assert_eq!(scene.json(0, &plain)["done"], "unchanged");
        assert_eq!(scene.aside("look").len(), 1, "{what}");
        scene.is_tidy("look", what);
    }
}

#[test]
fn a_release_opens_although_there_are_changes() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > look.txt");
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    let release = scene.release();
    let commit = scene.head("agent");
    scene.write("agent/look.txt", "half done\n");
    scene.push("Half done");
    let open = ["open", "--release", &release];
    scene.fails(8, &open, "rampe project set-aside game look");
    let aside = [&open[..], &["--set-aside"]].concat();
    let opened = scene.json(0, &aside);
    assert_eq!(opened["done"], "moved");
    assert_eq!(scene.head(&tree), commit);
    assert_eq!(paths(&opened["set_aside"]["files"]), ["look.txt"]);
    assert_eq!(scene.aside("look").len(), 1);
    let standing = scene.standing(&release);
    assert_eq!(standing["worktree"]["aside"], opened["aside"]);
    // The same release has nothing new, so whoever goes on in it is left alone.
    scene.write(&format!("{tree}/look.txt"), "going on\n");
    let opened = scene.json(0, &aside);
    assert_eq!(
        (&opened["done"], &opened["set_aside"]),
        (&"unchanged".into(), &Value::Null)
    );
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "going on\n");
    // Without a release there is nothing that could be in the way.
    let output = scene
        .project(&["open", "game", "look", "--set-aside"])
        .output();
    assert_eq!(output.unwrap().status.code(), Some(2));
    // Sent, and it doesn't go together with the next one.
    scene.json(0, &["send", "game", "look"]);
    let release = scene.release();
    let open = ["open", "--release", &release];
    assert_eq!(scene.json(8, &open)["done"], "conflict");
    let opened = scene.json(0, &[&open[..], &["--set-aside"]].concat());
    assert_eq!(
        (&opened["done"], &opened["side"]),
        (&"again".into(), &"rampe/look/2".into())
    );
    assert_eq!(opened["set_aside"], Value::Null);
    assert_eq!(scene.head(&tree), scene.head("agent"));
    assert_eq!(
        scene.git("game.git", &["show", "rampe/look/1:look.txt"]),
        "going on"
    );
}

#[test]
fn changes_dont_go_or_come_while_the_program_runs() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > look.txt");
    scene.json(0, &["set-aside", "game", "look"]);
    let id = scene.aside("look")[0]["id"].as_str().unwrap().to_owned();
    let gate = scene.path("gate");
    let script = format!(
        "echo more > new.txt; echo $$ > ../../../pid; while ! test -e '{}'; do sleep 0.05; done",
        gate.display()
    );
    let mut child = scene
        .project(&["open", "game", "look"])
        .env("DO", script)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    until("the program runs", || scene.path("home/pid").exists());
    let mine = scene.found(&tree);
    for args in [
        &["set-aside", "game", "look"][..],
        &["discard", "game", "look"],
        &["bring-back", "game", "look"],
        &["get", "game", "look", "--set-aside"],
    ] {
        scene.fails(8, args, "still open");
        assert_eq!(scene.found(&tree), mine);
    }
    // These change nothing in the folder.
    scene.json(0, &["discard", "game", "look", "--aside", &id]);
    scene.json(0, &["send-aside", "game", "look", &id]);
    fs::write(&gate, "").unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
    scene.json(0, &["set-aside", "game", "look"]);
}

#[test]
fn a_repository_inside_is_not_set_aside() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > look.txt; echo mine > world.txt");
    scene.json(0, &["set-aside", "game", "look", "world.txt"]);
    let inner = format!("{tree}/inner");
    scene.git(".", &["init", "--quiet", &inner]);
    scene.git(
        &inner,
        &["commit", "--quiet", "--allow-empty", "-m", "Inner"],
    );
    scene.write(&format!("{inner}/file"), "mine\n");
    let mine = scene.found(&tree);
    for args in [
        &["set-aside", "game", "look"][..],
        &["discard", "game", "look"],
        &["discard", "game", "look", "inner"],
        &["bring-back", "game", "look"],
    ] {
        scene.fails(8, args, "inner");
        assert_eq!(scene.found(&tree), mine);
    }
    // The other files are nobody's problem.
    let done = scene.json(0, &["discard", "game", "look", "look.txt"]);
    assert_eq!(done["done"], "discarded");
    assert_eq!(scene.read(&format!("{inner}/file")), "mine\n");
    scene.is_tidy("look", "inner");
}

#[test]
fn what_is_set_aside_goes_only_with_a_yes() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    let close = ["close", "game", "look"];
    scene.open("look", "echo mine > look.txt; echo mine > world.txt");
    scene.json(0, &["set-aside", "game", "look", "look.txt"]);
    scene.json(0, &["discard", "game", "look"]);
    assert_eq!(scene.git(&tree, &["status", "--porcelain"]), "");
    let error = scene.fails(8, &close, "look.txt");
    assert!(error.contains("With --yes it goes too"), "{error}");
    assert!(!error.contains("world.txt"), "{error}");
    let error = scene.fails(8, &["remove", "game"], "look.txt");
    assert!(error.contains("world.txt"), "{error}");
    assert_eq!(scene.aside("look").len(), 2);
    let closed = scene.json(0, &[&close[..], &["--yes"]].concat());
    assert_eq!(closed["aside"].as_array().unwrap().len(), 1);
    // What was discarded has its two weeks, also without the folder.
    assert!(!scene.path(&tree).exists());
    let all = scene.json(0, &["aside", "game"])["aside"].clone();
    assert_eq!(paths(&all[0]["files"]), ["world.txt"]);
    assert_eq!(all.as_array().unwrap().len(), 1);
    scene.fails(8, &["remove", "game"], "world.txt");
    // And comes back into a new one.
    scene.open("look", "true");
    scene.json(0, &["bring-back", "game", "look"]);
    assert_eq!(scene.read(&format!("{tree}/world.txt")), "mine\n");
    scene.json(0, &["discard", "game", "look"]);
    scene.json(0, &["close", "game", "look"]);
    scene.json(0, &["remove", "game", "--yes"]);
    assert!(!scene.path("store/projects/game").exists());
}

/// Two windows, or a window and a terminal.
#[test]
fn two_rampes_set_aside_once() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    play_around(&scene, &tree);
    let mine = scene.found(&tree);
    for args in [
        ["set-aside", "game", "look"],
        ["bring-back", "game", "look"],
    ] {
        let start = || {
            let mut command = scene.project(&args);
            command
                .arg("--json")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            command.spawn().unwrap()
        };
        let all = [start(), start(), start()].map(|child| child.wait_with_output().unwrap());
        let done = all.iter().filter(|output| {
            let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
            answer["done"] == "set-aside" || answer["done"] == "back"
        });
        assert_eq!(done.count(), 1, "{args:?}: {all:?}");
        scene.is_tidy("look", args[0]);
        let expected = usize::from(args[0] == "set-aside");
        assert_eq!(scene.aside("look").len(), expected);
    }
    assert_eq!(scene.found(&tree), mine);
}

/// The same scene again and again, which is a lot faster than to make it each time.
struct Again {
    scene: Scene,
    copy: tempfile::TempDir,
}

impl Again {
    fn new(scene: Scene) -> Self {
        let copy = tempfile::tempdir().unwrap();
        copy_all(scene.dir.path(), copy.path());
        Again { scene, copy }
    }

    fn begin(&self) -> &Scene {
        for entry in fs::read_dir(self.scene.dir.path()).unwrap() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => fs::remove_dir_all(path).unwrap(),
                false => fs::remove_file(path).unwrap(),
            }
        }
        copy_all(self.copy.path(), self.scene.dir.path());
        &self.scene
    }
}

/// With the times, which git goes by.
fn copy_all(from: &Path, to: &Path) {
    let from = from.join(".");
    let copied = Command::new("cp").arg("-Rp").arg(from).arg(to).status();
    assert!(copied.unwrap().success());
}

/// What somebody does to a folder, and the command that is killed then.
fn before_a_kill(what: &str) -> (Scene, Vec<String>) {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    if what == "again" {
        scene.write(&format!("{tree}/sent.txt"), "sent\n");
        scene.json(0, &["send", "game", "look"]);
        scene.write(&format!("{tree}/by-hand.txt"), "never sent\n");
        scene.git(&tree, &["add", "--all"]);
        scene.git(&tree, &["commit", "--quiet", "-m", "By hand"]);
    }
    play_around(&scene, &tree);
    if ["get", "again", "release", "back"].contains(&what) {
        scene.write("agent/sent.txt", "theirs\n");
        scene.write("agent/theirs/new.txt", "theirs\n");
        scene.write("agent/native/lib.txt", "engine one\n");
        let build = scene.read("agent/build.sh") + "echo more\n";
        scene.write("agent/build.sh", &build);
        scene.push("Theirs");
    }
    let mut release = String::new();
    match what {
        "release" => release = scene.release(),
        "back" => {
            scene.json(0, &["get", "game", "look", "--set-aside"]);
            // Something of their own, at another place.
            scene.write(&format!("{tree}/more.txt"), "more\n");
        }
        "send" => {
            scene.json(0, &["set-aside", "game", "look"]);
        }
        _ => {}
    }
    let args = match what {
        "aside" => &["set-aside", "game", "look"][..],
        "some" => &[
            "discard",
            "game",
            "look",
            "native",
            "world.txt",
            "deep",
            "new\nline",
            "old.txt",
        ],
        "back" => &["bring-back", "game", "look"],
        "send" => &["send-aside", "game", "look"],
        "release" => &["open", "--release", &release, "--set-aside"],
        _ => &["get", "game", "look", "--set-aside"],
    };
    let args = args.iter().map(|arg| (*arg).to_owned()).collect();
    (scene, args)
}

/// All that there is to compare after a command, whatever happened on the way.
fn after_a_kill(scene: &Scene, context: &str) -> Value {
    let tree = scene.tree("look");
    scene.is_tidy("look", context);
    let status = scene.git(&tree, &["status", "--porcelain", "--branch"]);
    let files = scene.found(&tree);
    let sides = scene.remote().into_iter().map(|(name, _)| name);
    let sides: Vec<_> = sides.collect();
    let aside = scene.aside("look");
    let of_aside: Vec<_> = aside
        .iter()
        .map(|a| {
            let tree = format!("{}^{{tree}}", a["commit"].as_str().unwrap());
            let tree = scene.git("store/projects/game/repository", &["rev-parse", &tree]);
            (
                paths(&a["files"]),
                a["commits"].clone(),
                a["discarded"].is_null(),
                tree,
            )
        })
        .collect();
    let refs = scene.asides_in_clone().len();
    let side = scene.git(
        &tree,
        &[
            "for-each-ref",
            "--format=%(refname) %(tree)",
            "refs/heads/rampe",
        ],
    );
    serde_json::json!([status, files, sides, of_aside, refs, side])
}

/// Kills a command at each step, gives it again, and compares with one that nobody has killed.
fn going_aside_is_killed(what: &str) {
    let (scene, args) = before_a_kill(what);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    scene.json(0, &args);
    let expected = after_a_kill(&scene, what);
    std::thread::scope(|scope| {
        for kind in ["before", "after", "middle"] {
            // Sending changes no files.
            if (what, kind) == ("send", "middle") {
                continue;
            }
            let expected = &expected;
            scope.spawn(move || {
                let (scene, args) = before_a_kill(what);
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let again = Again::new(scene);
                for step in 1.. {
                    assert!(step < 200, "{what} never ends");
                    let scene = again.begin();
                    if !scene.kill_at(step, kind, &args) {
                        assert!(step > 3, "{what} was hardly killed {kind} something");
                        break;
                    }
                    let context = format!("{what}, killed {kind} step {step}");
                    let output = scene.project(&args).arg("--json").output().unwrap();
                    let said = String::from_utf8_lossy(&output.stdout).into_owned();
                    // It can have been done already, and only nobody was told.
                    let is_done = output.status.success()
                        || matches!(what, "back" | "send") && said.contains("nothing is set aside")
                        || what == "some" && said.contains("nothing was changed in");
                    assert!(is_done, "{context}: {said}");
                    let after = after_a_kill(scene, &context);
                    assert_eq!(&after, expected, "{context}");
                }
            });
        }
    });
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn setting_aside_that_is_killed_loses_nothing() {
    going_aside_is_killed("aside");
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn discarding_some_that_is_killed_loses_nothing() {
    going_aside_is_killed("some");
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn bringing_back_that_is_killed_loses_nothing() {
    going_aside_is_killed("back");
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn getting_and_setting_aside_that_is_killed_loses_nothing() {
    going_aside_is_killed("get");
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn starting_again_and_setting_aside_that_is_killed_loses_nothing() {
    going_aside_is_killed("again");
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn opening_a_release_and_setting_aside_that_is_killed_loses_nothing() {
    going_aside_is_killed("release");
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn sending_what_is_aside_that_is_killed_loses_nothing() {
    going_aside_is_killed("send");
}

/// Somebody goes on in the folder and doesn't give the same command again.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn after_an_interruption_another_command_goes_on() {
    for (point, file) in [
        ("named", ""),
        ("planned", ""),
        ("traded", "world.txt"),
        ("changed", ""),
    ] {
        let scene = Scene::new();
        let tree = scene.tree("look");
        scene.open("look", "true");
        play_around(&scene, &tree);
        let mine = scene.found(&tree);
        let changed = scene.status("look")["changed"].as_array().unwrap().len();
        scene.kill_when(point, file, &["set-aside", "game", "look"]);
        scene.write(&format!("{tree}/later.txt"), "later\n");
        let sent = scene.json(0, &["send", "game", "look"]);
        scene.is_tidy("look", point);
        if point == "named" {
            // Nothing had changed yet, so all of it was sent.
            assert_eq!(scene.aside("look"), Vec::<Value>::new());
            assert_eq!(sent["files"], changed + 1);
            continue;
        }
        let remarks = sent["remarks"].to_string();
        assert!(
            remarks.contains("setting your changes aside was interrupted"),
            "{remarks}"
        );
        assert_eq!(sent["files"], 1);
        assert_eq!(scene.aside("look").len(), 1, "{point}");
        scene.kill_when(point, file, &["bring-back", "game", "look"]);
        // Closing it asks for what is in it, wherever that is by now.
        scene.fails(8, &["close", "game", "look"], "world.txt");
        scene.json(0, &["get", "game", "look"]);
        let mut expected = mine.clone();
        expected.push(("later.txt".into(), 'f', b"later\n".to_vec()));
        expected.sort();
        assert_eq!(scene.found(&tree), expected, "{point}");
        assert_eq!(scene.aside("look"), Vec::<Value>::new());
    }
}

/// An editor saves while the files go or come.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn what_is_saved_while_changes_go_or_come_is_not_lost() {
    let old = "one\ntwo\nthree\nfour\nfive\nsix\nseven\n";
    let mine = old.replace("one", "ONE");
    let set_aside = ["set-aside", "game", "look"];
    let bring_back = ["bring-back", "game", "look"];
    for point in ["named", "planned", "before", "traded", "after"] {
        let scene = Scene::new();
        let tree = scene.tree("look");
        let world = format!("{tree}/world.txt");
        scene.open("look", "true");
        scene.write(&world, &mine);
        scene.write(&format!("{tree}/new.txt"), "mine\n");
        let save = format!(
            "test -e once || {{ : > once; echo late >> '{}'; }}",
            scene.path(&world).display()
        );
        let is_early = point == "named";
        let file = match point {
            "named" | "planned" => "",
            _ => "world.txt",
        };
        let done = scene.at_point(point, file, &save, &set_aside);
        let said = String::from_utf8_lossy(&done.stdout).into_owned();
        assert!(scene.path("agent/once").exists(), "{point}");
        fs::remove_file(scene.path("agent/once")).unwrap();
        if is_early {
            assert_eq!(done.status.code(), Some(8), "{point}: {said}");
            assert!(
                said.contains("somebody has just changed something"),
                "{said}"
            );
            assert_eq!(scene.read(&world), format!("{mine}late\n"));
            assert_eq!(scene.asides_in_clone(), Vec::<String>::new());
            scene.is_tidy("look", point);
            continue;
        }
        assert_eq!(done.status.code(), Some(0), "{point}: {said}");
        assert_eq!(scene.read(&world), format!("{old}late\n"), "{point}");
        assert_eq!(scene.aside("look").len(), 1);
        scene.json(0, &["send", "game", "look"]);
        let save = save.replace("late", "later");
        let done = scene.at_point(point, file, &save, &bring_back);
        let said = String::from_utf8_lossy(&done.stdout).into_owned();
        assert_eq!(done.status.code(), Some(0), "{point}: {said}");
        assert_eq!(
            scene.read(&world),
            format!("{mine}late\nlater\n"),
            "{point}"
        );
        scene.is_tidy("look", point);
    }
    // A new file that goes, and somebody saves into it.
    for point in ["before", "after"] {
        let scene = Scene::new();
        let tree = scene.tree("look");
        scene.open("look", "echo mine > new.txt");
        let save = format!(
            "test -e once || {{ : > once; echo late >> '{}'; }}",
            scene.path(&format!("{tree}/new.txt")).display()
        );
        let done = scene.at_point(point, "new.txt", &save, &set_aside);
        assert_eq!(done.status.code(), Some(0), "{point}");
        let folder = scene.files("home/Rampe/game");
        let is_late = |(_, text): &&(String, String)| text.contains("late\n");
        let late: Vec<_> = folder.iter().filter(is_late).collect();
        assert_eq!(late.len(), 1, "{point}: {folder:?}");
        assert_eq!(scene.aside("look").len(), 1);
        // The branch has nothing to do with it.
        let output = scene.project(&["status", "game", "look"]).output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let is_next_to_it = late[0].0.contains("(kept)");
        assert_eq!(text.contains("could not stay"), is_next_to_it, "{text}");
        assert!(!text.contains("the branch and you have"), "{text}");
    }
}

/// Upper and lower case, on both kinds of disks.
#[test]
fn names_in_another_case_go_aside_and_come_back() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    let path = |name: &str| scene.path(&format!("{tree}/{name}"));
    scene.open("look", "true");
    fs::rename(path("look.txt"), path("between")).unwrap();
    fs::rename(path("between"), path("Look.txt")).unwrap();
    fs::rename(path("native"), path("between")).unwrap();
    fs::rename(path("between"), path("Native")).unwrap();
    scene.write(&format!("{tree}/World.txt"), "one\nWORLD\n");
    let mine = scene.found(&tree);
    scene.json(0, &["set-aside", "game", "look"]);
    assert_eq!(scene.git(&tree, &["status", "--porcelain"]), "");
    let names: Vec<_> = scene
        .found(&tree)
        .into_iter()
        .map(|(name, _, _)| name)
        .collect();
    assert!(names.contains(&"look.txt".into()), "{names:?}");
    assert!(names.contains(&"world.txt".into()), "{names:?}");
    // A directory keeps its name where git can't tell the two apart either.
    let native = match folds(&scene) {
        true => "Native/lib.txt",
        false => "native/lib.txt",
    };
    assert!(names.contains(&native.into()), "{names:?}");
    scene.json(0, &["bring-back", "game", "look"]);
    assert_eq!(scene.found(&tree), mine);
    // One half of a name in another case is nothing by itself where both are one file.
    let one = scene.json(0, &["discard", "game", "look", "Look.txt"]);
    let expected = match folds(&scene) {
        true => &["Look.txt", "look.txt"][..],
        false => &["Look.txt"],
    };
    assert_eq!(paths(&one["set_aside"]["files"]), expected);
    let id = one["set_aside"]["id"].as_str().unwrap();
    scene.json(0, &["bring-back", "game", "look", id]);
    assert_eq!(scene.found(&tree), mine);
    scene.is_tidy("look", "case");
}

/// What an older Rampe has written knows nothing of all this.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn the_clone_of_an_older_rampe_goes_on() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    scene.kill_when("traded", "look.txt", &["get", "game", "look"]);
    let trees = scene.path("store/projects/game/trees");
    let record = fs::read_dir(trees).unwrap().next().unwrap().unwrap();
    let record = record.path().join("tree.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    assert!(value.as_object_mut().unwrap().remove("going").is_some());
    for name in ["head", "changes"] {
        let moving = value["moving"].as_object_mut().unwrap();
        assert!(moving.remove(name).is_some());
    }
    fs::write(&record, value.to_string()).unwrap();
    scene.json(0, &["get", "game", "look"]);
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "theirs\n");
    scene.write(&format!("{tree}/look.txt"), "mine\n");
    scene.json(0, &["set-aside", "game", "look"]);
    scene.json(0, &["bring-back", "game", "look"]);
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "mine\n");
}

/// Closing that is interrupted goes on with what somebody has agreed to, and with nothing else.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn what_is_set_aside_goes_once_the_folder_is_gone() {
    for point in ["closing", "away", "closed"] {
        let scene = Scene::new();
        scene.open("look", "echo mine > look.txt");
        scene.json(0, &["set-aside", "game", "look"]);
        let close = ["close", "game", "look"];
        scene.kill_when(point, "", &[&close[..], &["--yes"]].concat());
        if point != "closed" {
            // The folder is still there, or comes back, so somebody is asked again.
            assert_eq!(scene.aside("look").len(), 1);
            scene.fails(8, &close, "look.txt");
            continue;
        }
        let _ = scene.project(&close).output().unwrap();
        assert!(!scene.path(&scene.tree("look")).exists(), "{point}");
        assert_eq!(scene.asides_in_clone(), Vec::<String>::new(), "{point}");
        scene.open("look", "true");
        assert_eq!(scene.aside("look"), Vec::<Value>::new());
    }
}

/// Ctrl-C, before and after it is too late.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn whoever_stops_in_time_has_the_changes_in_the_folder() {
    let stop = "kill -INT $PPID; sleep 0.2";
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > look.txt");
    let mine = scene.found(&tree);
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    let get = ["get", "game", "look", "--set-aside"];
    for args in [&get[..], &["discard", "game", "look"]] {
        for point in ["named", "locked"] {
            let output = scene.at_point(point, "", stop, args);
            let said = String::from_utf8_lossy(&output.stdout).into_owned();
            assert!(said.contains("stopped before it was done"), "{said}");
            assert_eq!(scene.found(&tree), mine);
            assert_eq!(scene.asides_in_clone(), Vec::<String>::new());
            scene.is_tidy("look", point);
        }
    }
    let output = scene.at_point("traded", "look.txt", stop, &get);
    let said: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{said}");
    assert_eq!(said["done"], "moved");
    assert_eq!(paths(&said["set_aside"]["files"]), ["look.txt"]);
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "theirs\n");
}

/// While somebody's file makes room for the new one, there is always one of the two. Otherwise
/// whoever commits by hand after an interruption deletes a file that they never touched.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn no_file_is_missing_while_it_changes() {
    for link in [false, true] {
        for step in 1.. {
            let scene = Scene::new();
            let tree = scene.tree("look");
            let look = format!("{tree}/look.txt");
            scene.open("look", "true");
            scene.write("agent/look.txt", "theirs\n");
            scene.write("agent/world.txt", "theirs\n");
            scene.push("Theirs");
            let get = ["get", "game", "look"];
            scene.kill_when("planned", "", &get);
            // Nobody can merge that.
            if link {
                fs::remove_file(scene.path(&look)).unwrap();
                symlink("mine", scene.path(&look)).unwrap();
            } else {
                scene.write(&look, "mine\n");
            }
            let was_killed = scene.kill_at(step, "middle", &get);
            let names = scene.found(&tree);
            let is_there = names
                .iter()
                .any(|(name, _, _)| name == Path::new("look.txt"));
            assert!(is_there, "step {step}");
            scene.json(0, &get);
            assert_eq!(scene.read(&look), "theirs\n");
            let kept = scene.found(&scene.kept("look"));
            assert_eq!(kept.len(), 1, "step {step}");
            if !was_killed {
                assert!(step > 3);
                break;
            }
        }
    }
}

/// Some files are not in the folder as they are in git: their line ends, or what a filter such as
/// that of LFS makes of them. The rules are those of the commit that comes, also if they came with
/// it.
#[test]
fn files_that_git_writes_in_another_way_go_aside_and_come_back() {
    let filter =
        "[filter \"swap\"]\nclean = tr a-z n-za-m\nsmudge = tr a-z n-za-m\nrequired = true\n";
    let auto = "[core]\nautocrlf = true\n";
    let bat = ("a\r\nb\r\n", "a\r\nmine\r\n");
    std::thread::scope(|scope| {
        for (name, (before, after), config) in [
            ("run.bat", bat, ""),
            ("deep/run.bat", bat, ""),
            ("large.data", ("abc\n", "mine\n"), filter),
            ("one.id", ("$Id$\nabc\n", "$Id$\nmine\n"), ""),
            ("text.txt", bat, auto),
        ] {
            scope.spawn(move || {
                for is_new in [true, false] {
                    // The rules are in the branch, come with the next commits, or are the person's.
                    for whose in ["branch", "next", "person"] {
                        if !["text.txt", "deep/run.bat"].contains(&name) || whose == "branch" {
                            written_in_another_way(name, [before, after], config, is_new, whose);
                        }
                    }
                }
            });
        }
    });
}

fn written_in_another_way(
    name: &str,
    [before, after]: [&str; 2],
    config: &str,
    is_new: bool,
    whose: &str,
) {
    let context = format!("{name}, new: {is_new}, {whose}");
    let rules = "tools/* -text\n*.bat text eol=crlf\n*.data filter=swap\n*.id ident\n";
    let person = "[user]\nname = Person\nemail = person@example.com\n";
    let scene = Scene::new();
    let tree = scene.tree("look");
    let file = format!("{tree}/{name}");
    scene.know(Some(&format!("{person}{config}")));
    // The agent has the same filter, but its git doesn't know that of the person.
    for line in ["clean", "smudge"] {
        let key = format!("filter.swap.{line}");
        scene.git("agent", &["config", &key, "tr a-z n-za-m"]);
    }
    if whose == "branch" {
        scene.write("agent/.gitattributes", rules);
    }
    if !is_new {
        scene.write(&format!("agent/{name}"), before);
    }
    scene.write("agent/round.txt", "one\n");
    scene.push("Files");
    scene.open("look", "true");
    if whose == "person" {
        scene.write(&format!("{tree}/.gitattributes"), rules);
    }
    scene.write(&file, after);
    // As the person's own git sees it.
    let status = || {
        let output = Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(scene.path(&tree))
            .env("GIT_CONFIG_GLOBAL", scene.path("home/.gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    let mine = status();
    for command in ["set-aside", "discard"] {
        let gone = scene.json(0, &[command, "game", "look"]);
        assert!(gone["set_aside"].is_object(), "{context}: {gone}");
        assert_eq!(status(), "", "{context}");
        assert_eq!(scene.path(&file).exists(), !is_new, "{context}");
        let back = scene.json(0, &["bring-back", "game", "look"]);
        assert_eq!(back["done"], "back", "{context}: {back}");
        assert_eq!(status(), mine, "{context}");
        // What git writes for an `ident` has the hash of the file in it.
        let text = scene.read(&file);
        let is_it = text == after || (name == "one.id" && text.ends_with("$\nmine\n"));
        assert!(is_it, "{context}: {text}");
    }
    // The next commits have such a file too, and maybe the rules for it.
    if whose == "next" {
        scene.write("agent/.gitattributes", rules);
    }
    for (round, args) in [("two", &["--set-aside"][..]), ("three", &[])] {
        scene.write(&format!("agent/{name}"), &before.replace('a', round));
        scene.push("Next");
        let got = scene.json(0, &[&["get", "game", "look"], args].concat());
        assert_eq!(got["done"], "moved", "{context}: {got}");
        assert_eq!(status(), "", "{context}");
        scene.is_tidy("look", &context);
    }
}

/// The error of a command, and what it says is set aside.
#[track_caller]
fn failed_with_aside(scene: &Scene, code: i32, args: &[&str]) -> (String, Value) {
    let said = scene.json(code, args);
    let message = said["error"]["message"].as_str().unwrap().to_owned();
    (message, said["set_aside"].clone())
}

/// What can be known from the commit is known before anything goes aside.
#[test]
fn nothing_goes_aside_for_a_release_that_cant_be_opened() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.write("agent/rampe.toml", &manifest(&library("bin/lib")));
    scene.push("The library");
    let first = scene.release();
    scene.open_release(&first, "true");
    // No release was made from this.
    scene.write(&format!("{tree}/native/lib.txt"), "engine of mine\n");
    scene.json(0, &["send", "game", "look"]);
    scene.write(&format!("{tree}/world.txt"), "mine\n");
    let refused = |context: &str, words: &str| {
        let release = scene.release();
        let before = (
            scene.found(&tree),
            scene.head(&tree),
            scene.status("look")["side"].clone(),
        );
        let open = ["open", "--release", &release, "--set-aside"];
        for _ in 0..2 {
            let (message, aside) = failed_with_aside(&scene, 5, &open);
            assert!(message.contains(words), "{context}: {message}");
            assert!(
                message.contains("Nothing was changed in the folder"),
                "{message}"
            );
            assert_eq!(aside, Value::Null, "{context}");
        }
        let after = (
            scene.found(&tree),
            scene.head(&tree),
            scene.status("look")["side"].clone(),
        );
        assert_eq!(after, before, "{context}");
        assert_eq!(scene.asides_in_clone(), Vec::<String>::new(), "{context}");
        scene.is_tidy("look", context);
        release
    };
    scene.write("agent/look.txt", "next\n");
    scene.push("The next round");
    let release = refused("compiled", "no release has one that fits");
    // Whoever says so opens it all the same.
    let open = ["open", "--release", &release, "--set-aside", "--anyway"];
    let opened = scene.json(0, &open);
    assert_eq!(opened["done"], "merged");
    assert_eq!(paths(&opened["set_aside"]["files"]), ["world.txt"]);
    let id = opened["set_aside"]["id"].as_str().unwrap();
    scene.json(0, &["bring-back", "game", "look", id]);

    scene.write("agent/rampe.toml", &manifest(""));
    fs::remove_file(scene.path("agent/tools/edit")).unwrap();
    scene.push("Without the program");
    refused("missing", "isn't there");
    scene.write("agent/tools/edit", EDIT);
    scene.push("Not to be run");
    refused("mode", "is not executable");
    let gone = manifest("").replace("[checkout]", "[checkouts]");
    scene.write("agent/rampe.toml", &gone);
    fs::set_permissions(
        scene.path("agent/tools/edit"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    scene.git("agent", &["add", "--all"]);

    // The program can also be there without being in the commit: behind a link, or made by hand.
    scene.write("agent/rampe.toml", &manifest(""));
    fs::rename(scene.path("agent/tools"), scene.path("agent/programs")).unwrap();
    symlink("programs", scene.path("agent/tools")).unwrap();
    scene.push("Behind a link");
    let release = scene.release();
    let opened = scene.json(0, &["open", "--release", &release, "--set-aside"]);
    assert_eq!(paths(&opened["set_aside"]["files"]), ["world.txt"]);
}

/// The rest is only known once the folder is at the release.
#[test]
fn whoever_cant_open_hears_what_is_set_aside() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    let world = format!("{tree}/world.txt");
    scene.open("look", "true");
    scene.write(&world, "mine\n");
    scene.write("agent/tools/edit", "#!/no/such/program\n");
    scene.push("Nothing can start this");
    let release = scene.release();
    let open = ["open", "--release", &release, "--set-aside"];
    let one = ["open", "game", "look"];
    // Also whoever tries again, and only opens the branch.
    for args in [&open[..], &open, &open[..3], &one] {
        let code = scene.project(args).output().unwrap().status.code().unwrap();
        let (message, aside) = failed_with_aside(&scene, code, args);
        let all = scene.aside("look");
        assert_eq!(all, std::slice::from_ref(&aside), "{message}");
        assert_eq!(paths(&aside["files"]), ["world.txt"]);
        let id = aside["id"].as_str().unwrap();
        let words =
            format!("not in the folder now: world.txt. `rampe project bring-back game look {id}`");
        assert_eq!(message.matches(&words).count(), 1, "{message}");
        let output = scene.project(args).output().unwrap();
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(said.contains(&words), "{said}");
    }
    // Sent, and it doesn't go together with the next one.
    let id = scene.aside("look")[0]["id"].clone();
    scene.json(0, &["bring-back", "game", "look", id.as_str().unwrap()]);
    scene.json(0, &["send", "game", "look"]);
    scene.write("agent/world.txt", "theirs\n");
    scene.push("Theirs");
    scene.write(&format!("{tree}/look.txt"), "mine\n");
    let release = scene.release();
    let open = ["open", "--release", &release, "--set-aside"];
    let code = 5;
    let (message, aside) = failed_with_aside(&scene, code, &open);
    assert!(
        message.contains("started again on rampe/look/2"),
        "{message}"
    );
    assert!(message.contains("stays on rampe/look/1"), "{message}");
    assert_eq!(paths(&aside["files"]), ["look.txt"]);
    // Nobody wants to hear of what they have thrown away.
    scene.json(
        0,
        &[
            "discard",
            "game",
            "look",
            "--aside",
            aside["id"].as_str().unwrap(),
        ],
    );
    assert_eq!(failed_with_aside(&scene, code, &open).1, Value::Null);
}

#[test]
fn a_server_that_is_away_is_no_reason_to_forget_the_changes() {
    let scene = Scene::new();
    scene.write("agent/rampe.toml", &manifest(&library("bin/lib")));
    scene.push("The library");
    let first = scene.release();
    let (server, _, link) = serve(&scene);
    let there = |code: i32, args: &[&str]| {
        let mut command = scene.rampe(args);
        answer(code, args, command.env("RAMPE_STORE", scene.path("person")))
    };
    let (url, dir) = (scene.path("game.git"), scene.path("trees"));
    let (url, dir) = (url.to_str().unwrap(), dir.to_str().unwrap());
    there(0, &["source", "add", &link, "--yes"]);
    there(0, &["sync"]);
    there(0, &["project", "add", url, "--dir", dir, "--yes"]);
    there(0, &["project", "open", "--release", &first]);
    scene.write("agent/native/lib.txt", "engine two\n");
    scene.push("Another engine");
    let second = scene.release();
    there(0, &["sync"]);
    drop(server);
    scene.write("trees/look/world.txt", "mine\n");
    let open = ["project", "open", "--release", &second, "--set-aside"];
    for _ in 0..2 {
        let mut command = scene.rampe(&open);
        let output = command
            .env("RAMPE_STORE", scene.path("person"))
            .arg("--json")
            .output();
        let said: Value = serde_json::from_slice(&output.unwrap().stdout).unwrap();
        assert!(said["error"].is_object(), "{said:#}");
        assert_eq!(
            paths(&said["set_aside"]["files"]),
            ["world.txt"],
            "{said:#}"
        );
    }
}

/// Between the two steps too.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "it interrupts Rampe at points that only a debug build has"
)]
fn whoever_stops_opening_hears_what_is_set_aside() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > look.txt");
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    let release = scene.release();
    let open = ["open", "--release", &release, "--set-aside"];
    let output = scene.at_point("traded", "look.txt", "kill -INT $PPID; sleep 0.2", &open);
    let said: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(said["error"].is_object(), "{said:#}");
    assert_eq!(said["set_aside"], scene.aside("look")[0], "{said:#}");
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "theirs\n");
}

#[test]
fn a_release_that_starts_the_folder_again_says_so() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > look.txt");
    scene.json(0, &["send", "game", "look"]);
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Theirs");
    let release = scene.release();
    let open = ["open", "--release", &release, "--set-aside"];
    let output = scene.project(&open).output().unwrap();
    let said = String::from_utf8_lossy(&[output.stdout, output.stderr].concat()).into_owned();
    assert_eq!(output.status.code(), Some(0), "{said}");
    assert!(
        said.contains("it has started again on rampe/look/2"),
        "{said}"
    );
    assert!(
        said.contains("what was sent of them stays on rampe/look/1"),
        "{said}"
    );
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "theirs\n");
}

/// Only what the person did counts as theirs, although the last commit that was sent is older than
/// what has come since.
#[test]
fn what_the_branch_has_brought_is_not_set_aside() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "echo mine > look.txt");
    scene.json(0, &["send", "game", "look"]);
    scene.write("agent/extra.txt", "theirs\n");
    scene.push("Something more");
    assert_eq!(scene.json(0, &["get", "game", "look"])["done"], "merged");
    scene.write(&format!("{tree}/mine.txt"), "never sent\n");
    fs::rename(scene.path("game.git"), scene.path("away")).unwrap();
    scene.json(9, &["send", "game", "look"]);
    fs::rename(scene.path("away"), scene.path("game.git")).unwrap();
    fs::remove_file(scene.path("agent/extra.txt")).unwrap();
    scene.write("agent/look.txt", "theirs\n");
    scene.push("Without it");
    let got = scene.json(0, &["get", "game", "look", "--set-aside"]);
    assert_eq!(got["done"], "again");
    assert_eq!(paths(&got["set_aside"]["files"]), ["mine.txt"]);
    assert_eq!(got["set_aside"]["commits"], 1);
    // Also after git has tidied up, and somebody has changed their mind.
    let id = got["set_aside"]["id"].as_str().unwrap();
    let clone = "store/projects/game/repository";
    let tidy = || {
        scene.git(clone, &["reflog", "expire", "--expire=now", "--all"]);
        scene.git(clone, &["gc", "--quiet", "--prune=now"]);
    };
    tidy();
    scene.json(0, &["discard", "game", "look", "--aside", id]);
    tidy();
    assert_eq!(paths(&scene.aside("look")[0]["files"]), ["mine.txt"]);
    let back = scene.json(0, &["bring-back", "game", "look", id]);
    assert_eq!(back["done"], "back", "{back:#}");
    assert_eq!(scene.git(&tree, &["status", "--porcelain"]), "?? mine.txt");
    assert!(!scene.path(&format!("{tree}/extra.txt")).exists());
}

#[test]
fn an_empty_name_is_not_everything() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open(
        "look",
        "echo mine > look.txt; echo mine > world.txt; echo mine > old.txt",
    );
    let mine = scene.found(&tree);
    for command in ["set-aside", "discard"] {
        for names in [&[""][..], &["look.txt", ""]] {
            let args = [&[command, "game", "look"], names].concat();
            let output = scene.project(&args).output().unwrap();
            assert_eq!(output.status.code(), Some(2), "{args:?}");
        }
        scene.fails(
            2,
            &[command, "game", "look", "../look/look.txt"],
            "nothing was changed in",
        );
    }
    assert_eq!(scene.found(&tree), mine);
    assert_eq!(scene.asides_in_clone(), Vec::<String>::new());
    let gone = |name: &str| {
        let gone = scene.json(0, &["discard", "game", "look", name]);
        paths(&gone["set_aside"]["files"])
    };
    assert_eq!(gone("./look.txt"), ["look.txt"]);
    assert_eq!(gone("."), ["old.txt", "world.txt"]);
}
