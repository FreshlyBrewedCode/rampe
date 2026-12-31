//! Projects in every state. They are made up here, because most of them need a remote that does
//! something at the right moment. `tests/projects.rs` shows that the engine says the same.

use std::path::PathBuf;

use jiff::{SignedDuration, Timestamp};
use rampe_core::project::{Aside, Change, ChangeKind, Fit, NewCommit, OnlyHere, Placed, Worktree};
use rampe_core::{Misfit, NoFit};
use rampe_ui::model::Library;
use rampe_ui::project::{
    Adding, At, Branch, Decision, Here, Leaving, Left, NotAdded, Problem, Project, Removable, Tip,
    Undo, Work,
};
use rampe_ui::view::Pick;

use super::*;

pub const URL: &str = "https://github.com/example/garden.git";

pub fn ago(minutes: i64) -> Timestamp {
    Timestamp::now() - SignedDuration::from_mins(minutes)
}

/// Looks like one, and is always the same.
pub fn commit(subject: &str) -> String {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut commit = String::new();
    for byte in subject.bytes().cycle().take(40) {
        state = (state ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        commit.push_str(&format!("{:x}", state >> 60));
    }
    commit
}

pub fn game() -> Id {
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
        problem_of: None,
        aside_all_the_same: false,
        opened: None,
        release: None,
        remarks: Vec::new(),
        undo: None,
        left: None,
        sent_as_it_was: Vec::new(),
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
            unsent_work: 0,
            new: 0,
            rewritten: false,
            gone: false,
            release: None,
            files: Default::default(),
            log: Some("/home/demo/open.log".into()),
            trouble: None,
            kept: Vec::new(),
            aside: Vec::new(),
        },
        new: Vec::new(),
        sent: None,
        draft: None,
        not_sent: None,
    });
    branch
}

pub fn project(branches: Vec<Branch>) -> Project {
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

pub fn changes() -> Vec<Change> {
    vec![
        change("scenes/garden/lantern.tscn", ChangeKind::Changed),
        change("scenes/garden/path_stones.tscn", ChangeKind::Added),
        change("textures/moss_albedo.png", ChangeKind::Changed),
        change("textures/old_moss.png", ChangeKind::Removed),
    ]
}

/// Two files that somebody has set aside.
pub fn aside(minutes: i64, words: Option<&str>) -> Aside {
    let id = format!("20261229-101200-{:06x}", minutes);
    Aside {
        id: id.parse().expect("an id"),
        branch: "lantern-light".into(),
        at: ago(minutes),
        discarded: None,
        words: words.map(str::to_owned),
        files: changes()[..2].to_vec(),
        commits: 0,
        commit: commit("set aside"),
        base: commit("before it"),
    }
}

/// What the press on a newer release has left here.
pub fn set_aside(branch: &mut Branch) {
    let words = "The lantern was too bright against the moss.";
    here_of(branch).tree.aside = vec![aside(4, Some(words))];
}

/// What was changed there last, gone with one press.
pub fn discarded(branch: &mut Branch, files: Vec<Change>) {
    let gone = Aside {
        discarded: Some(ago(0)),
        files,
        ..aside(1, None)
    };
    branch.undo = Some(Undo {
        id: gone.id.clone(),
        from_folder: true,
    });
    here_of(branch).tree.aside.insert(0, gone);
}

/// It was set aside, and by now it doesn't fit.
pub fn unfit(branch: &mut Branch) {
    set_aside(branch);
    branch.problem = Some(Problem::Unfit {
        aside: aside(4, None).id,
        files: vec!["scenes/garden/lantern.tscn".into()],
    });
}

/// The folder started again without what was changed there.
pub fn left(branch: &mut Branch) {
    set_aside(branch);
    branch.left = Some(Left {
        side: Some("rampe/lantern-light/1".into()),
        aside: true,
    });
}

/// The usual branches, the first of them as `with` leaves it.
pub fn garden(with: impl FnOnce(&mut Branch)) -> Project {
    let mut first = here("lantern-light", "Lanterns flicker in the wind", 34);
    with(&mut first);
    let mut second = here("pond", "Fish follow the lantern", 60 * 26);
    here_of(&mut second).tree.new = 2;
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

pub fn here_of(branch: &mut Branch) -> &mut Here {
    branch.here.as_mut().expect("a folder")
}

/// With what somebody changed on a side branch.
pub fn sent(branch: &mut Branch) {
    here_of(branch).tree.own = 2;
    here_of(branch).sent = Some(ago(3));
}

/// Three that aren't in the folder.
pub fn new_commits(branch: &mut Branch) {
    branch.tip = Some(Tip {
        commit: commit("Lanterns cast soft shadows"),
        subject: "Lanterns cast soft shadows".into(),
        author: "Agent".into(),
        committed: ago(12),
    });
    let here = here_of(branch);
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
}

pub fn scenes(data: &Snapshot) -> Vec<Scene> {
    let of = |project: Project| branches::inbox(data, project);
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
    let changed = |b: &mut Branch| here_of(b).tree.changed = changes();
    let new = new_commits;
    let failed = |heading, text: &str, decision| Problem::Failed {
        heading,
        text: text.into(),
        decision,
    };
    let nearest = branches::id_of(branches::BEFORE);
    let misfit = Decision::OpenAnyway(Misfit {
        file: "bin/libgarden.dylib".into(),
        why: NoFit::Other,
        made_from: vec!["native".into(), "modules/water".into()],
        nearest: Some(nearest.clone()),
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
                    release: None,
                    step: "making /home/demo/Rampe/garden/lantern-light".into(),
                    stopping: false,
                });
                b.here = None;
            },
            still,
        ),
        page(
            "101-branch-open",
            &|b| here_of(b).tree.running = true,
            still,
        ),
        page(
            "102-branch-open-changed",
            &|b| {
                here_of(b).tree.running = true;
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
                here_of(b).tree.running = true;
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
                here_of(b).tree.new = 4;
                here_of(b).tree.rewritten = true;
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
                here_of(b).tree.changed.insert(0, file);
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
                here_of(b).tree.new = 4;
                here_of(b).tree.rewritten = true;
            },
            |window, cx| window.click("again", cx),
        ),
        page(
            "117-branch-details",
            &|b| {
                let placed = Placed {
                    release: nearest.clone(),
                    from: "bin/libgarden.dylib".into(),
                    fit: Fit::Same,
                    sha256: "0".repeat(64),
                    made_from: Vec::new(),
                    recipe: None,
                };
                here_of(b).tree.files = [("bin/libgarden.dylib".to_owned(), placed)].into();
            },
            still,
        ),
        page(
            "118-branch-gone",
            &|b| {
                b.tip = None;
                here_of(b).tree.gone = true;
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
                here_of(b).tree.changed = files.collect();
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
            "121-branch-others",
            of(garden(changed)),
            Some(Pick::Branch(first.clone())),
            |window, cx| {
                window.click("others-garden", cx);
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
        here_of(b).tree.running = true;
        here_of(b).sent = Some(ago(6));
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
            here_of(b).tree.running = true;
            b.remarks = vec!["What you sent before is not in it, because nobody has taken it over into “lantern-light” yet: rampe/lantern-light/1.".into()];
        },
        still,
    ));
    scenes.push(page(
        "135-branch-trouble",
        &|b| {
            here_of(b).tree.trouble = Some("the folder /home/demo/Rampe/garden/lantern-light has another name now, /home/demo/Rampe/garden/lantern-old. Give it back the one that it had".into());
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
        repository: false,
        aside: None,
    };
    let removing = |name, target: Removable, files: Vec<OnlyHere>, changes: Vec<Change>| {
        let pick = match &target {
            Removable::Folder(at) => Pick::Branch(at.clone()),
            Removable::Project(name) => Pick::Project(name.clone()),
        };
        let sizes = [4_100, 12_300, 2_400_000, 0];
        let changes = changes.into_iter().zip(sizes).collect();
        let leaving = Leaving {
            target,
            files,
            changes,
        };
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
    let addon = OnlyHere {
        repository: true,
        aside: None,
        ..only_here("lantern-light", "addons/dialogue/", 3_100_000)
    };
    let folder_of_first = || Removable::Folder(first.clone());
    scenes.push(removing(
        "115-branch-remove",
        folder_of_first(),
        Vec::new(),
        Vec::new(),
    ));
    scenes.push(removing(
        "137-branch-remove-files",
        folder_of_first(),
        [caches.clone(), vec![addon]].concat(),
        Vec::new(),
    ));
    let of_aside = OnlyHere {
        aside: Some(aside(4, None).id),
        ..only_here("lantern-light", "scenes/garden/gate.tscn", 5_200)
    };
    scenes.push(removing(
        "191-aside-branch-remove",
        folder_of_first(),
        vec![of_aside, caches[0].clone()],
        changes(),
    ));
    let mut all = caches;
    all.push(only_here("pond", ".godot/", 960_000_000));
    scenes.push(removing(
        "138-project-remove",
        Removable::Project(game()),
        all,
        Vec::new(),
    ));
    scenes.push(page(
        "139-branch-kept",
        &|b| {
            changed(b);
            let kept = folder().join("lantern-light (kept)");
            here_of(b).tree.kept = vec![
                kept.join("scenes/garden/lantern.tscn"),
                kept.join("textures/moss_albedo.png"),
            ];
        },
        still,
    ));
    scenes.push(page(
        "140-branch-new-changed-open",
        &|b| {
            new(b);
            changed(b);
            here_of(b).tree.running = true;
        },
        still,
    ));
    scenes.push(page("180-aside-branch", &set_aside, still));
    scenes.push(page(
        "181-aside-branch-changed",
        &|b| {
            set_aside(b);
            here_of(b).tree.changed = changes()[2..].to_vec();
        },
        still,
    ));
    scenes.push(page("182-aside-branch-unfit", &unfit, still));
    scenes.push(page(
        "183-aside-branch-open",
        &|b| {
            set_aside(b);
            here_of(b).tree.changed = changes()[2..].to_vec();
            here_of(b).tree.running = true;
        },
        still,
    ));
    scenes.push(page(
        "184-aside-branch-sent-as-it-was",
        &|b| b.sent_as_it_was = vec!["rampe/lantern-light/2".into()],
        still,
    ));
    scenes.push(page(
        "185-aside-branch-discarded",
        &|b| discarded(b, changes()),
        still,
    ));
    scenes.push(page(
        "186-aside-branch-one-discarded",
        &|b| {
            discarded(b, changes()[..1].to_vec());
            here_of(b).tree.changed = changes()[1..].to_vec();
        },
        still,
    ));
    scenes.push(page("187-aside-branch-hover", &changed, |window, cx| {
        window.hover(("changed-file", 1usize), cx)
    }));
    scenes.push(page(
        "188-aside-branch-many",
        &|b| {
            let more = [30, 60 * 5, 60 * 26, 60 * 50, 60 * 80];
            set_aside(b);
            let more = more.map(|minutes| aside(minutes, None));
            here_of(b).tree.aside.extend(more);
            here_of(b).tree.aside[1].files = changes();
            here_of(b).tree.aside[1].commits = 1;
        },
        still,
    ));
    let menu: Press = |window, cx| window.click("more-of-branch", cx);
    scenes.push(page(
        "189-aside-branch-menu",
        &|b| {
            discarded(b, changes()[..1].to_vec());
            changed(b);
        },
        menu,
    ));
    scenes.push(page(
        "190-aside-branch-menu-open",
        &|b| {
            changed(b);
            here_of(b).tree.running = true;
        },
        menu,
    ));
    let mut shown = page(
        "192-aside-branch-old-discarded",
        &|b| {
            let mut gone = aside(60 * 24 * 3, None);
            gone.discarded = Some(gone.at);
            here_of(b).tree.aside = vec![gone];
        },
        still,
    );
    shown.look = Box::new(|view, window, cx| {
        let at = At::new(&game(), "lantern-light");
        view.show_pick(Pick::Branch(at.clone()), window, cx);
        view.show_discarded(at, true, cx);
    });
    scenes.push(shown);
    scenes.push(page("193-aside-branch-left", &left, still));
    let rewritten = |b: &mut Branch| {
        sent(b);
        changed(b);
        here_of(b).tree.new = 4;
        here_of(b).tree.rewritten = true;
    };
    scenes.push(page(
        "194-aside-branch-rewritten-again",
        &rewritten,
        |window, cx| window.click("again", cx),
    ));
    scenes.push(page(
        "195-aside-branch-rewritten-apart",
        &|b| {
            rewritten(b);
            b.problem = Some(Problem::Rewritten);
        },
        still,
    ));
    let text = "The files captures/evening.mov (184 MB) are large. Git keeps them";
    scenes.push(page(
        "196-aside-branch-large",
        &|b| {
            set_aside(b);
            let id = aside(4, None).id;
            let decision = Decision::SendAside(id);
            let text = rampe_ui::project::explain(text, Some(&decision));
            b.problem = Some(failed("It wasn't sent", &text, Some(decision)));
        },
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
        look: Box::new(|view, window, cx| {
            view.show_release(branches::id_of(branches::FIRST), window, cx);
        }),
        then: Some(later(1)),
        size: (860., 520.),
        ..scene("130-branch-later", later(0), None, |window, cx| {
            window.click("search", cx);
            window.input("light", cx);
        })
    });
    for (name, wide) in [
        ("127-branch-changed-narrow", "103-branch-changed"),
        ("128-branch-conflict-narrow", "108-branch-conflict"),
        ("129-project-narrow", "122-project"),
        ("197-aside-branch-narrow", "181-aside-branch-changed"),
        ("198-aside-branch-unfit-narrow", "182-aside-branch-unfit"),
        ("199-aside-branch-open-narrow", "183-aside-branch-open"),
        (
            "200-aside-branch-discarded-narrow",
            "186-aside-branch-one-discarded",
        ),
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
