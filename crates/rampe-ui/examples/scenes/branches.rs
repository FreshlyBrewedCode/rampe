//! Releases that are a branch, in every state. The project is the one of the other scenes, and
//! what somebody sees is made of the same parts. `tests/projects.rs` shows that the engine says
//! the same.

use rampe_core::project::{BranchRelease, Whereabouts};
use rampe_core::store::ReleaseRef;
use rampe_core::{Misfit, NoFit};
use rampe_ui::model::{Action, Checkout, Details, Library, Release, Snapshot, State};
use rampe_ui::project::{
    Adding, At, Branch, Decision, NotAdded, Problem, Project, Projects, Stand, Work,
};

use super::projects::{
    URL, ago, changes, commit, discarded, game, garden, here_of, left, new_commits, project, sent,
    set_aside, unfit,
};
use super::*;

/// The newest one of a branch that has two, and the one before it.
const NEWEST: &str = "Softer light under the lanterns";
pub const BEFORE: &str = "Lanterns flicker in the wind";
pub const FIRST: &str = "Moss grows where it is damp";
const NARROW: (f32, f32) = (860., 520.);

pub fn id_of(title: &str) -> ReleaseRef {
    let release = format!("20261229-101200-{}", &commit(title)[..6]);
    ReleaseRef {
        source: "lab".parse().expect("a source"),
        app: game(),
        release: release.parse().expect("a release"),
    }
}

fn made(title: &str, branch: &str, minutes: i64, notes: &str) -> Release {
    let commit = commit(title);
    Release {
        id: id_of(title),
        app: "Garden".into(),
        title: title.into(),
        state: State::OnlyBranch,
        pinned: false,
        details: Some(Details {
            version: commit[..10].into(),
            notes: notes.into(),
            created: ago(minutes),
            commit: Some(rampe_core::model::Commit {
                id: commit,
                dirty: false,
            }),
            checkout: Some(Checkout {
                branch: branch.into(),
                repository: Some(URL.parse().expect("an address")),
            }),
            revision: None,
            key: "SHA256:7b0PzN2qkE1wLxVd5tGmRc9uYhKfAs3oJiTe6QnXvWg".into(),
            size: 0,
            actions: Vec::new(),
            variants: Vec::new(),
            targets: Vec::new(),
            source: None,
            source_is_gone: false,
            built_on: None,
            needs: None,
            building: None,
        }),
        activity: None,
        ahead: None,
        problem: None,
        opened: false,
        stored: true,
    }
}

fn releases() -> Vec<Release> {
    let mut releases = vec![
        made(
            NEWEST,
            "lantern-light",
            12,
            "The lanterns light the path now and not the whole wall.\n\n## What to look at\n\n- Is the path bright enough to walk on at dusk?\n- `scenes/garden/lantern.tscn` has the warmth. Try what you like better.\n- Move the stones if the light falls next to them.",
        ),
        made(
            FIRST,
            "moss-on-stone",
            40,
            "Moss grows on the side of the stones that is away from the sun.\n\n- Paint more of it with the brush in `tools/moss`.\n- Is it too green next to the pond?",
        ),
        made(
            BEFORE,
            "lantern-light",
            60 * 5,
            "The flames move, and the shadows with them. Is it calm enough?",
        ),
        made("Fish follow the lantern", "pond", 60 * 26, "Three of them."),
        made(
            "Rain on leaves and on stone",
            "rain-sound",
            60 * 50,
            "Two sounds.",
        ),
        made(
            "A first teahouse",
            "teahouse",
            60 * 24 * 6,
            "Only the walls.",
        ),
    ];
    for old in &mut releases[2..] {
        old.opened = true;
    }
    releases
}

/// How they all stand if the folder of `lantern-light` is at the one before the newest.
fn stands() -> std::collections::BTreeMap<ReleaseRef, Stand> {
    let stand = |title, branch: &str, brings| {
        let stand = Stand {
            at: Some(At::new(&game(), branch)),
            commit: Whereabouts::OnBranch,
            how: Some(Ok("Open in Godot".into())),
            brings,
        };
        (id_of(title), stand)
    };
    [
        stand(NEWEST, "lantern-light", Some(3)),
        stand(FIRST, "moss-on-stone", None),
        stand(BEFORE, "lantern-light", Some(0)),
        stand("Fish follow the lantern", "pond", Some(0)),
        stand("Rain on leaves and on stone", "rain-sound", None),
        stand("A first teahouse", "teahouse", None),
    ]
    .into()
}

/// What a person finds who has this project, with what agents have published from it.
pub fn inbox(data: &Snapshot, project: Project) -> Snapshot {
    let mut releases = releases();
    releases.extend(data.releases().iter().cloned());
    let mut projects = Projects {
        all: vec![project],
        stands: stands(),
        looked: true,
        ..Projects::default()
    };
    projects.name_branches(&releases);
    Snapshot {
        projects,
        library: Library::Open(releases),
        ..data.clone()
    }
}

/// The folder has this one.
fn at(branch: &mut Branch, title: &str) {
    here_of(branch).tree.release = Some(BranchRelease {
        name: id_of(title),
        title: title.into(),
    });
}

fn first(data: &mut Snapshot) -> &mut Branch {
    let all = data.projects.all[0].branches.iter_mut();
    let mut found = all.filter(|b| b.at.branch == "lantern-light");
    found.next().expect("the branch")
}

fn stand<'a>(data: &'a mut Snapshot, title: &str) -> &'a mut Stand {
    data.projects.stands.get_mut(&id_of(title)).expect("one")
}

fn of<'a>(data: &'a mut Snapshot, title: &str) -> &'a mut Release {
    let Library::Open(releases) = &mut data.library else {
        panic!("no releases");
    };
    let id = id_of(title);
    releases.iter_mut().find(|r| r.id == id).expect("one")
}

pub fn scenes(data: &Snapshot) -> Vec<Scene> {
    // The folder is at the one before the newest, and nothing was changed in it.
    let mut behind = inbox(data, garden(|branch| at(branch, BEFORE)));
    new_commits(first(&mut behind));
    // It has the newest.
    let mut current = inbox(data, garden(|branch| at(branch, NEWEST)));
    stand(&mut current, NEWEST).brings = Some(0);
    of(&mut current, NEWEST).opened = true;
    // Nothing of the repository is on this computer.
    let mut nobody = inbox(data, project(Vec::new()));
    nobody.projects = Projects {
        looked: true,
        ..Projects::default()
    };
    // The project is there, and no folder.
    let mut bare = inbox(data, garden(|_| {}));
    for branch in &mut bare.projects.all[0].branches {
        branch.here = None;
    }
    for stand in bare.projects.stands.values_mut() {
        stand.brings = None;
    }
    if let Library::Open(releases) = &mut bare.library {
        releases.iter_mut().for_each(|r| r.opened = false);
    }

    let still: Press = |_, _| {};
    let scene = |name, data: &Snapshot, title: &str, press: Press| {
        let id = id_of(title);
        Scene {
            name,
            data: data.clone(),
            look: Box::new(move |view, window, cx| view.show_release(id.clone(), window, cx)),
            press,
            size: SIZE,
            then: None,
        }
    };
    let with = |data: &Snapshot, change: &dyn Fn(&mut Snapshot)| {
        let mut data = data.clone();
        change(&mut data);
        data
    };
    let words: Press = |window, cx| {
        window.click("words-area", cx);
        window.input(
            "The lantern was too bright against the moss, and I added a few stones to the path.",
            cx,
        );
    };
    let changed = |data: &mut Snapshot| here_of(first(data)).tree.changed = changes();
    let running = |data: &mut Snapshot| here_of(first(data)).tree.running = true;
    let gone = |data: &mut Snapshot| {
        first(data).tip = None;
        here_of(first(data)).tree.gone = true;
    };
    let failed = |data: &mut Snapshot, heading, text: &str, decision| {
        first(data).problem = Some(Problem::Failed {
            heading,
            text: text.into(),
            decision,
        });
        first(data).problem_of = Some(id_of(NEWEST));
    };
    let misfit = Decision::OpenAnyway(Misfit {
        file: "bin/libgarden.dylib".into(),
        why: NoFit::Other,
        made_from: vec!["native".into(), "modules/water".into()],
        nearest: Some(id_of(BEFORE)),
    });
    let left_behind = |commit| {
        move |data: &mut Snapshot| {
            let stand = stand(data, BEFORE);
            (stand.commit, stand.how, stand.brings) = (commit, None, None);
            first(data).here = None;
            self::stand(data, NEWEST).brings = None;
        }
    };
    let build = |state: State, label: &'static str| {
        move |data: &mut Snapshot| {
            let release = of(data, NEWEST);
            release.state = state.clone();
            let details = release.details.as_mut().expect("the details");
            details.size = 212_400_000;
            details.targets = vec!["macos-arm64".into()];
            details.actions = vec![Action {
                id: "play".parse().expect("an action"),
                label: label.into(),
                variants: Vec::new(),
                default_variant: None,
                requires_variant: false,
            }];
        }
    };

    let mut scenes = vec![
        scene("141-inbox-first-time", &bare, NEWEST, still),
        scene("142-inbox-new-branch", &behind, FIRST, still),
        scene("143-inbox-next", &behind, NEWEST, still),
        scene(
            "144-inbox-opening",
            &with(&behind, &|data| {
                first(data).work = Some(Work::Opening {
                    release: Some(id_of(NEWEST)),
                    step: "getting the 3 new commits".into(),
                    stopping: false,
                });
            }),
            NEWEST,
            still,
        ),
        scene("145-inbox-open", &with(&current, &running), NEWEST, still),
        scene(
            "146-inbox-open-changed",
            &with(&current, &|data| {
                running(data);
                changed(data);
            }),
            NEWEST,
            still,
        ),
        scene(
            "147-inbox-changed",
            &with(&current, &changed),
            NEWEST,
            words,
        ),
        scene(
            "148-inbox-sent",
            &with(&current, &|data| sent(first(data))),
            NEWEST,
            still,
        ),
        scene(
            "149-inbox-next-unsent",
            &with(&behind, &changed),
            NEWEST,
            still,
        ),
        scene(
            "150-inbox-next-while-open",
            &with(&behind, &running),
            NEWEST,
            still,
        ),
        scene(
            "151-inbox-conflict",
            &with(&behind, &|data| {
                sent(first(data));
                let files = vec!["scenes/garden/lantern.tscn".into()];
                first(data).problem = Some(Problem::Conflict { files });
                first(data).problem_of = Some(id_of(NEWEST));
            }),
            NEWEST,
            still,
        ),
        scene(
            "152-inbox-rewritten",
            &with(&behind, &|data| {
                sent(first(data));
                here_of(first(data)).tree.rewritten = true;
            }),
            NEWEST,
            still,
        ),
        scene(
            "153-inbox-left-behind",
            &with(&behind, &left_behind(Whereabouts::NotOnBranch)),
            BEFORE,
            still,
        ),
        scene(
            "154-inbox-on-no-branch",
            &with(&behind, &left_behind(Whereabouts::OnNoBranch)),
            BEFORE,
            still,
        ),
        scene(
            "155-inbox-misfit",
            &with(&current, &|data| {
                let text = rampe_ui::project::explain("", Some(&misfit));
                let heading = "No release fits this branch yet";
                failed(data, heading, &text, Some(misfit.clone()));
            }),
            NEWEST,
            still,
        ),
        scene(
            "156-inbox-network",
            &with(&behind, &|data| {
                let text = "Git could not ask the repository: Could not resolve host: github.com.";
                failed(data, "It didn't open", text, None);
            }),
            NEWEST,
            still,
        ),
        scene("157-inbox-no-project", &nobody, NEWEST, still),
        scene("158-inbox-add-project", &nobody, NEWEST, |window, cx| {
            window.click("add-its-project", cx);
        }),
        scene(
            "159-inbox-adding",
            &with(&nobody, &|data| {
                data.projects.adding = Some(Adding {
                    name: game(),
                    url: URL.into(),
                    how_far: Some("45%, 212.40 MiB".into()),
                    stopping: false,
                });
            }),
            NEWEST,
            still,
        ),
        scene(
            "160-inbox-not-added",
            &with(&nobody, &|data| {
                data.projects.not_added = Some(NotAdded {
                    url: URL.into(),
                    reason: "Git could not ask the repository: remote: Repository not found."
                        .into(),
                });
            }),
            NEWEST,
            still,
        ),
        scene(
            "161-inbox-no-address",
            &with(&nobody, &|data| {
                let details = of(data, NEWEST).details.as_mut().expect("the details");
                details.checkout.as_mut().expect("a branch").repository = None;
            }),
            NEWEST,
            still,
        ),
        scene(
            "162-inbox-with-build",
            &with(&behind, &build(State::Ready, "Play")),
            NEWEST,
            still,
        ),
        scene(
            "163-inbox-build-to-download",
            &with(&behind, &build(State::Available, "Play")),
            NEWEST,
            still,
        ),
        scene(
            "164-inbox-build-no-project",
            &with(&nobody, &build(State::Ready, "Play")),
            NEWEST,
            still,
        ),
        scene("165-inbox-older", &behind, BEFORE, still),
        scene(
            "166-inbox-cannot-open",
            &with(&bare, &|data| {
                let why = "has a rampe.toml that has no [checkout], which says how to open it";
                stand(data, NEWEST).how = Some(Err(why.into()));
            }),
            NEWEST,
            still,
        ),
        scene(
            "167-inbox-crashed",
            &with(&current, &|data| {
                first(data).problem = Some(Problem::Ended {
                    heading: "It crashed with signal 11".into(),
                });
                first(data).opened = Some(id_of(NEWEST));
                data.projects.log = Some((
                    first(data).at.clone(),
                    "[rampe: tools/edit]\nERROR: Condition \"!is_inside_tree()\" is true.\n".into(),
                ));
            }),
            NEWEST,
            still,
        ),
        scene(
            "168-inbox-more",
            &with(&current, &|data| sent(first(data))),
            NEWEST,
            |window, cx| window.click("more", cx),
        ),
        scene(
            "175-inbox-squashed",
            &with(&current, &|data| {
                gone(data);
                (stand(data, NEWEST).commit, stand(data, NEWEST).how) =
                    (Whereabouts::OnNoBranch, None);
            }),
            NEWEST,
            still,
        ),
        scene(
            "176-inbox-rewritten-in-folder",
            &with(&current, &|data| {
                here_of(first(data)).tree.rewritten = true;
                (stand(data, NEWEST).commit, stand(data, NEWEST).how) =
                    (Whereabouts::NotOnBranch, None);
            }),
            NEWEST,
            still,
        ),
        scene(
            "177-inbox-rewritten-gone",
            &with(&behind, &|data| {
                sent(first(data));
                gone(data);
                first(data).problem = Some(Problem::Rewritten);
                first(data).problem_of = Some(id_of(NEWEST));
            }),
            NEWEST,
            still,
        ),
        scene(
            "178-inbox-conflict-gone-unsent",
            &with(&behind, &|data| {
                changed(data);
                gone(data);
                let files = vec!["scenes/garden/lantern.tscn".into()];
                first(data).problem = Some(Problem::Conflict { files });
                first(data).problem_of = Some(id_of(NEWEST));
            }),
            NEWEST,
            still,
        ),
        // The same press as in 149, half an hour later.
        scene(
            "210-aside-inbox-open",
            &with(&current, &|data| {
                set_aside(first(data));
                running(data);
            }),
            NEWEST,
            still,
        ),
        scene(
            "211-aside-inbox-closed",
            &with(&current, &|data| {
                set_aside(first(data));
                changed(data);
            }),
            NEWEST,
            still,
        ),
        scene(
            "212-aside-inbox-unfit",
            &with(&current, &|data| {
                unfit(first(data));
                first(data).problem_of = Some(id_of(NEWEST));
            }),
            NEWEST,
            still,
        ),
        scene(
            "213-aside-inbox-left",
            &with(&current, &|data| {
                left(first(data));
                running(data);
            }),
            NEWEST,
            still,
        ),
        scene(
            "214-aside-inbox-discarded",
            &with(&current, &|data| discarded(first(data), changes())),
            NEWEST,
            still,
        ),
        scene(
            "215-aside-inbox-next-rewritten-unsent",
            &with(&behind, &|data| {
                sent(first(data));
                changed(data);
                let tree = &mut here_of(first(data)).tree;
                (tree.rewritten, tree.unsent_work) = (true, 1);
            }),
            NEWEST,
            still,
        ),
        scene(
            "216-aside-inbox-rewritten-apart",
            &with(&behind, &|data| {
                sent(first(data));
                changed(data);
                here_of(first(data)).tree.rewritten = true;
                first(data).problem = Some(Problem::Rewritten);
                first(data).problem_of = Some(id_of(NEWEST));
            }),
            NEWEST,
            still,
        ),
        scene(
            "222-aside-inbox-failed",
            &with(&current, &|data| {
                let text = "lab can't be reached, and bin/libgarden.dylib comes from there.";
                failed(data, "It didn't open", text, None);
                set_aside(first(data));
                first(data).aside_all_the_same = true;
            }),
            NEWEST,
            still,
        ),
        // Core looks for the file before anything goes aside.
        scene(
            "223-aside-inbox-misfit",
            &with(&behind, &|data| {
                let text = rampe_ui::project::explain("", Some(&misfit));
                let heading = "No release fits this branch yet";
                failed(data, heading, &text, Some(misfit.clone()));
                changed(data);
            }),
            NEWEST,
            still,
        ),
        scene(
            "217-aside-inbox-menu",
            &with(&current, &changed),
            NEWEST,
            |window, cx| window.click("more", cx),
        ),
        Scene {
            look: on_section(Section::Projects),
            ..scene("169-project-no-folder", &bare, NEWEST, still)
        },
    ];
    for (name, wide) in [
        ("170-inbox-next-narrow", "143-inbox-next"),
        ("171-inbox-changed-narrow", "147-inbox-changed"),
        ("172-inbox-conflict-narrow", "151-inbox-conflict"),
        ("173-inbox-no-project-narrow", "157-inbox-no-project"),
        ("174-inbox-left-behind-narrow", "153-inbox-left-behind"),
        (
            "179-inbox-rewritten-gone-narrow",
            "177-inbox-rewritten-gone",
        ),
        ("218-aside-inbox-next-narrow", "149-inbox-next-unsent"),
        ("219-aside-inbox-open-narrow", "210-aside-inbox-open"),
        ("220-aside-inbox-unfit-narrow", "212-aside-inbox-unfit"),
        ("221-aside-inbox-left-narrow", "213-aside-inbox-left"),
    ] {
        let found = scenes.iter().find(|s| s.name == wide).expect("the scene");
        let title = match wide.contains("left-behind") {
            true => BEFORE,
            false => NEWEST,
        };
        scenes.push(Scene {
            size: NARROW,
            ..scene(name, &found.data, title, found.press)
        });
    }
    scenes
}
