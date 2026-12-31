//! A repository on this computer, an agent with a clone of its own, and a person whose store knows
//! the repository as the project `game`.

#![allow(dead_code)] // Each test file uses a part of it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use rampe_core::login::SearchPath;
use rampe_core::model::Target;
use rampe_core::project::{self, Address, Patience};
use rampe_core::publish;
use rampe_core::store::ReleaseRef;
use rampe_ui::engine::{Pace, ProjectsPace};
use rampe_ui::model::Snapshot;
use rampe_ui::project::{At, Branch, Do, Here, Leaving, Removable};

use crate::common::{Desk, Machine, id, patiently, write_program};

pub struct Scene {
    pub machine: Machine,
}

impl Scene {
    /// With the branches `main` and `look`.
    pub fn new() -> Self {
        let scene = Scene {
            machine: Machine::new(),
        };
        scene.git(
            ".",
            &["init", "--quiet", "--bare", "-b", "main", "game.git"],
        );
        scene.git(".", &["clone", "--quiet", "game.git", "agent"]);
        scene.write("agent/rampe.toml", &manifest(""));
        // It is open until there is a file `close`, and ends with what that says. Or with the test:
        // nobody else ends it. Of two that are open, one takes the file.
        let wait = scene.path("close");
        let wait = wait.display();
        let edit = format!(
            "echo \"editing $PWD\"\nuntil mv '{wait}' '{wait}'.$$ 2>/dev/null; do [ -e rampe.toml ] || exit 0; sleep 0.02; done\nexit $(cat '{wait}'.$$)"
        );
        fs::create_dir(scene.path("agent/tools")).unwrap();
        write_program(&scene.path("agent/tools/edit"), &edit);
        scene.write("agent/.gitignore", "out/\nbin/\n");
        scene.write("agent/native/lib.txt", "engine one\n");
        scene.write("agent/world.txt", "one\ntwo\nthree\n");
        scene.push("main", "Begin");
        scene.git("agent", &["switch", "--quiet", "-c", "look"]);
        scene.write("agent/look.txt", "warm\n");
        scene.push("look", "Warmer light");
        scene
    }

    /// The same, and the person has added it.
    pub fn added() -> Self {
        let scene = Self::new();
        let stop = AtomicBool::new(false);
        let projects = scene.projects();
        let dir = scene.path("work");
        let patience = Patience::of_a_person(&stop);
        let added = projects.add(&scene.url(), Some(id("game")), Some(&dir), patience);
        added.unwrap();
        scene.introduce();
        scene
    }

    pub fn projects(&self) -> project::Projects {
        let shell = self.path("shell");
        if !shell.exists() {
            write_program(&shell, "eval \"$3\"");
        }
        let path = SearchPath::from_shell(&shell, &|| true);
        project::Projects::new(self.machine.store.clone(), path)
    }

    /// Tells git who the person is, for this repository only.
    pub fn introduce(&self) {
        let repository = "store/projects/game/repository";
        for (name, value) in [("name", "Person"), ("email", "person@example.com")] {
            self.git(repository, &["config", &format!("user.{name}"), value]);
        }
    }

    pub fn url(&self) -> Address {
        // As the window writes it, also where the temporary directory is behind a link.
        let url = fs::canonicalize(self.path("game.git")).unwrap();
        url.to_str().unwrap().parse().unwrap()
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.machine.dir.path().join(name)
    }

    pub fn write(&self, name: &str, text: &str) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }

    #[track_caller]
    pub fn git(&self, dir: &str, args: &[&str]) -> String {
        git(&self.path(dir), args)
    }

    /// Commits everything that the agent has and pushes it.
    pub fn push(&self, branch: &str, message: &str) {
        self.git("agent", &["add", "--all"]);
        self.git("agent", &["commit", "--quiet", "-m", message]);
        self.git("agent", &["push", "--quiet", "--force", "origin", branch]);
    }

    /// Publishes a build of what the agent has, into the store of the person.
    pub fn publish(&self, title: &str) {
        fs::create_dir_all(self.path("agent/out")).unwrap();
        write_program(&self.path("agent/out/app"), "true");
        let lib = self.read("agent/native/lib.txt");
        self.write("agent/out/bin/lib", &lib);
        let plan = publish::plan(publish::Request {
            manifest: self.path("agent/rampe.toml"),
            title: Some(title.to_owned()),
            no_branch: true,
            ..publish::Request::default()
        });
        publish::publish(&self.machine.store, &plan.unwrap(), &mut |_| {}).unwrap();
    }

    /// Publishes the branch that the agent is on, into the store of the person. What was committed
    /// has to be pushed. `built` also with a build for this computer.
    pub fn publish_branch(&self, title: &str, built: bool) -> ReleaseRef {
        fs::create_dir_all(self.path("agent/out")).unwrap();
        write_program(&self.path("agent/out/app"), "true");
        let plan = publish::plan(publish::Request {
            manifest: self.path("agent/rampe.toml"),
            title: Some(title.to_owned()),
            notes: format!("What is new in {title}."),
            ..publish::Request::default()
        });
        let mut plan = plan.unwrap();
        plan.use_earlier(&self.machine.store, built).unwrap();
        assert_eq!(plan.builds_nothing(), !built);
        let release = publish::publish(&self.machine.store, &plan, &mut |_| {});
        ReleaseRef::from(&release.unwrap())
    }

    /// The side branches in the repository.
    pub fn sides(&self) -> Vec<String> {
        let args = [
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/heads/rampe/",
        ];
        self.git("game.git", &args)
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub fn close_editor(&self, code: i32) {
        // Whole at once, because somebody waits for it.
        self.write("closing", &code.to_string());
        fs::rename(self.path("closing"), self.path("close")).unwrap();
    }

    pub fn desk(&self) -> Desk {
        self.desk_with(quickly())
    }

    pub fn desk_with(&self, projects: ProjectsPace) -> Desk {
        let pace = Pace {
            projects,
            ..patiently()
        };
        Desk::with(self.machine.root(), pace)
    }
}

/// Looks often, and asks a repository only when somebody does.
pub fn quickly() -> ProjectsPace {
    ProjectsPace {
        look: Duration::from_millis(50),
        care: Duration::from_millis(50),
        network: project::Pace {
            quiet: Duration::from_millis(400),
            fetch: None,
            network: Duration::from_secs(20),
        },
    }
}

pub fn manifest(more: &str) -> String {
    let target = Target::current();
    format!(
        "[app]\nid = \"game\"\nname = \"Game\"\n\
         [build.{target}]\noutput = \"out\"\n\
         [[action]]\nid = \"play\"\nlabel = \"Play\"\nrun.{target}.command = [\"app\"]\n\
         [checkout]\nlabel = \"Open in Godot\"\n\
         open.{target}.command = [\"tools/edit\"]\n{more}"
    )
}

/// A compiled file that isn't in git.
pub fn library() -> String {
    let target = Target::current();
    format!(
        "[[checkout.file]]\ntarget = \"{target}\"\nfrom = \"bin/lib\"\nto = \"bin/lib\"\nmade_from = [\"native\"]\n"
    )
}

#[track_caller]
fn git(dir: &Path, args: &[&str]) -> String {
    let who = [
        "-c",
        "user.name=Agent",
        "-c",
        "user.email=agent@example.com",
    ];
    let mut command = Command::new("git");
    let output = command.args(who).args(args).current_dir(dir).output();
    let output = output.unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {errors}");
    let out = String::from_utf8(output.stdout).unwrap();
    out.trim_end().to_owned()
}

pub fn at(branch: &str) -> At {
    At::new(&id("game"), branch)
}

pub fn branch<'a>(data: &'a Snapshot, name: &str) -> Option<&'a Branch> {
    data.projects.branch(&at(name))
}

pub fn here<'a>(data: &'a Snapshot, name: &str) -> Option<&'a Here> {
    branch(data, name)?.here.as_ref()
}

impl Desk {
    pub fn project(&self, what: Do) {
        self.engine.send(rampe_ui::model::Intent::Project(what));
    }

    pub fn open(&self, branch: &str) {
        let at = at(branch);
        self.project(Do::Open { at, anyway: false });
    }

    pub fn open_release(&self, release: &ReleaseRef, branch: &str) {
        self.project(Do::OpenRelease {
            release: release.clone(),
            at: at(branch),
            anyway: false,
            words: String::new(),
        });
    }

    pub fn get(&self, branch: &str) {
        self.project(Do::Get {
            at: at(branch),
            words: String::new(),
        });
    }

    pub fn send_words(&self, branch: &str, words: &str) {
        self.project(Do::Send {
            at: at(branch),
            words: words.to_owned(),
            large: false,
        });
    }

    /// What the question about removing something is about.
    #[track_caller]
    pub fn asked(&mut self, target: &Removable) -> Leaving {
        self.project(match target.clone() {
            Removable::Folder(at) => Do::AskToClose(at),
            Removable::Project(name) => Do::AskToRemove(name),
        });
        let start = Instant::now();
        while self.leaving.is_empty() {
            assert!(start.elapsed() < Duration::from_secs(30), "{:?}", self.told);
            self.listen();
        }
        let leaving = self.leaving.remove(0);
        assert_eq!(leaving.target, *target);
        leaving
    }

    /// Removes the folder of a branch with what the question has shown.
    #[track_caller]
    pub fn close_folder(&mut self, branch: &str) -> Snapshot {
        let leaving = self.asked(&Removable::Folder(at(branch)));
        let changes = leaving.changes.into_iter();
        let changes = changes.map(|(file, _)| file.path).collect();
        self.project(Do::Close(at(branch), leaving.files, changes));
        // If the repository doesn't have the branch either, nothing is left of it.
        self.until("the folder is gone", |d| {
            self::branch(d, branch).is_none_or(|b| b.here.is_none() && b.work.is_none())
        })
    }

    /// Opens a branch and waits until its editor runs.
    #[track_caller]
    pub fn opened(&mut self, branch: &str) -> Snapshot {
        self.open(branch);
        self.until("it is open", |data| {
            self::branch(data, branch).is_some_and(|b| b.is_running() && b.work.is_none())
        })
    }
}
