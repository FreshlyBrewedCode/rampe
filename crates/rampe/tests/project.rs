//! Projects through the real command: a repository on this computer, somebody who works on it, an
//! agent with a clone of its own, and the store and home of a person.

mod common;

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
                    false => files.push((name, fs::read_to_string(entry.path()).unwrap())),
                }
            }
        }
        let mut files = Vec::new();
        list(&self.path(dir), "", &mut files);
        files.sort();
        files
    }

    /// Publishes what the agent has, into the store of the person.
    fn publish(&self) -> String {
        if !self.path("store/keys").exists() {
            answer(0, &["key"], &mut self.rampe(&["key", "create"]));
        }
        let release = answer(0, &["publish"], &mut self.rampe(&["publish"]));
        release["release"].as_str().unwrap().to_owned()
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
    // The merge is a commit that nobody else has.
    scene.fails(8, &["again", "game", "look"], "never sent");
    scene.json(0, &["send", "game", "look"]);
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
    for name in names {
        let reference = format!("refs/heads/{name}");
        scene.git("game.git", &["update-ref", &reference, &main]);
    }
    let before = scene.remote();
    let mut dirs = Vec::new();
    for name in names {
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
        let number = if name == "a-b" || name == "Main" {
            2
        } else {
            1
        };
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
    // What git ignores goes with it, and is named.
    let closed = scene.json(0, &["close", "game", "look"]);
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
    let error = scene.fails(5, &args, "made from the same native");
    assert!(error.contains(&first), "{error}");
    let anyway = scene.json(0, &["open", "game", "look", "--anyway"]);
    assert_eq!(anyway["files"]["bin/lib"]["fit"], "other");
    assert!(
        anyway["remarks"][0]
            .as_str()
            .unwrap()
            .contains("something else")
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
fn getting_that_is_killed_loses_nothing() {
    killed("moved", &["get", "game", "look"], |scene| {
        let here = scene.git(&scene.tree("look"), &["rev-parse", "HEAD"]);
        assert_eq!(here, scene.git("game.git", &["rev-parse", "look"]));
    });
}

#[test]
fn a_merge_that_is_killed_loses_nothing() {
    killed("merged", &["get", "game", "look"], |scene| {
        let mine = format!("{}/mine.txt", scene.tree("look"));
        assert_eq!(scene.read(&mine), "mine\n");
    });
}

#[test]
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
fn opening_that_is_killed_loses_nothing() {
    killed("new", &["open", "game", "main"], |_| {});
}

/// Kills Rampe before and after each thing that it asks git to do, and once in the middle of
/// changing files. Then the same command is given again, and must come to the same end.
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
                assert!(step > 1, "{what} was never killed {kind} a git command");
                break;
            }
            let context = format!("{what}, killed {kind} git command {step}");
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
            if what != "send" {
                // Every file is as the commit has it, and the empty directories are gone.
                assert_eq!(
                    scene.git(&tree, &["status", "--porcelain"]),
                    "",
                    "{context}"
                );
                assert_eq!(scene.git(&tree, &["diff", "HEAD"]), "", "{context}");
            }
            if kind == "middle" {
                break;
            }
        }
    }
}

#[test]
fn what_a_person_does_after_an_interruption_is_theirs() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    for (name, text) in [
        ("look.txt", "theirs\n"),
        ("world.txt", "a long text of theirs\n"),
    ] {
        scene.write(&format!("agent/{name}"), text);
    }
    scene.write("agent/deep/new.txt", "theirs\n");
    scene.push("Theirs");
    assert!(scene.kill_at(1, "middle", &["get", "game", "look"]));
    scene.write(&format!("{tree}/world.txt"), "mine\n");
    scene.write(&format!("{tree}/deep/new.txt"), "mine too\n");
    scene.write(&format!("{tree}/more.txt"), "mine as well\n");
    let status = scene.json(0, &["get", "game", "look"]);
    assert_eq!(status["done"], "unchanged");
    assert_eq!(scene.read(&format!("{tree}/look.txt")), "theirs\n");
    assert_eq!(scene.read(&format!("{tree}/world.txt")), "mine\n");
    assert_eq!(scene.read(&format!("{tree}/deep/new.txt")), "mine too\n");
    let changed = scene.git(&tree, &["status", "--porcelain"]);
    assert_eq!(changed, " M deep/new.txt\n M world.txt\n?? more.txt");
    assert_eq!(scene.json(0, &["send", "game", "look"])["files"], 3);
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
    /// Runs a command with a git that kills Rampe at the given step, or in the first that changes
    /// files. Whether it got that far.
    fn kill_at(&self, step: usize, kind: &str, args: &[&str]) -> bool {
        let count = self.path("count");
        let _ = fs::remove_file(&count);
        let count = count.display();
        let body = match kind {
            "before" => format!("test $n = {step} && {{ kill -9 $PPID; exit 1; }}\nexec \"$REAL\" \"$@\""),
            "after" => format!("test $n = {step} || exec \"$REAL\" \"$@\"\n\"$REAL\" \"$@\" > /dev/null; kill -9 $PPID; exit 1"),
            // One file is there, one is cut off, one is only gone, and git's lock is left.
            _ => "for one; do before=$last; last=$one; done\ncase \" $* \" in\n\
                  *' checkout '*) \"$REAL\" cat-file blob \"$before:look.txt\" > look.txt; printf 'a lo' > world.txt; mkdir -p deep; \"$REAL\" cat-file blob \"$before:deep/new.txt\" > deep/new.txt ;;\n\
                  *' reset '*' --hard '*) \"$REAL\" cat-file blob HEAD:old.txt > old.txt; printf 'on' > world.txt ;;\n\
                  *) exec \"$REAL\" \"$@\" ;;\nesac\n\
                  touch \"$(\"$REAL\" rev-parse --git-path index.lock)\"; kill -9 $PPID; exit 1".to_owned(),
        };
        let script =
            format!("n=$(($(cat '{count}' 2>/dev/null) + 1)); echo $n > '{count}'\n{body}");
        let path = self.shim(&script);
        let output = self.project(args).env("PATH", path).output().unwrap();
        // Git may still be at it, with the lock in its hand.
        output.status.code().is_none()
    }
}

#[test]
fn closing_that_was_interrupted_goes_on() {
    let scene = Scene::new();
    let tree = scene.tree("look");
    scene.open("look", "true");
    // Half of the files are gone when it ends.
    let shim = "case \" $* \" in *' worktree remove '*) for dir; do :; done; rm \"$dir/world.txt\" \"$dir/look.txt\"; kill -9 $PPID; exit 1;; esac\nexec \"$REAL\" \"$@\"";
    let kill = || {
        let path = scene.shim(shim);
        let output = scene
            .project(&["close", "game", "look"])
            .env("PATH", path)
            .output();
        assert_eq!(output.unwrap().status.code(), None);
    };
    kill();
    assert!(!scene.path(&format!("{tree}/world.txt")).exists());
    // Those are not the person's changes.
    scene.fails(8, &["send", "game", "look"], "interrupted");
    scene.fails(8, &["get", "game", "look"], "interrupted");
    // Something that appeared since is.
    scene.write(&format!("{tree}/mine.txt"), "mine\n");
    scene.fails(8, &["close", "game", "look"], "mine.txt");
    assert_eq!(scene.read(&format!("{tree}/mine.txt")), "mine\n");
    scene.git(&tree, &["restore", "."]);
    scene.json(0, &["send", "game", "look"]);
    kill();
    let opened = scene.open("look", "true");
    assert_eq!(
        (&opened["changed"], &opened["side"]),
        (&serde_json::json!([]), &"rampe/look/2".into())
    );
    kill();
    scene.json(0, &["close", "game", "look"]);
    assert!(!scene.path(&tree).exists());
}

#[test]
fn a_release_says_nothing_about_opening_a_branch() {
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
            &mut scene.rampe(&["publish", "--manifest", file]),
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
