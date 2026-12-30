//! The page of a release that names a branch: opening it as a folder, and what is in the way of
//! that. What there is to do about the folder itself is the same as on the page of the branch.

use gpui_kit::{
    AnyElement, Context, Div, Role, SharedString, TestSupportExt,
    component::{
        ActiveTheme, Disableable, Sizable,
        button::{Button, ButtonVariants},
        h_flex, v_flex,
    },
    div,
    prelude::*,
    px,
};
use rampe_core::project::Whereabouts;

use super::super::parts::{self, muted, status};
use super::super::projects::{Pick, remarks};
use super::super::{Launcher, Section};
use crate::model::{Action, Checkout, Release, Run, Snapshot, State, groups};
use crate::project::{Branch, Decision, Do, Press, Problem, Stand, Work, press};

/// Why a release doesn't open as its branch, and what to do about it.
struct Instead {
    heading: &'static str,
    text: String,
    button: Option<Button>,
}

impl Launcher {
    /// The main button, what a press does, and what else can be done with the release.
    pub(super) fn open_as_branch(
        &self,
        release: &Release,
        stand: Option<&Stand>,
        cx: &mut Context<Self>,
    ) -> Div {
        let projects = &self.data.projects;
        let branch = self.data.branch_of(release);
        let at = stand.and_then(|stand| stand.at.clone());
        let label = stand.map_or_else(|| "Open".to_owned(), |stand| projects.label(stand));
        let Press {
            text,
            ready,
            older_opens,
        } = match stand {
            Some(stand) => press(stand, branch),
            None => Press {
                text: "Looking at the projects on this computer.".into(),
                ready: false,
                older_opens: false,
            },
        };
        let work = branch.and_then(|branch| branch.work.as_ref());
        let is_opening = matches!(work, Some(Work::Opening { .. }));
        let primary = match (work, &at) {
            (Some(Work::Opening { stopping, .. }), Some(at)) => {
                self.stop_opening(at, *stopping, cx)
            }
            _ => {
                let id = release.id.clone();
                Button::new("open-release")
                    .primary()
                    .large()
                    .min_w(px(132.))
                    .label(label.clone())
                    .disabled(!ready || work.is_some())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_release(&id, false, window, cx);
                    }))
            }
        };
        let needs_a_file = branch.is_some_and(|b| {
            let is_misfit = matches!(
                b.problem,
                Some(Problem::Failed {
                    decision: Some(Decision::OpenAnyway(_)),
                    ..
                })
            );
            is_misfit && self.data.shows_problem(release, b)
        });
        let text = match work {
            // It says so where its button is.
            Some(Work::Sending | Work::Getting) => String::new(),
            Some(_) => branch.and_then(Branch::doing).unwrap_or_default(),
            None if needs_a_file && ready => {
                "It needs a file that no release has yet. Opening it again looks for one.".into()
            }
            None => text,
        };
        // About the last time that this one was opened.
        let remarks = branch
            .filter(|b| b.opened.as_ref().is_none_or(|opened| *opened == release.id))
            .map(|branch| remarks(branch, cx))
            .unwrap_or_default();
        let (beside, below) = self.builds(release, &label, cx);
        v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(primary)
                    .children(beside)
                    .child(self.more(release, cx)),
            )
            .when(!text.is_empty(), |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .when(is_opening, |this| this.child(parts::busy(cx)))
                        .child(status("branch-state", text, cx).flex_1().min_w_0()),
                )
            })
            .children(
                older_opens
                    .then(|| self.older_release(release, cx))
                    .flatten(),
            )
            .children(remarks)
            .children(below)
    }

    /// The buttons for its builds, for beside the main one, and what belongs below them. One that
    /// is called like the main one would only be mistaken for it.
    fn builds(
        &self,
        release: &Release,
        main: &str,
        cx: &mut Context<Self>,
    ) -> (Vec<Button>, Vec<AnyElement>) {
        let actions = release.details.iter().flat_map(|d| &d.actions);
        let actions: Vec<Action> = actions.filter(|a| a.label != main).cloned().collect();
        let is_running = self.latest_run().is_some_and(Run::is_running);
        let nothing = matches!(
            release.state,
            State::Expired | State::OtherPlatform | State::OnlyBranch | State::Refused { .. }
        );
        // The card of a run has its own buttons.
        if actions.is_empty() || nothing || is_running {
            return (Vec::new(), Vec::new());
        }
        if !matches!(release.state, State::Ready | State::BuiltHere) {
            // The line above it is about the branch.
            let state = format!("Its build: {}", release.explain());
            let state = status("build-state", state, cx).text_size(px(13.));
            let below = self
                .progress(release)
                .into_iter()
                .chain([state.into_any_element()])
                .chain(self.needs(release, cx))
                .chain(self.commands(release, cx));
            let below = below.collect();
            return (vec![self.primary(release, false, cx)], below);
        }
        let (plain, choosing): (Vec<_>, Vec<_>) =
            actions.into_iter().partition(|a| a.variants.is_empty());
        let beside = plain.iter().map(|a| self.other_action(release, a, a, cx));
        let beside = beside.collect();
        let below = groups(&choosing).into_iter().map(|group| {
            let buttons = group.iter();
            let buttons = buttons.map(|a| self.other_action(release, group[0], a, cx));
            let buttons: Vec<_> = buttons.collect();
            v_flex()
                .w_full()
                .gap_3()
                .pt_4()
                .children(self.variant_choice(release, group[0], true, cx))
                .child(h_flex().flex_wrap().gap_2().children(buttons))
                .into_any_element()
        });
        let below = below.collect();
        (beside, below)
    }

    /// What there is in the place of the main button, if the release doesn't open as its branch.
    /// `alone` if it has no build that could be started instead.
    pub(super) fn not_as_branch(
        &self,
        release: &Release,
        checkout: &Checkout,
        stand: &Stand,
        alone: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let projects = &self.data.projects;
        let url = checkout.repository.as_ref().map(ToString::to_string);
        let of_it = |other: &String| url.as_ref() == Some(other);
        let adding = projects.adding.as_ref();
        let adding = adding.filter(|a| of_it(&a.url) && stand.commit == Whereabouts::NoProject);
        let refused = projects.not_added.as_ref().filter(|n| of_it(&n.url));
        let refused = refused.filter(|_| stand.commit == Whereabouts::NoProject);
        let mut instead = self.instead(release, checkout, stand, alone, cx);
        if adding.is_some() {
            instead.text = format!(
                "This is the branch “{}” of the repository that Rampe gets now. After that, you can open this release.",
                checkout.branch
            );
        }
        let shown = match alone {
            true => v_flex()
                .w_full()
                .gap_3()
                .child(
                    h_flex()
                        .gap_2()
                        .children(
                            instead
                                .button
                                .filter(|_| adding.is_none())
                                .map(|b| b.large()),
                        )
                        .child(self.more(release, cx)),
                )
                .child(status("not-as-branch", instead.text, cx)),
            false => {
                let button = instead.button.filter(|_| adding.is_none());
                parts::calm(instead.heading, "not-as-branch", instead.text, None, cx)
                    .children(button.map(|button| h_flex().child(button)))
            }
        };
        v_flex()
            .w_full()
            .gap_4()
            .child(shown)
            .children(adding.map(|adding| self.adding_now(adding, cx)))
            .children(refused.map(|r| self.explained("It wasn't added", &r.reason, cx)))
    }

    fn instead(
        &self,
        release: &Release,
        checkout: &Checkout,
        stand: &Stand,
        alone: bool,
        cx: &mut Context<Self>,
    ) -> Instead {
        let name = &checkout.branch;
        let branch = self.data.branch_of(release);
        let busy = branch.is_some_and(|b| b.work.is_some() || b.is_running());
        match (stand.commit, &stand.how) {
            (Whereabouts::NoProject, _) => {
                let url = checkout.repository.clone();
                let text = match &url {
                    Some(_) => format!(
                        "This is the branch “{name}” of a repository that isn't added here. Add it to open this release and to send back what you change."
                    ),
                    None => format!(
                        "This is the branch “{name}” of a repository that isn't added here. Ask whoever published it for the address. With that, you can open this release and send back what you change."
                    ),
                };
                let button = Button::new("add-its-project")
                    .label("Add project…")
                    .disabled(self.data.projects.adding.is_some())
                    .on_click(cx.listener(move |this, _, window, cx| match &url {
                        Some(url) => this.offer_address(url.clone(), window, cx),
                        None => this.show_pick(Pick::Add, window, cx),
                    }));
                Instead {
                    heading: "Its project isn't on this computer",
                    text,
                    button: Some(match alone {
                        true => button.primary(),
                        false => button.outline(),
                    }),
                }
            }
            (Whereabouts::NotOnBranch, _) => {
                let here = branch.and_then(|branch| branch.here.as_ref());
                let is_behind = here.is_some_and(|here| here.tree.rewritten);
                let still = match stand.is_in_folder() {
                    true => {
                        " Your folder still has them. To go on with what the branch is now, start again."
                    }
                    false => "",
                };
                let text = format!(
                    "“{name}” was rewritten since, and doesn't have the commits of this release any more.{still}"
                );
                // With a folder that is behind too, the way on is to start again. If there is
                // something of the person in it, that is said below.
                let button = match (is_behind, branch, stand.at.clone()) {
                    (false, _, Some(at)) if !stand.is_in_folder() => {
                        let button = Button::new("open-as-it-is").outline();
                        let button = button.label("Open the branch as it is now");
                        // Its own page shows how that goes.
                        Some(button.disabled(busy).on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.show_pick(Pick::Branch(at.clone()), window, cx);
                                this.open_branch(at.clone(), false, window, cx);
                            },
                        )))
                    }
                    (true, Some(branch), Some(at)) if !branch.is_stuck() => {
                        let button = Button::new("again").outline().label("Start again…");
                        let button = button.disabled(busy || branch.is_unsent());
                        Some(button.on_click(cx.listener(move |this, _, window, cx| {
                            this.start_again(at.clone(), window, cx);
                        })))
                    }
                    _ => None,
                };
                Instead {
                    heading: "This branch was rewritten",
                    text,
                    button,
                }
            }
            (Whereabouts::OnNoBranch, _) => Instead {
                heading: "It is on no branch any more",
                text: format!(
                    "No branch of the repository has the commits of this release, so it can't be opened as one. Ask whoever published it to push “{name}”."
                ),
                button: None,
            },
            (_, how) => Instead {
                heading: "It doesn't open as a branch here",
                text: match how {
                    Some(Err(why)) => crate::model::sentence(&format!("this release {why}")),
                    _ => String::new(),
                },
                button: None,
            },
        }
    }

    /// Somebody turns to a program that they open. What it leaves is asked for when it ends.
    pub(in super::super) fn open_release(
        &mut self,
        id: &rampe_core::store::ReleaseRef,
        anyway: bool,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        // The button may be older than the data.
        let Some(stand) = self.data.stand(id).filter(Stand::opens) else {
            return;
        };
        let Some(at) = stand.at.clone() else {
            return;
        };
        let branch = self.data.projects.branch(&at);
        if branch.is_some_and(|b| b.work.is_some()) || !press(&stand, branch).ready {
            return;
        }
        self.forget_log();
        self.turn_to_app(window, cx);
        self.do_project(Do::OpenRelease {
            release: id.clone(),
            at,
            anyway,
        });
    }

    /// The way to the newest release of its branch.
    pub(super) fn newer_release(&self, release: &Release, cx: &mut Context<Self>) -> Option<Div> {
        let newer = self.data.newer(release)?;
        let text = "There is a newer release of this branch:";
        Some(way_to("newer-release", text, newer, cx))
    }

    /// The way to the release that the folder is at, while this one has to wait.
    fn older_release(&self, release: &Release, cx: &mut Context<Self>) -> Option<Div> {
        let here = self.data.branch_of(release)?.here.as_ref()?;
        let older = self.data.release(&here.tree.release.as_ref()?.name)?;
        let opens = self.data.stand(&older.id).is_some_and(|s| s.is_in_folder());
        let text = "The one in the folder still opens as it is:";
        (opens && older.id != release.id).then(|| way_to("older-release", text, older, cx))
    }

    /// Whether the page is the one of a release from this address that has no project yet.
    pub(in super::super) fn is_waiting_for(&self, url: &str, data: &Snapshot) -> bool {
        let release = self.release.as_ref().and_then(|id| data.release(id));
        let checkout = release.and_then(|r| r.details.as_ref()?.checkout.as_ref());
        let repository = checkout.and_then(|c| c.repository.as_ref());
        self.section == Section::Releases && repository.is_some_and(|r| r.as_str() == url)
    }
}

/// A line that leads to another release.
fn way_to(
    name: &'static str,
    text: &'static str,
    other: &Release,
    cx: &mut Context<Launcher>,
) -> Div {
    let id = other.id.clone();
    let theme = cx.theme();
    let label = SharedString::from(format!("“{}”", other.title));
    h_flex().flex_wrap().gap_x_1().child(muted(text, cx)).child(
        div()
            .id(name)
            .role(Role::Link)
            .aria_label(label.clone())
            .test_support()
            .cursor_pointer()
            .text_color(theme.link)
            .hover(|s| s.underline())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show_release(id.clone(), window, cx);
            }))
            .child(label),
    )
}
