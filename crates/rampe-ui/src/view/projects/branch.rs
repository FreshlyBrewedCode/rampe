//! The page of a branch: opening it, what changed there, sending it, and what is new.

use gpui_kit::{
    App, Context, Div, Role, TestSupportExt,
    assets::IconName as Lucide,
    component::{
        ActiveTheme, Disableable, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        input::Textarea,
        menu::{DropdownMenu, PopupMenuItem},
        v_flex,
    },
    div,
    prelude::*,
    px,
};
use rampe_core::project::{Change, Fit};

use super::super::Launcher;
use super::super::parts::{self, dot, fact, mono, muted, part, status};
use super::{copied, copied_as, has_field, short};
use crate::model::{self, count};
use crate::project::{At, Branch, Decision, Do, Here, Problem, Work, kind};

/// Changed files that are listed before somebody asks for all of them.
const FILES: usize = 10;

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
            .children(self.about_folder(branch, true, cx))
            .children(here.and_then(|here| self.new_commits(branch, here, cx)))
            .children(self.what_it_printed(branch, cx))
            .children(here.map(|here| self.branch_facts(here, cx)))
    }

    /// Everything there is to say and to do about the folder of a branch, the same on its own page
    /// and on that of a release. `with_problem` is whether this page is the place for what went
    /// wrong last.
    pub(in super::super) fn about_folder(
        &self,
        branch: &Branch,
        with_problem: bool,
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
        let is_apart = matches!(
            branch.problem,
            Some(Problem::Conflict { .. } | Problem::Rewritten)
        );
        // The way out of the other problem says it too.
        let gone = here.is_some_and(|here| here.tree.gone) && !(is_apart && with_problem);
        let gone = gone.then(|| {
            let text = "The repository doesn't have this branch any more. What is here stays, and can still be sent. When you don't need it any more, remove the folder.";
            status("gone", text.into(), cx)
        });
        // With a rewritten branch, that is the reason and says more.
        let problem = branch.problem.as_ref().filter(|_| with_problem);
        let problem =
            problem.filter(|p| !(branch.is_stuck() && matches!(p, Problem::Conflict { .. })));
        let parts = [
            trouble,
            gone,
            problem.map(|p| self.problem(branch, p, cx)),
            here.and_then(|here| kept(here, cx)),
            branch.is_stuck().then(|| self.rewritten(branch, cx)),
            here.and_then(|here| self.changes(branch, here, auto, cx)),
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
        let why_not = match (branch.is_running(), branch.is_unsent()) {
            _ if branch.work.is_some() => Some("busy"),
            (true, _) => Some("close the editor first"),
            (_, true) => Some("send your changes first"),
            _ => None,
        };
        let is_empty = here.is_none_or(|h| h.tree.own == 0 && !branch.has_new());
        let is_gone = here.is_some_and(|here| here.tree.gone);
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
                let with = |label: &str| match why_not {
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
                .item(
                    item(
                        match is_gone {
                            true => "Start again… (the branch is gone)".into(),
                            false => with("Start again…"),
                        },
                        Lucide::RotateCcw,
                        why_not.is_none() && !is_empty && !is_gone,
                    )
                    .on_click(move |_, window, cx| {
                        again.update(cx, |this, cx| {
                            this.start_again(again_at.clone(), window, cx);
                        });
                    }),
                )
                .item(
                    item(with("Remove folder…"), Lucide::Trash, why_not.is_none()).on_click(
                        move |_, _, cx| {
                            remove.update(cx, |this, _| {
                                this.do_project(Do::AskToClose(remove_at.clone()));
                            });
                        },
                    ),
                )
            })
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
        let text = format!(
            "Its older commits were replaced, so yours have nothing to go on from. What you have sent stays on {side}, and whoever works on “{}” can take it from there. To go on here, start again from the newest commit.",
            branch.at.branch
        );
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
        let why_not = match (branch.is_running(), branch.is_unsent()) {
            (_, true) => Some("Send your changes first."),
            (true, _) => Some("Close the editor first."),
            _ => None,
        };
        // There is nothing to start again from without a branch.
        let is_gone = branch.here.as_ref().is_some_and(|here| here.tree.gone);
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
        Some(part("Changed here", content))
    }

    fn file_list(&self, branch: &Branch, files: &[Change], cx: &mut Context<Self>) -> Div {
        let all = self.board.all_files.as_ref() == Some(&branch.at);
        let shown = match files.len() {
            // One more line takes no more room than the button.
            n if all || n <= FILES + 1 => n,
            _ => FILES,
        };
        let lines = files.iter().take(shown).enumerate().map(|(at, file)| {
            let word = kind(file.kind);
            h_flex()
                .id(("changed-file", at))
                .role(Role::Label)
                .aria_label(format!("{} {word}", file.path))
                .test_support()
                .w_full()
                .gap_4()
                .child(mono(file.path.clone(), cx).flex_1().min_w_0().truncate())
                .child(muted(word, cx).flex_none().text_size(px(13.)))
        });
        let lines: Vec<_> = lines.collect();
        let at = branch.at.clone();
        v_flex()
            .w_full()
            .gap_1p5()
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
        let text = format!(
            "{text} Everything you changed is there. Give this name to whoever works on “{}”, and they can take it over.",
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
        let changed = !here.tree.changed.is_empty();
        let is_open = branch.is_running();
        let at = branch.at.clone();
        let get = Button::new("get-new")
            .outline()
            .label("Get new commits")
            .loading(getting)
            .disabled(changed || is_open || branch.work.is_some() || here.tree.trouble.is_some())
            .on_click(cx.listener(move |this, _, _, _| {
                this.do_project(Do::Get(at.clone()));
            }));
        let text = match (getting, changed, is_open) {
            (true, ..) => branch.doing(),
            (_, true, true) => {
                Some("Send your changes and close the editor first, then get them.".into())
            }
            (_, true, false) => {
                Some("Send your changes first. Then these come in beside them.".into())
            }
            // It still has the files of before, and would save them over the new ones.
            (_, false, true) => Some("Close the editor first, then get them.".into()),
            (_, false, false) => None,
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
    let text = "The branch and you have changed the same files. The folder has them as the branch does, and yours are beside it. Take from them what you need, and remove them then. Putting one back as it is would undo what the branch has changed in it.";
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
        true => "Send your changes, then remove the folder",
        false => "Remove the folder",
    };
    format!(
        "{why} Nothing here was touched. The repository doesn't have “{}” any more, so there is nothing to start again from. {first}: what you have sent stays on {}, for whoever takes it over. After that, the release opens in a new folder.",
        branch.at.branch,
        side_of(branch)
    )
}

/// The branch in the repository that has what was changed here.
fn side_of(branch: &Branch) -> String {
    let side = branch.here.as_ref().and_then(|here| here.tree.side.clone());
    side.unwrap_or_else(|| "a branch of its own".into())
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
