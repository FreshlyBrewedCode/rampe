//! The page of a branch: opening it, what changed there, sending it, and what is new.

use gpui_kit::{
    App, Context, Div, Entity, FontWeight, Role, SharedString, TestSupportExt,
    assets::IconName as Lucide,
    component::{
        ActiveTheme, Disableable, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        input::Textarea,
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
        v_flex,
    },
    div,
    prelude::*,
    px,
};
use rampe_core::project::{Aside, Change, Fit};

use super::super::Launcher;
use super::super::parts::{self, dot, fact, mono, muted, part, status};
use super::{copied, copied_as, has_field, short};
use crate::model::{self, count};
use crate::project::{
    At, Branch, Decision, Do, Here, Left, Problem, Work, files_text, kind, left_text,
};

/// Changed files that are listed before somebody asks for all of them.
const FILES: usize = 10;

/// Files of something set aside that are named, and how many of those are shown at once.
const ASIDE_FILES: usize = 4;
const ASIDES: usize = 3;

/// Files that are named in a sentence.
const NAMED: usize = 6;

/// How this system calls the place that shows a folder.
pub(in super::super) const SHOW_FOLDER: &str = match cfg!(target_os = "macos") {
    true => "Show in Finder",
    false => "Show in folder",
};

impl Launcher {
    pub(super) fn branch_detail(&self, branch: &Branch, cx: &mut Context<Self>) -> Div {
        let here = branch.here.as_ref();
        v_flex()
            .child(self.branch_header(branch, cx))
            .child(self.opening(branch, cx))
            .children(self.about_folder(branch, true, true, cx))
            .children(here.and_then(|here| self.new_commits(branch, here, cx)))
            .children(self.what_it_printed(branch, cx))
            .children(here.map(|here| self.branch_facts(here, cx)))
    }

    /// Everything there is to say and to do about the folder of a branch, the same on its own page
    /// and on that of a release. `with_problem` is whether this page is the place for what went
    /// wrong last. Without `with_way_out`, the main button of this page starts again by itself.
    pub(in super::super) fn about_folder(
        &self,
        branch: &Branch,
        with_problem: bool,
        with_way_out: bool,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        let project = self.data.projects.project(&branch.at.project);
        let auto = project.is_some_and(|p| p.auto);
        let here = branch.here.as_ref();
        let trouble = here.and_then(|here| here.tree.trouble.clone());
        let trouble = trouble.map(|text| {
            parts::trouble(
                "The folder isn't as Rampe left it",
                model::sentence(&text),
                cx,
            )
        });
        let is_apart = branch.is_apart();
        // The way out of the other problem says it too.
        let gone = here.is_some_and(|here| here.tree.gone) && !(is_apart && with_problem);
        let gone = gone.then(|| {
            let text = "The repository doesn't have this branch any more. What is here stays, and can still be sent. When you don't need it any more, remove the folder.";
            status("gone", text.into(), cx)
        });
        // With a rewritten branch, that is the reason and says more.
        let problem = branch.problem.as_ref().filter(|_| with_problem);
        let problem = problem.filter(|_| !(branch.is_stuck() && is_apart));
        // That is said where it is set aside.
        let problem = problem.filter(|problem| !matches!(problem, Problem::Unfit { .. }));
        let left = branch.left.as_ref();
        // Whoever only reads why it didn't open would think that the changes are gone.
        let still_aside = (branch.aside_all_the_same && left.is_none()).then(|| {
            let text = "Your changes are set aside already. They are below, and nothing is lost.";
            status("aside-all-the-same", text.into(), cx)
        });
        let stuck = branch.is_stuck() && (with_way_out || is_apart);
        let parts = [
            trouble,
            gone,
            problem.map(|p| self.problem(branch, p, cx).children(still_aside)),
            left.map(|left| left_behind(branch, left, cx)),
            here.and_then(|here| kept(here, cx)),
            stuck.then(|| self.rewritten(branch, cx)),
            here.and_then(|here| self.changes(branch, here, auto, cx)),
            self.undo(branch, cx),
            here.and_then(|here| self.set_aside_here(branch, here, cx)),
            here.and_then(|here| self.discarded_here(branch, here, cx)),
            sent_as_it_was(branch, cx),
            here.and_then(|here| self.sent(branch, here, auto, cx)),
        ];
        parts.into_iter().flatten().collect()
    }

    /// The end of what its program printed, if somebody wants to see that.
    pub(in super::super) fn what_it_printed(
        &self,
        branch: &Branch,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        self.shows_log(branch).then(|| {
            let log = match &self.data.projects.log {
                Some((at, log)) if *at == branch.at => {
                    parts::log(log.clone(), &self.board.log_scroll, cx)
                }
                _ => muted("Reading…", cx).into_any_element(),
            };
            part("What it printed", log)
        })
    }

    fn branch_header(&self, branch: &Branch, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let release = branch.release.as_ref().map(|release| {
            let id = release.name.clone();
            div()
                .id("release-of-branch")
                .role(Role::Link)
                .aria_label("Its newest release")
                .test_support()
                .cursor_pointer()
                .text_color(theme.link)
                .hover(|s| s.underline())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_release(id.clone(), window, cx);
                }))
                .child("Its newest release")
        });
        // Where the title is that of the release, the name is said below.
        let name = release.is_some().then(|| {
            mono(branch.at.branch.clone(), cx)
                .id("name-of-branch")
                .role(Role::Label)
                .aria_label(branch.at.branch.clone())
                .test_support()
                .into_any_element()
        });
        let tip = branch.tip.iter().flat_map(|tip| {
            // A release is often called like its commit.
            let subject = (tip.subject != branch.title())
                .then(|| div().max_w_full().child(tip.subject.clone()));
            subject.into_iter().chain([
                div().child(model::ago(tip.committed, self.now())),
                div().child(tip.author.clone()),
            ])
        });
        let tip = tip.map(IntoElement::into_any_element);
        let meta = name.into_iter().chain(tip);
        let meta = meta.chain(release.map(IntoElement::into_any_element));
        let meta = meta.enumerate().map(|(at, one)| {
            h_flex()
                .max_w_full()
                .gap_2()
                .when(at > 0, |this| this.child(dot()))
                .child(one)
        });
        v_flex()
            .gap_1()
            .child(muted(branch.at.project.to_string(), cx))
            .child(parts::title(branch.title().to_owned()))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_x_2()
                    .text_color(theme.muted_foreground)
                    .children(meta),
            )
    }

    /// The main button, and what to know about it.
    fn opening(&self, branch: &Branch, cx: &mut Context<Self>) -> Div {
        let at = branch.at.clone();
        let is_opening = matches!(branch.work, Some(Work::Opening { .. }));
        let trouble = branch
            .here
            .as_ref()
            .is_some_and(|h| h.tree.trouble.is_some());
        let cannot = branch.cannot_open().filter(|_| !branch.is_running());
        let primary = match &branch.work {
            Some(Work::Opening { stopping, .. }) => self.stop_opening(&at, *stopping, cx),
            work => Button::new("open-branch")
                .primary()
                .large()
                .min_w(px(132.))
                .label(branch.label())
                .disabled(work.is_some() || trouble || cannot.is_some() || branch.is_running())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_branch(at.clone(), false, window, cx);
                })),
        };
        let text = match &branch.work {
            // It says so where its button is.
            Some(Work::Sending | Work::Getting) => None,
            Some(_) => branch.doing(),
            None if branch.is_running() => {
                Some("It is open. What you save there shows up here.".into())
            }
            None if cannot.is_some() => cannot,
            None if branch.here.is_none() => Some(
                "Not on this computer yet. The first time, its files are copied into a folder of their own."
                    .into(),
            ),
            None => None,
        };
        v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(primary)
                    .child(self.more_of_branch(branch, cx)),
            )
            .children(text.map(|text| {
                h_flex()
                    .w_full()
                    .gap_2()
                    .when(is_opening, |this| this.child(parts::busy(cx)))
                    .child(status("branch-state", text, cx).flex_1().min_w_0())
            }))
            .children(remarks(branch, cx))
    }

    /// Takes the place of the button that has begun it.
    pub(in super::super) fn stop_opening(
        &self,
        at: &At,
        stopping: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let at = at.clone();
        Button::new("stop-opening")
            .outline()
            .large()
            .icon(Icon::new(Lucide::Square).size_3p5())
            .label(if stopping { "Stopping" } else { "Stop" })
            .disabled(stopping)
            .on_click(cx.listener(move |this, _, _, _| {
                this.do_project(Do::StopOpening(at.clone()));
            }))
    }

    /// What is seldom wanted, or can't be undone.
    fn more_of_branch(&self, branch: &Branch, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let at = branch.at.clone();
        let here = branch.here.as_ref();
        let dir = here.map(|here| here.tree.dir.clone());
        let has_log = here.is_some_and(|here| here.tree.log.is_some());
        let shows_log = self.shows_log(branch);
        let commits = here.map_or(0, |here| here.tree.unsent_work);
        let can_wait = here.is_some_and(|here| here.tree.rewritten) && !branch.is_apart();
        let why_not = match branch.is_running() {
            _ if branch.work.is_some() => Some("busy"),
            true => Some("close the editor first"),
            _ => None,
        };
        // Changes go with the folder, as the question says. For commits there is no way back.
        let not_removed = why_not.or((commits > 0).then_some("send your commits first"));
        let not_again = why_not.or(match (commits, branch.is_unsent()) {
            _ if can_wait => None,
            (1.., _) => Some("send your commits first"),
            (_, true) => Some("your changes are in the way"),
            _ => None,
        });
        let is_empty = here.is_none_or(|h| h.tree.own == 0 && !branch.has_new());
        let is_gone = here.is_some_and(|here| here.tree.gone);
        let aside = self.aside_items(branch, cx);
        Button::new("more-of-branch")
            .outline()
            .large()
            .icon(IconName::Ellipsis)
            .accessibility_label("More")
            .dropdown_menu(move |menu, _, _| {
                let item = |label: String, icon: Lucide, enabled: bool| {
                    PopupMenuItem::new(label)
                        .icon(Icon::new(icon))
                        .disabled(!enabled)
                };
                let with = |label: &str, why_not: Option<&str>| match why_not {
                    Some(why) => format!("{label} ({why})"),
                    None => label.to_owned(),
                };
                let (view, project) = (this.clone(), at.project.clone());
                let look = item("Look for new commits".into(), Lucide::RefreshCw, true);
                let menu = menu.item(look.on_click(move |_, _, cx| {
                    let what = Do::Ask(project.clone());
                    view.update(cx, |this, _| this.do_project(what));
                }));
                let Some(dir) = dir.clone() else {
                    return menu;
                };
                let (log, log_at) = (this.clone(), at.clone());
                let label = match shows_log {
                    true => "Hide what it printed",
                    false => "Show what it printed",
                };
                let (again, again_at) = (this.clone(), at.clone());
                let (remove, remove_at) = (this.clone(), at.clone());
                menu.item(
                    item(SHOW_FOLDER.into(), Lucide::FolderOpen, true)
                        .on_click(move |_, _, cx| cx.reveal_path(&dir)),
                )
                .item(
                    item(label.into(), Lucide::ScrollText, has_log).on_click(move |_, _, cx| {
                        log.update(cx, |this, cx| {
                            this.show_log_of(log_at.clone(), !shows_log, cx);
                        });
                    }),
                )
                .separator()
                .map(|menu| aside.add_to(menu))
                .item(
                    item(
                        match is_gone {
                            true => "Start again… (the branch is gone)".into(),
                            false => with("Start again…", not_again),
                        },
                        Lucide::RotateCcw,
                        not_again.is_none() && !is_empty && !is_gone,
                    )
                    .on_click(move |_, window, cx| {
                        again.update(cx, |this, cx| {
                            this.start_again(again_at.clone(), window, cx);
                        });
                    }),
                )
                .item(
                    item(
                        with("Remove folder…", not_removed),
                        Lucide::Trash,
                        not_removed.is_none(),
                    )
                    .on_click(move |_, _, cx| {
                        remove.update(cx, |this, _| {
                            this.do_project(Do::AskToClose(remove_at.clone()));
                        });
                    }),
                )
            })
    }

    /// What belongs into the menu about changes that somebody wants out of the way.
    pub(in super::super) fn aside_items(&self, branch: &Branch, cx: &Context<Self>) -> AsideItems {
        let here = branch.here.as_ref();
        let has_changes = here.is_some_and(|here| !here.tree.changed.is_empty());
        let has_discarded = here.is_some_and(|here| here.discarded().next().is_some());
        AsideItems {
            view: cx.entity(),
            at: branch.at.clone(),
            set_aside: has_changes.then(|| branch.why_not_change()),
            shows_discarded: has_discarded.then(|| self.shows_discarded(branch)),
        }
    }

    fn shows_discarded(&self, branch: &Branch) -> bool {
        self.board.discarded.as_ref() == Some(&branch.at)
    }

    /// Why the last thing didn't work, and the way out.
    fn problem(&self, branch: &Branch, problem: &Problem, cx: &mut Context<Self>) -> Div {
        match problem {
            Problem::Ended { heading } => {
                parts::trouble(heading.clone(), "What it printed is below.", cx)
            }
            Problem::Failed {
                heading,
                text,
                decision: Some(decision @ Decision::OpenAnyway(misfit)),
            } => {
                let from = misfit.made_from.iter().map(String::as_str);
                let from = named(from, misfit.made_from.len());
                let from = (!misfit.made_from.is_empty())
                    .then(|| muted(format!("It is made from {from}."), cx).text_size(px(13.)));
                parts::calm(heading, "misfit", text.clone(), from, cx)
                    .child(self.decision(branch, decision, cx))
            }
            Problem::Failed {
                heading,
                text,
                decision,
            } => {
                let shown = self.explained(heading, text, cx);
                shown.children(decision.as_ref().map(|d| self.decision(branch, d, cx)))
            }
            Problem::Conflict { files } => {
                let named = named(files.iter().map(String::as_str), files.len());
                let side = side_of(branch);
                if branch.here.as_ref().is_some_and(|here| here.tree.gone) {
                    let why = format!("Somebody else has changed the same places in {named}.");
                    let text = without_branch(branch, &why);
                    let heading = "The new commits don't fit your changes";
                    return self.way_out(branch, heading, text, cx);
                }
                let first = match branch.is_unsent() {
                    true => "Send your changes, then ask",
                    false => "Ask",
                };
                let text = format!(
                    "Somebody else has changed the same places in {named}. Nothing here was touched. {first} whoever works on “{}” to take over {side}, and the new commits come in after that. Or start again from the newest commit: what you have sent stays on {side}.",
                    branch.at.branch
                );
                self.way_out(branch, "The new commits don't fit your changes", text, cx)
            }
            // That is said where it is set aside, and with the folder.
            Problem::Unfit { .. } => div(),
            Problem::Rewritten if !branch.here.as_ref().is_some_and(|h| h.tree.gone) => {
                self.rewritten(branch, cx)
            }
            Problem::Rewritten => {
                let why = "Its older commits were replaced, so yours have nothing to go on from.";
                let text = without_branch(branch, why);
                self.way_out(branch, "This branch was rewritten", text, cx)
            }
        }
    }

    /// The branch goes on from somewhere else now.
    fn rewritten(&self, branch: &Branch, cx: &mut Context<Self>) -> Div {
        let side = side_of(branch);
        let text = match branch.is_apart() {
            false => format!(
                "Its older commits were replaced, so yours have nothing to go on from. What you have sent stays on {side}, and whoever works on “{}” can take it from there. To go on here, start again from the newest commit.",
                branch.at.branch
            ),
            // Somebody has tried, and nobody could tell what was sent.
            true => format!(
                "Its older commits were replaced, and yours can't be told from those. Nothing here was touched, and your work is still in the folder. Send your changes, so that they are on {side}. Then start again from the newest commit."
            ),
        };
        self.way_out(branch, "This branch was rewritten", text, cx)
    }

    /// For changes that can't be joined with the new commits here.
    pub(in super::super) fn way_out(
        &self,
        branch: &Branch,
        heading: &'static str,
        text: String,
        cx: &mut Context<Self>,
    ) -> Div {
        let at = branch.at.clone();
        // There is nothing to start again from without a branch.
        let tree = branch.here.as_ref().map(|here| &here.tree);
        let is_gone = tree.is_some_and(|tree| tree.gone);
        let is_rewritten = tree.is_some_and(|tree| tree.rewritten) && !branch.is_apart();
        let commits = tree.is_some_and(|tree| tree.unsent_work > 0);
        let why_not = match branch.is_running() {
            true => Some("Close the editor first."),
            // The question lists what goes with the folder.
            _ if is_gone => commits.then_some("Send your commits first."),
            // Otherwise what isn't sent is set aside.
            _ => (branch.is_unsent() && !is_rewritten).then_some("Send your changes first."),
        };
        let button = match is_gone {
            true => Button::new("remove-folder")
                .label("Remove folder…")
                .on_click(cx.listener(move |this, _, _, _| {
                    this.do_project(Do::AskToClose(at.clone()));
                })),
            false => Button::new("again")
                .label("Start again…")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.start_again(at.clone(), window, cx);
                })),
        };
        let button = button.outline();
        let button = button.disabled(why_not.is_some() || branch.work.is_some());
        parts::calm(heading, "way-out", text, None, cx).child(
            h_flex()
                .w_full()
                .gap_3()
                .child(button)
                .children(why_not.map(|why| muted(why, cx).text_size(px(13.)))),
        )
    }

    /// The button that does it all the same.
    fn decision(&self, branch: &Branch, decision: &Decision, cx: &mut Context<Self>) -> Div {
        let at = branch.at.clone();
        let release = branch.problem_of.clone();
        let idle = branch.work.is_none();
        let (button, text) = match decision {
            Decision::OpenAnyway(misfit) => {
                let nearest = misfit.nearest.as_ref();
                let title = nearest.map(|id| match self.data.release(id) {
                    Some(release) => format!("“{}”", release.title),
                    None => id.release.to_string(),
                });
                let text = match title {
                    Some(title) => format!(
                        "It is taken from {title} then, which is the nearest. Things can be missing or behave differently."
                    ),
                    None => "It opens without that file then, and something won't work.".into(),
                };
                let button = Button::new("open-anyway")
                    .outline()
                    .label("Open anyway")
                    .on_click(cx.listener(move |this, _, window, cx| match &release {
                        // The same as was refused.
                        Some(release) => this.open_release(release, true, window, cx),
                        None => this.open_branch(at.clone(), true, window, cx),
                    }));
                (button, text)
            }
            Decision::SendLarge(files) => {
                let label = match files.len() {
                    1 => "Send it too",
                    _ => "Send them too",
                };
                let button =
                    Button::new("send-large")
                        .outline()
                        .label(label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.send_changes(&at, true, window, cx);
                        }));
                (button, String::new())
            }
            Decision::SendAside(id) => {
                let id = id.clone();
                let button = Button::new("send-large")
                    .outline()
                    .label("Send it all the same")
                    .on_click(cx.listener(move |this, _, _, _| {
                        this.send_aside(&at, &id, true);
                    }));
                (button, String::new())
            }
        };
        h_flex()
            .w_full()
            .gap_3()
            .child(button.disabled(!idle))
            .child(muted(text, cx).flex_1().min_w_0().text_size(px(13.)))
    }

    /// What is different in this folder, and sending it.
    fn changes(
        &self,
        branch: &Branch,
        here: &Here,
        auto: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let waiting = here.waiting()?;
        let sending = branch.work == Some(Work::Sending);
        let idle = branch.work.is_none() && here.tree.trouble.is_none();
        let at = branch.at.clone();
        let send = Button::new("send-changes")
            .map(|button| match auto {
                true => button.outline().label("Send now"),
                false => button.primary().label("Send"),
            })
            .loading(sending)
            .disabled(!idle)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.send_changes(&at, false, window, cx);
            }));
        let doing = branch.doing().filter(|_| sending);
        let text = match (doing, auto) {
            (Some(doing), _) => doing,
            (_, true) => match here.sent {
                Some(at) => format!(
                    "Goes by itself when nothing has changed for a moment. Last sent {}.",
                    model::ago(at, self.now())
                ),
                None => "Goes by itself when nothing has changed for a moment.".into(),
            },
            _ => format!(
                "Goes to a branch of its own. “{}” stays as it is until somebody takes it over.",
                branch.at.branch
            ),
        };
        let files = &here.tree.changed;
        let field = (has_field(branch) && !auto).then(|| {
            div().id("words-area").test_support().w_full().child(
                Textarea::new(&self.board.words)
                    .aria_label("What is this about?")
                    .h(px(64.)),
            )
        });
        let not_sent = here.not_sent.as_ref().map(|(why, decision)| {
            self.explained("It didn't go by itself", why, cx)
                .children(decision.as_ref().map(|d| self.decision(branch, d, cx)))
        });
        let content = v_flex()
            .w_full()
            .gap_3()
            .when(!files.is_empty(), |this| {
                this.child(self.file_list(branch, files, cx))
            })
            .when(files.is_empty(), |this| {
                this.child(status("waiting", waiting, cx))
            })
            .children(not_sent)
            .children(field.map(|field| field.mt_1()))
            .child(
                h_flex().w_full().gap_3().child(send).child(
                    status("send-state", text, cx)
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13.)),
                ),
            );
        let all = (!files.is_empty()).then(|| self.discard_all(branch, cx));
        let heading = h_flex()
            .w_full()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Changed here"),
            )
            .children(all);
        Some(v_flex().w_full().gap_3().child(heading).child(content))
    }

    /// A quiet way out for what nobody needs. Sending is what the page is for.
    fn discard_all(&self, branch: &Branch, cx: &mut Context<Self>) -> Div {
        let at = branch.at.clone();
        let why_not = branch.why_not_change();
        let quiet = cx.theme().muted_foreground;
        let button = Button::new("discard-all")
            .ghost()
            .small()
            // Its words end where those below it do.
            .mr(px(-8.))
            .label("Discard all")
            .disabled(why_not.is_some())
            .when(why_not.is_none(), |this| this.text_color(quiet))
            .on_click(cx.listener(move |this, _, _, _| this.discard(&at, None)));
        let why = why_not.filter(|why| !why.is_empty());
        h_flex()
            .min_w_0()
            .gap_2()
            .children(why.map(|why| {
                status("discard-state", why.into(), cx)
                    .min_w_0()
                    .text_size(px(13.))
            }))
            .child(button)
    }

    /// What was discarded with the last press, and the way back.
    fn undo(&self, branch: &Branch, cx: &mut Context<Self>) -> Option<Div> {
        let (aside, from_folder) = branch.undoable()?;
        let (at, id) = (branch.at.clone(), aside.id.clone());
        // What was set aside before that doesn't go back to where it was, but into the folder.
        let label = match from_folder {
            true => "Undo",
            false => "Bring back",
        };
        let text = format!("{} discarded", files_text(&aside.files));
        let button = Button::new("undo-discard")
            .outline()
            .small()
            .label(label)
            .disabled(branch.why_not_change().is_some())
            .on_click(cx.listener(move |this, _, _, _| this.bring_back(&at, &id)));
        let line = h_flex()
            .w_full()
            .gap_3()
            .child(status("discarded", text, cx).min_w_0().truncate())
            .child(button);
        Some(
            v_flex()
                .w_full()
                .gap_2()
                .child(line)
                .children(self.unfit(branch, aside, cx)),
        )
    }

    /// What is out of the folder and can come back.
    fn set_aside_here(&self, branch: &Branch, here: &Here, cx: &mut Context<Self>) -> Option<Div> {
        let all: Vec<_> = here.kept_aside().collect();
        if all.is_empty() {
            return None;
        }
        let content = self.asides(branch, &all, cx);
        let state = "Not in the folder now, and only on this computer.";
        let state = status("aside-state", state.into(), cx).text_size(px(13.));
        Some(part("Set aside", content.child(state)))
    }

    /// What nobody needed, if somebody wants to see that.
    fn discarded_here(&self, branch: &Branch, here: &Here, cx: &mut Context<Self>) -> Option<Div> {
        let all: Vec<_> = here.discarded().collect();
        if all.is_empty() || !self.shows_discarded(branch) {
            return None;
        }
        Some(part("Discarded", self.asides(branch, &all, cx)))
    }

    fn asides(&self, branch: &Branch, all: &[&Aside], cx: &mut Context<Self>) -> Div {
        let shows_all = self.board.all_files.as_ref() == Some(&branch.at);
        let shown = match shows_all || all.len() <= ASIDES + 1 {
            true => all.len(),
            false => ASIDES,
        };
        let ones = all
            .iter()
            .take(shown)
            .map(|aside| self.one_aside(branch, aside, cx));
        let ones: Vec<_> = ones.collect();
        let at = branch.at.clone();
        let more = (shown < all.len()).then(|| {
            Button::new("all-asides")
                .ghost()
                .small()
                .label(format!("Show all {}", all.len()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.board.all_files = Some(at.clone());
                    cx.notify();
                }))
        });
        v_flex()
            .w_full()
            .gap_3()
            .children(ones)
            .children(more.map(|more| h_flex().child(more)))
    }

    fn one_aside(&self, branch: &Branch, aside: &Aside, cx: &mut Context<Self>) -> Div {
        let named = |what: &str| SharedString::from(format!("{what}-{}", aside.id));
        let now = self.now();
        let when = match aside.discarded {
            Some(at) => model::ago(at, now),
            None => model::ago(aside.at, now),
        };
        let mut about = vec![capital(&when), count(aside.files.len(), "file")];
        if aside.commits > 0 {
            about.push(match aside.commits {
                1 => "with 1 commit that wasn't sent".into(),
                n => format!("with {n} commits that weren't sent"),
            });
        }
        if let Some(until) = aside.until() {
            // Counted up, because it was promised for 14 of them.
            let hours = until.duration_since(now).as_hours().max(0);
            about.push(match hours / 24 + 1 {
                1 => "forgotten within a day".into(),
                days => format!("forgotten in {} days", days.min(14)),
            });
        }
        let about = about.join(" · ");
        let names = aside.files.iter().take(ASIDE_FILES).map(|file| {
            h_flex()
                .w_full()
                .gap_4()
                .child(mono(file.path.clone(), cx).flex_1().min_w_0().truncate())
                .child(muted(kind(file.kind), cx).flex_none().text_size(px(13.)))
        });
        let names: Vec<_> = names.collect();
        let more = aside.files.len() - names.len();
        let words = aside.words.as_ref();
        let words = words.map(|words| div().w_full().truncate().child(format!("“{words}”")));
        let is_kept = aside.discarded.is_none();
        let why_not = branch.why_not_change();
        let off = why_not.is_some();
        let (at, id) = (branch.at.clone(), aside.id.clone());
        let back = Button::new(named("bring-back"))
            .outline()
            .small()
            .label("Bring back")
            .disabled(off)
            .on_click(cx.listener(move |this, _, _, _| this.bring_back(&at, &id)));
        let (at, id) = (branch.at.clone(), aside.id.clone());
        let send = is_kept.then(|| {
            Button::new(named("send-aside"))
                .outline()
                .small()
                .label("Send as it is")
                .disabled(off)
                .on_click(cx.listener(move |this, _, _, _| this.send_aside(&at, &id, false)))
        });
        let (at, id) = (branch.at.clone(), aside.id.clone());
        let quiet = cx.theme().muted_foreground;
        let discard = is_kept.then(|| {
            Button::new(named("discard-aside"))
                .ghost()
                .small()
                .label("Discard")
                .disabled(off)
                .when(!off, |this| this.text_color(quiet))
                .on_click(cx.listener(move |this, _, _, _| this.discard_aside(&at, &id)))
        });
        let why = why_not.filter(|why| !why.is_empty());
        parts::panel(cx)
            .child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(
                        muted(about.clone(), cx)
                            .id(named("aside"))
                            .role(Role::Label)
                            .aria_label(about)
                            .test_support()
                            .text_size(px(13.)),
                    )
                    .children(words)
                    .children(names)
                    .when(more > 0, |this| {
                        this.child(muted(format!("and {more} more"), cx).text_size(px(13.)))
                    }),
            )
            // The line about the last press says it already.
            .children(self.unfit(branch, aside, cx).filter(|_| {
                branch
                    .undoable()
                    .is_none_or(|(undo, _)| undo.id != aside.id)
            }))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_2()
                    .child(back)
                    .children(send)
                    .children(discard)
                    .children(
                        why.map(|why| status("aside-off", why.into(), cx).text_size(px(13.))),
                    ),
            )
    }

    /// Why something couldn't be brought back.
    fn unfit(&self, branch: &Branch, aside: &Aside, cx: &App) -> Option<Div> {
        let files = match &branch.problem {
            Some(Problem::Unfit { aside: id, files }) if *id == aside.id => files,
            _ => return None,
        };
        let named = named(files.iter().map(String::as_str), files.len());
        let what_now = match aside.discarded {
            None => format!(
                "Send it as it is, and whoever works on “{}” can put both together.",
                branch.at.branch
            ),
            Some(_) => "Send or discard what is changed there now, and try again.".into(),
        };
        let text = format!(
            "It doesn't fit any more: {named} has changed in the same places. Nothing was touched, and it is still here. {what_now}"
        );
        Some(status("unfit", text, cx))
    }

    fn file_list(&self, branch: &Branch, files: &[Change], cx: &mut Context<Self>) -> Div {
        let all = self.board.all_files.as_ref() == Some(&branch.at);
        let shown = match files.len() {
            // One more line takes no more room than the button.
            n if all || n <= FILES + 1 => n,
            _ => FILES,
        };
        let can_discard = branch.why_not_change().is_none();
        let quiet = cx.theme().muted_foreground;
        let lines = files.iter().take(shown).enumerate().map(|(at, file)| {
            let word = kind(file.kind);
            let group = SharedString::from(format!("changed-file-{at}"));
            let discard = can_discard.then(|| {
                let (at_branch, path) = (branch.at.clone(), file.path.clone());
                // It is there for whoever goes to the line, with the pointer or with the keyboard.
                Button::new(("discard-file", at))
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .label("Discard")
                    .accessibility_label(format!("Discard {}", file.path))
                    .text_color(quiet)
                    .opacity(0.)
                    .group_hover(group.clone(), |s| s.opacity(1.))
                    .focus(|s| s.opacity(1.))
                    .on_click(cx.listener(move |this, _, _, _| {
                        this.discard(&at_branch, Some(path.clone()));
                    }))
            });
            h_flex()
                .group(group)
                .id(("changed-file", at))
                .role(Role::Label)
                .aria_label(format!("{} {word}", file.path))
                .test_support()
                .w_full()
                .gap_4()
                .h(px(22.))
                .child(mono(file.path.clone(), cx).flex_1().min_w_0().truncate())
                .children(discard)
                .child(
                    // As wide as the widest, so that the buttons are below each other.
                    muted(word, cx)
                        .flex_none()
                        .min_w(px(56.))
                        .text_right()
                        .text_size(px(13.)),
                )
        });
        let lines: Vec<_> = lines.collect();
        let at = branch.at.clone();
        v_flex()
            .w_full()
            .children(lines)
            .when(shown < files.len(), |this| {
                this.child(
                    h_flex().child(
                        Button::new("all-files")
                            .ghost()
                            .small()
                            .label(format!("Show all {}", files.len()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.board.all_files = Some(at.clone());
                                cx.notify();
                            })),
                    ),
                )
            })
    }

    /// Where the last changes went, until somebody has taken them over.
    fn sent(
        &self,
        branch: &Branch,
        here: &Here,
        auto: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let side = here.sent_to()?;
        let when = here.sent.map(|at| model::ago(at, self.now()));
        let text = match (when, auto) {
            (Some(when), true) => format!("By itself, {when}."),
            (Some(when), false) => format!("{}.", capital(&when)),
            (None, _) => String::new(),
        };
        let whole = match here.kept_aside().next().is_some() {
            true => "Everything you changed is there, apart from what is set aside.",
            false if branch.undoable().is_some() => "What you have sent is there.",
            false => "Everything you changed is there.",
        };
        let text = format!(
            "{text} {whole} Give this name to whoever works on “{}”, and they can take it over.",
            branch.at.branch
        );
        let content = v_flex()
            .w_full()
            .gap_2()
            .child(copied("copy-side", side, cx))
            .child(status("sent-state", text.trim().to_owned(), cx).text_size(px(13.)));
        Some(part("Sent to", content))
    }

    /// What the branch has and this folder doesn't.
    fn new_commits(&self, branch: &Branch, here: &Here, cx: &mut Context<Self>) -> Option<Div> {
        if !branch.has_new() || branch.is_stuck() {
            return None;
        }
        let commits = here.new.iter().map(|commit| {
            h_flex()
                .w_full()
                .gap_4()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(commit.subject.clone()),
                )
                .child(
                    muted(model::ago(commit.committed, self.now()), cx)
                        .flex_none()
                        .text_size(px(13.)),
                )
        });
        let commits: Vec<_> = commits.collect();
        let more = here.tree.new.saturating_sub(here.new.len());
        let getting = branch.work == Some(Work::Getting);
        let first = here.set_aside_first(false);
        let is_open = branch.is_running();
        let at = branch.at.clone();
        let get = Button::new("get-new")
            .outline()
            .label("Get new commits")
            .loading(getting)
            .disabled(is_open || branch.work.is_some() || here.tree.trouble.is_some())
            .on_click(cx.listener(move |this, _, _, _| this.get_new(&at)));
        let text = match (getting, is_open) {
            (true, _) => branch.doing(),
            // It still has the files of before, and would save them over the new ones.
            (_, true) => Some("Close the editor first, then get them.".into()),
            _ => first,
        };
        let heading = match here.tree.new {
            0 => "New commits".to_owned(),
            n => count(n, "new commit"),
        };
        let content = v_flex()
            .w_full()
            .gap_3()
            .child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .children(commits)
                    .when(more > 0, |this| {
                        this.child(muted(format!("and {more} more"), cx))
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .child(get)
                    .children(text.map(|text| {
                        status("get-state", text, cx)
                            .flex_1()
                            .min_w_0()
                            .text_size(px(13.))
                    })),
            );
        Some(part(heading, content))
    }

    fn branch_facts(&self, here: &Here, cx: &mut Context<Self>) -> Div {
        let tree = &here.tree;
        let dir = short(&tree.dir);
        let files = tree.files.iter().map(|(path, placed)| {
            let release = self.data.release(&placed.release);
            let title = match release {
                Some(release) => format!("“{}”", release.title),
                None => placed.release.release.to_string(),
            };
            let fit = match placed.fit {
                Fit::Same => "",
                Fit::Uncommitted => ", which had changes that nobody has committed",
                Fit::Other => ", which was made from something else",
            };
            v_flex()
                .w_full()
                .child(mono(path.clone(), cx).truncate())
                .child(muted(format!("from {title}{fit}"), cx).text_size(px(13.)))
        });
        let files: Vec<_> = files.collect();
        let commit = tree.commit.clone();
        part(
            "Details",
            v_flex()
                .w_full()
                .gap_2()
                .child(fact(
                    "Folder",
                    copied_as("copy-folder", dir, &tree.dir.display().to_string(), cx),
                    cx,
                ))
                .children(
                    commit
                        .map(|commit| fact("Commit", copied("copy-tree-commit", &commit, cx), cx)),
                )
                .when(!files.is_empty(), |this| {
                    this.child(fact("Not in git", v_flex().gap_2().children(files), cx))
                }),
        )
    }
}

/// What to know about how it was opened, once it is.
pub(in super::super) fn remarks(branch: &Branch, cx: &App) -> Vec<Div> {
    let is_opening = matches!(branch.work, Some(Work::Opening { .. }));
    let remarks = branch.remarks.iter().filter(|_| !is_opening);
    remarks
        .map(|remark| muted(remark.clone(), cx).text_size(px(13.)))
        .collect()
}

/// The person's files that couldn't stay where they were, as long as they are there.
fn kept(here: &Here, cx: &App) -> Option<Div> {
    let kept = &here.tree.kept;
    let first = kept.first()?.clone();
    let beside = here.tree.dir.parent();
    let names = kept.iter().take(NAMED).map(|path| {
        let name = beside.and_then(|beside| path.strip_prefix(beside).ok());
        let name = name.unwrap_or(path).display().to_string();
        mono(name, cx).w_full()
    });
    let names: Vec<_> = names.collect();
    let more = kept.len() - names.len();
    let below = v_flex()
        .w_full()
        .gap_1p5()
        .pt_2()
        .children(names)
        .when(more > 0, |this| {
            this.child(muted(format!("and {more} more"), cx))
        });
    let text = "They could not stay in the folder. Take from them what you need, and remove them then. Where the branch has changed the same, putting one back as it is would undo that.";
    let show = Button::new("show-kept")
        .outline()
        .label(SHOW_FOLDER)
        .on_click(move |_, _, cx| cx.reveal_path(&first));
    let heading = "Some files of yours are beside the folder";
    Some(parts::calm(heading, "kept", text.into(), Some(below), cx).child(h_flex().child(show)))
}

/// How to go on where a release can't come into the folder, and its branch isn't there any more
/// because it was merged.
fn without_branch(branch: &Branch, why: &str) -> String {
    let first = match branch.is_unsent() {
        true => "Send your changes if somebody needs them, then remove the folder",
        false => "Remove the folder",
    };
    format!(
        "{why} Nothing here was touched. The repository doesn't have “{}” any more, so there is nothing to start again from. {first}. What you have sent stays on {}, for whoever takes it over. After that, the release opens in a new folder.",
        branch.at.branch,
        side_of(branch)
    )
}

/// What became of the person's work, and where it is.
fn left_behind(branch: &Branch, left: &Left, cx: &App) -> Div {
    let heading = "The folder starts without what you changed";
    let side = left.side.as_ref().map(|side| {
        let give = format!(
            "Give this name to whoever works on “{}”, and they can take it over.",
            branch.at.branch
        );
        v_flex()
            .w_full()
            .gap_1p5()
            .pt_2()
            .child(copied("copy-left", side, cx))
            .child(muted(give, cx).text_size(px(13.)))
    });
    let text = left_text(left);
    parts::calm(heading, "left", text, side, cx)
}

/// Where something went that was set aside. The folder has nothing to do with that branch.
fn sent_as_it_was(branch: &Branch, cx: &App) -> Option<Div> {
    let sides = &branch.sent_as_it_was;
    if sides.is_empty() {
        return None;
    }
    let lines = sides
        .iter()
        .enumerate()
        .map(|(at, side)| copied_as(("copy-as-it-was", at), side.clone(), side, cx));
    let text = format!(
        "What was set aside is there now. Give this name to whoever works on “{}”.",
        branch.at.branch
    );
    let content = v_flex()
        .w_full()
        .gap_2()
        .children(lines)
        .child(status("sent-as-it-was", text, cx).text_size(px(13.)));
    Some(part("Sent as it was", content))
}

/// For the menu, also that of a release.
pub(in super::super) struct AsideItems {
    view: Entity<Launcher>,
    at: At,
    /// Whether there is something to set aside, and why that doesn't work now.
    set_aside: Option<Option<&'static str>>,
    /// Whether something was discarded, and whether that is on the page.
    shows_discarded: Option<bool>,
}

impl AsideItems {
    pub(in super::super) fn add_to(&self, menu: PopupMenu) -> PopupMenu {
        let menu = match self.set_aside {
            None => menu,
            Some(why_not) => {
                let (view, at) = (self.view.clone(), self.at.clone());
                let label = match why_not {
                    Some(why) if !why.is_empty() => {
                        let why = why.trim_end_matches('.');
                        format!(
                            "Set changes aside ({}{})",
                            why[..1].to_lowercase(),
                            &why[1..]
                        )
                    }
                    _ => "Set changes aside".to_owned(),
                };
                menu.item(
                    PopupMenuItem::new(label)
                        .icon(Icon::new(Lucide::Archive))
                        .disabled(why_not.is_some())
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, _| this.set_aside(&at));
                        }),
                )
            }
        };
        let Some(shows) = self.shows_discarded else {
            return menu;
        };
        let (view, at) = (self.view.clone(), self.at.clone());
        let label = match shows {
            true => "Hide what was discarded",
            false => "Show what was discarded",
        };
        menu.item(
            PopupMenuItem::new(label)
                .icon(Icon::new(Lucide::Undo2))
                .on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| this.show_discarded(at.clone(), !shows, cx));
                }),
        )
    }
}

/// The branch in the repository that has what was changed here.
fn side_of(branch: &Branch) -> String {
    let side = branch.here.as_ref().map(Here::side);
    side.unwrap_or("a branch of its own").to_owned()
}

/// Some names for a sentence.
fn named<'a>(names: impl Iterator<Item = &'a str>, all: usize) -> String {
    let shown: Vec<_> = names.take(NAMED).collect();
    match all.saturating_sub(shown.len()) {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + chars.as_str()
}
