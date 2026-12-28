//! Projects in every state. They are made up here, because most of them need a remote that does
//! something at the right moment. `tests/projects.rs` shows that the engine says the same.

use std::path::PathBuf;

use jiff::{SignedDuration, Timestamp};
use rampe_core::project::{Change, ChangeKind, Fit, NewCommit, OnlyHere, Placed, Worktree};
use rampe_core::{Misfit, NoFit};
use rampe_ui::model::Library;
use rampe_ui::project::{
    Adding, At, Branch, Decision, Here, Leaving, NotAdded, Problem, Project, Projects, Removable,
    Tip, Work,
};
use rampe_ui::view::Pick;

use super::*;

const URL: &str = "https://github.com/example/garden.git";

fn ago(minutes: i64) -> Timestamp {
    Timestamp::now() - SignedDuration::from_mins(minutes)
}

/// Looks like one, and is always the same.
fn commit(subject: &str) -> String {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut commit = String::new();
    for byte in subject.bytes().cycle().take(40) {
        state = (state ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        commit.push_str(&format!("{:x}", state >> 60));
    }
    commit
}

fn game() -> Id {
    "garden".parse().expect("a name")
}

/// In the home of whoever draws this, so that the page shortens it.
fn folder() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    home.expect("a home").join("Rampe/garden")
}

fn branch(name: &str, subject: &str, minutes: i64) -> Branch {
    Branch {
        at: At::new(&game(), name),
        tip: Some(Tip {
            commit: commit(subject),
            subject: subject.into(),
            author: "Agent".into(),
            committed: ago(minutes),
        }),
        how: Some(Ok("Open in Godot".into())),
        here: None,
        work: None,
        how_far: None,
        problem: None,
        remarks: Vec::new(),
        ended: 0,
        said: 0,
    }
}

/// With a folder on this computer, in which nothing has changed.
fn here(name: &str, subject: &str, minutes: i64) -> Branch {
    let mut branch = branch(name, subject, minutes);
    let commit = branch.tip.as_ref().map(|tip| tip.commit.clone());
    branch.here = Some(Here {
        tree: Worktree {
            project: game(),
            branch: name.into(),
            dir: folder().join(name),
            side: Some(format!("rampe/{name}/1")),
            commit,
            running: false,
            changed: Vec::new(),
            own: 0,
            unsent: 0,
            new: 0,
            rewritten: false,
            gone: false,
            files: Default::default(),
            log: Some("/home/demo/open.log".into()),
            trouble: None,
            kept: Vec::new(),
        },
        new: Vec::new(),
        sent: None,
        draft: None,
        not_sent: None,
    });
    branch
}

fn project(branches: Vec<Branch>) -> Project {
    Project {
        name: game(),
        url: URL.into(),
        dir: folder(),
        auto: false,
        busy: false,
        unasked: None,
        asked: Some(ago(1)),
        problem: None,
        branches,
    }
}

fn change(path: &str, kind: ChangeKind) -> Change {
    Change {
        path: path.into(),
        kind,
    }
}

fn changes() -> Vec<Change> {
    vec![
        change("scenes/garden/lantern.tscn", ChangeKind::Changed),
        change("scenes/garden/path_stones.tscn", ChangeKind::Added),
        change("textures/moss_albedo.png", ChangeKind::Changed),
        change("textures/old_moss.png", ChangeKind::Removed),
    ]
}

/// The usual branches, the first of them as `with` leaves it.
fn garden(with: impl FnOnce(&mut Branch)) -> Project {
    let mut first = here("lantern-light", "Lanterns flicker in the wind", 34);
    with(&mut first);
    let mut second = here("pond", "Fish follow the lantern", 60 * 26);
    second.here.as_mut().expect("a folder").tree.new = 2;
    let mut branches = vec![first, second];
    for (name, subject, minutes) in [
        ("moss-on-stone", "Moss grows where it is damp", 9),
        ("main", "Merge the painted garden", 60 * 5),
        ("rain-sound", "Rain on leaves and on stone", 60 * 7),
        ("agent/gate-hinges", "The gate has weight now", 60 * 24 * 2),
        ("teahouse", "A first teahouse", 60 * 24 * 6),
        ("paper-windows", "Light through paper", 60 * 24 * 11),
    ] {
        branches.push(branch(name, subject, minutes));
    }
    branches[2..].sort_by_key(|b| std::cmp::Reverse(b.age()));
    for at in 0..23 {
        let days = 30 + at * 9;
        let name = format!("study-{}", 23 - at);
        branches.push(branch(&name, "An old study", 60 * 24 * days));
    }
    project(branches)
}

fn tree(branch: &mut Branch) -> &mut Here {
    branch.here.as_mut().expect("a folder")
}

pub fn scenes(data: &Snapshot) -> Vec<Scene> {
    let with = |projects: Projects| Snapshot {
        projects,
        ..data.clone()
    };
    let of = |project: Project| {
        with(Projects {
            all: vec![project],
            ..Projects::default()
        })
    };
    let first = At::new(&game(), "lantern-light");
    let on = |pick: Pick| -> Look {
        Box::new(move |view, window, cx| view.show_pick(pick.clone(), window, cx))
    };
    let scene = |name, data: Snapshot, pick: Option<Pick>, press: Press| Scene {
        name,
        data,
        look: match pick {
            Some(pick) => on(pick),
            None => on_section(Section::Projects),
        },
        press,
        size: SIZE,
        then: None,
    };
    let still: Press = |_, _| {};
    let nobody = || Snapshot {
        library: Library::Missing("/home/demo/.local/share/rampe".into()),
        ..Snapshot::default()
    };
    let typed: Press = |window, cx| {
        window.click("address", cx);
        window.input(URL, cx);
    };
    let page = |name, with: &dyn Fn(&mut Branch), press: Press| {
        let pick = Some(Pick::Branch(first.clone()));
        scene(name, of(garden(with)), pick, press)
    };

    let mut adding = nobody();
    adding.projects.adding = Some(Adding {
        name: game(),
        url: URL.into(),
        how_far: Some("45%, 212.40 MiB".into()),
        stopping: false,
    });
    let mut refused = nobody();
    refused.projects.not_added = Some(NotAdded {
        url: URL.into(),
        reason: "Git could not ask the repository: remote: Repository not found.".into(),
    });
    let changed = |b: &mut Branch| tree(b).tree.changed = changes();
    let sent = |b: &mut Branch| {
        tree(b).tree.own = 2;
        tree(b).sent = Some(ago(3));
    };
    let new = |b: &mut Branch| {
        b.tip = Some(Tip {
            commit: commit("Lanterns cast soft shadows"),
            subject: "Lanterns cast soft shadows".into(),
            author: "Agent".into(),
            committed: ago(12),
        });
        let here = tree(b);
        here.tree.new = 3;
        let commits = [
            ("Lanterns cast soft shadows", 12),
            ("The wind comes from the pond", 31),
            ("Lanterns hang from the gate", 33),
        ];
        here.new = commits
            .iter()
            .map(|(subject, minutes)| NewCommit {
                commit: commit(subject),
                subject: (*subject).into(),
                author: "Agent".into(),
                committed: ago(*minutes),
            })
            .collect();
    };
    let failed = |heading, text: &str, decision| Problem::Failed {
        heading,
        text: text.into(),
        decision,
    };
    let nearest = data
        .releases()
        .iter()
        .find(|release| release.title.starts_with("Painted garden"));
    let misfit = Decision::OpenAnyway(Misfit {
        file: "bin/libgarden.dylib".into(),
        why: NoFit::Other,
        made_from: vec!["native".into(), "modules/water".into()],
        nearest: nearest.map(|release| release.id.clone()),
    });
    let unknown = Decision::OpenAnyway(Misfit {
        file: "bin/libgarden.dylib".into(),
        why: NoFit::Unknown,
        made_from: vec!["native".into()],
        nearest: None,
    });
    let large = Decision::SendLarge(vec![("captures/evening.mov".into(), 184_000_000)]);
    let explain = |decision: &Decision| rampe_ui::project::explain("", Some(decision));
    let words: Press = |window, cx| {
        window.click("words-area", cx);
        window.input("The lantern was too bright against the moss, and I added a few stones to the path. Please keep the warm light.", cx);
    };

    let mut scenes = vec![
        scene("95-projects-none", nobody(), None, still),
        scene("96-project-question", nobody(), None, |window, cx| {
            window.click("address", cx);
            window.input(URL, cx);
            window.click("add-project", cx);
        }),
        scene("97-project-adding", adding, None, still),
        scene("98-project-not-added", refused, None, typed),
        scene(
            "99-branch-not-here",
            of(garden(|_| {})),
            Some(Pick::Branch(At::new(&game(), "moss-on-stone"))),
            still,
        ),
        page(
            "100-branch-opening",
            &|b| {
                b.work = Some(Work::Opening {
                    step: "making /home/demo/Rampe/garden/lantern-light".into(),
                    stopping: false,
                });
                b.here = None;
            },
            still,
        ),
        page("101-branch-open", &|b| tree(b).tree.running = true, still),
        page(
            "102-branch-open-changed",
            &|b| {
                tree(b).tree.running = true;
                changed(b);
            },
            still,
        ),
        page("103-branch-changed", &changed, words),
        page("104-branch-sent", &sent, still),
        page("105-branch-new-commits", &new, still),
        page(
            "106-branch-new-while-open",
            &|b| {
                new(b);
                sent(b);
                tree(b).tree.running = true;
            },
            still,
        ),
        page(
            "107-branch-new-and-changed",
            &|b| {
                new(b);
                changed(b);
            },
            still,
        ),
        page(
            "108-branch-conflict",
            &|b| {
                new(b);
                sent(b);
                let files = vec!["scenes/garden/lantern.tscn".into()];
                b.problem = Some(Problem::Conflict { files });
            },
            still,
        ),
        page(
            "109-branch-rewritten",
            &|b| {
                sent(b);
                tree(b).tree.new = 4;
                tree(b).tree.rewritten = true;
            },
            still,
        ),
        page(
            "110-branch-misfit",
            &|b| {
                let text = explain(&misfit);
                b.problem = Some(failed(
                    "No release fits this branch yet",
                    &text,
                    Some(misfit.clone()),
                ));
            },
            still,
        ),
        page(
            "111-branch-cannot-open",
            &|b| {
                let why = "has a rampe.toml that has no [checkout], which says how to open it";
                b.how = Some(Err(why.into()));
                b.here = None;
            },
            still,
        ),
        page(
            "112-branch-large",
            &|b| {
                changed(b);
                let file = change("captures/evening.mov", ChangeKind::Added);
                tree(b).tree.changed.insert(0, file);
                let text = explain(&large);
                b.problem = Some(failed("It wasn't sent", &text, Some(large.clone())));
            },
            still,
        ),
        page(
            "113-branch-who",
            &|b| {
                changed(b);
                let text = "Git doesn't know who you are, and every commit says that. Nothing was committed. Tell it once, with what others may see:\n  git config --global user.name \"Your Name\"\n  git config --global user.email \"you@example.com\".";
                b.problem = Some(failed("It wasn't sent", text, None));
            },
            still,
        ),
        page("114-branch-more", &sent, |window, cx| {
            window.click("more-of-branch", cx);
        }),
        page(
            "116-branch-again",
            &|b| {
                sent(b);
                tree(b).tree.new = 4;
                tree(b).tree.rewritten = true;
            },
            |window, cx| window.click("again", cx),
        ),
        page(
            "117-branch-details",
            &|b| {
                let release = nearest.expect("the release").id.clone();
                let placed = Placed {
                    release,
                    from: "bin/libgarden.dylib".into(),
                    fit: Fit::Same,
                    sha256: "0".repeat(64),
                    made_from: Vec::new(),
                };
                tree(b).tree.files = [("bin/libgarden.dylib".to_owned(), placed)].into();
            },
            still,
        ),
        page(
            "118-branch-gone",
            &|b| {
                b.tip = None;
                tree(b).tree.gone = true;
                sent(b);
            },
            still,
        ),
        page(
            "119-branch-many-files",
            &|b| {
                let files = (1..=48).map(|at| {
                    let name = format!("textures/leaves/leaf_{at:02}.png");
                    change(&name, ChangeKind::Changed)
                });
                tree(b).tree.changed = files.collect();
            },
            still,
        ),
        scene(
            "120-branch-search",
            of(garden(changed)),
            Some(Pick::Branch(first.clone())),
            |window, cx| {
                window.click("search-branches", cx);
                window.input("st", cx);
            },
        ),
        scene(
            "121-branch-older",
            of(garden(changed)),
            Some(Pick::Branch(first.clone())),
            |window, cx| {
                window.click("older-garden", cx);
            },
        ),
        scene(
            "122-project",
            of(garden(|_| {})),
            Some(Pick::Project(game())),
            still,
        ),
        scene(
            "125-project-second",
            of(garden(changed)),
            Some(Pick::Add),
            typed,
        ),
    ];
    let mut auto = garden(|b| {
        changed(b);
        tree(b).tree.running = true;
        tree(b).sent = Some(ago(6));
    });
    auto.auto = true;
    scenes.push(scene(
        "123-branch-by-itself",
        of(auto),
        Some(Pick::Branch(first.clone())),
        still,
    ));
    let mut away = garden(changed);
    away.auto = true;
    away.unasked =
        Some("Git could not ask the repository: Could not resolve host: github.com.".into());
    scenes.push(scene(
        "124-project-away",
        of(away),
        Some(Pick::Project(game())),
        still,
    ));
    // The program has ended with an error, and what it printed is there.
    let mut ended = of(garden(|b| {
        b.problem = Some(Problem::Ended {
            heading: "It crashed with signal 11".into(),
        });
    }));
    ended.projects.log = Some((
        first.clone(),
        "[rampe: tools/edit]\nGodot Engine v4.6 - https://godotengine.org\nVulkan 1.3 - Forward+\nERROR: Condition \"!is_inside_tree()\" is true.\n   at: get_global_transform (scene/3d/node_3d.cpp:343)\n".into(),
    ));
    scenes.push(scene(
        "126-branch-crashed",
        ended,
        Some(Pick::Branch(first.clone())),
        still,
    ));
    let login = "Git on this computer has no login that works for this repository. Run this once in a terminal, where git can ask you, and then try again:\n  git ls-remote https://github.com/example/garden.git\ngit could not fetch: fatal: could not read Username for 'https://github.com': terminal prompts disabled";
    let mut refused = nobody();
    refused.projects.not_added = Some(NotAdded {
        url: URL.into(),
        reason: login.into(),
    });
    scenes.push(scene("131-project-login", refused, None, typed));
    let mut asked = garden(|_| {});
    asked.unasked = Some(login.into());
    let on_project = Some(Pick::Project(game()));
    scenes.push(scene(
        "132-project-away-login",
        of(asked),
        on_project,
        still,
    ));
    scenes.push(page(
        "133-branch-sending",
        &|b| {
            changed(b);
            b.work = Some(Work::Sending);
            b.how_far = Some("45%, 12.00 MiB".into());
        },
        words,
    ));
    scenes.push(page(
        "134-branch-sent-before",
        &|b| {
            tree(b).tree.running = true;
            b.remarks = vec!["What you sent before is not in it, because nobody has taken it over into “lantern-light” yet: rampe/lantern-light/1.".into()];
        },
        still,
    ));
    scenes.push(page(
        "135-branch-trouble",
        &|b| {
            tree(b).tree.trouble = Some("the folder /home/demo/Rampe/garden/lantern-light has another name now, /home/demo/Rampe/garden/lantern-old. Give it back the one that it had".into());
        },
        still,
    ));
    scenes.push(page(
        "136-branch-no-release",
        &|b| {
            let text = explain(&unknown);
            b.problem = Some(failed(
                "No release fits this branch yet",
                &text,
                Some(unknown.clone()),
            ));
        },
        still,
    ));
    let only_here = |branch: &str, path: &str, size| OnlyHere {
        branch: branch.into(),
        path: path.into(),
        size,
    };
    let removing = |name, target: Removable, files: Vec<OnlyHere>| {
        let pick = match &target {
            Removable::Folder(at) => Pick::Branch(at.clone()),
            Removable::Project(name) => Pick::Project(name.clone()),
        };
        let leaving = Leaving { target, files };
        let mut scene = scene(name, of(garden(sent)), None, still);
        scene.look = Box::new(move |view, window, cx| {
            view.show_pick(pick.clone(), window, cx);
            // This is called once more when the data is there.
            gpui_kit::component::WindowExt::close_all_dialogs(window, cx);
            view.ask_to_remove(leaving.clone(), window, cx);
        });
        scene
    };
    let caches = vec![
        only_here("lantern-light", ".godot/", 1_240_000_000),
        only_here("lantern-light", "notes/lantern colours.txt", 2_300),
        only_here("lantern-light", "captures/evening.mov", 184_000_000),
    ];
    let folder_of_first = || Removable::Folder(first.clone());
    scenes.push(removing("115-branch-remove", folder_of_first(), Vec::new()));
    scenes.push(removing(
        "137-branch-remove-files",
        folder_of_first(),
        caches.clone(),
    ));
    let mut all = caches;
    all.push(only_here("pond", ".godot/", 960_000_000));
    scenes.push(removing(
        "138-project-remove",
        Removable::Project(game()),
        all,
    ));
    scenes.push(page(
        "139-branch-kept",
        &|b| {
            changed(b);
            let kept = folder().join("lantern-light (kept)");
            tree(b).tree.kept = vec![
                kept.join("scenes/garden/lantern.tscn"),
                kept.join("textures/moss_albedo.png"),
            ];
        },
        still,
    ));
    scenes.push(page(
        "140-branch-sent-remarks",
        &|b| {
            sent(b);
            let remark = "Nothing is left of what the branch has changed last in scenes/garden/lantern.tscn. If a program still had an old version open and has saved that, close the file there, take back what is missing and send again.";
            b.problem = Some(Problem::Sent {
                remarks: vec![remark.into()],
            });
        },
        still,
    ));
    scenes.push(page(
        "141-branch-new-changed-open",
        &|b| {
            new(b);
            changed(b);
            tree(b).tree.running = true;
        },
        still,
    ));
    let mut old = garden(|b| {
        changed(b);
        tree(b).sent = Some(ago(6));
        let why = "This isn't sent by itself, because nothing is left of what the branch has changed last in scenes/garden/lantern.tscn. If a program still had an old version open and has saved that, close the file there, take back what is missing and send again. If it is meant so, send it.";
        tree(b).not_sent = Some((why.into(), None));
    });
    old.auto = true;
    scenes.push(scene(
        "142-branch-old-version",
        of(old),
        Some(Pick::Branch(first.clone())),
        still,
    ));
    // An editor ends while somebody searches among the releases.
    let later = |ended| {
        of(garden(|b| {
            changed(b);
            b.ended = ended;
        }))
    };
    scenes.push(Scene {
        look: on_section(Section::Releases),
        then: Some(later(1)),
        size: (860., 520.),
        ..scene("130-branch-later", later(0), None, |window, cx| {
            window.click("search", cx);
            window.input("garden", cx);
        })
    });
    for (name, wide) in [
        ("127-branch-changed-narrow", "103-branch-changed"),
        ("128-branch-conflict-narrow", "108-branch-conflict"),
        ("129-project-narrow", "122-project"),
    ] {
        let at = scenes
            .iter()
            .position(|s| s.name == wide)
            .expect("the scene");
        let (data, press) = (scenes[at].data.clone(), scenes[at].press);
        let pick = match wide {
            "122-project" => Pick::Project(game()),
            _ => Pick::Branch(first.clone()),
        };
        scenes.push(Scene {
            size: (860., 520.),
            ..scene(name, data, Some(pick), press)
        });
    }
    scenes
}
