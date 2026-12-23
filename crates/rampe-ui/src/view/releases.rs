//! The list of releases and the page of one.

use std::rc::Rc;

use gpui_kit::{
    AnyElement, Context, Div, FontWeight, SharedString, StyleRefinement, TestSupportExt, Window,
    assets::IconName as Lucide,
    component::{
        ActiveTheme, Disableable, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
        clipboard::Clipboard,
        h_flex,
        input::Input,
        menu::{DropdownMenu, PopupMenuItem},
        progress::Progress,
        radio::{Radio, RadioGroup},
        scroll::ScrollableElement,
        text::{TextView, TextViewStyle},
        tooltip::Tooltip,
        v_flex, v_virtual_list,
    },
    div,
    prelude::*,
    px, rems, size,
};
use rampe_core::model::Id;
use rampe_core::store::{ReleaseRef, Store};

use super::parts::{self, dot, fact, muted, part};
use super::{Launcher, Section, is_selected};
use crate::model::{
    self, Action, Activity, Details, Intent, Library, Release, Run, State, Step, Where,
};
use crate::repository::{Repository, Standing};

/// A line of the list: an app, or one of its releases.
pub enum Row {
    /// The same app from another source is another app, because its key is another one.
    App {
        source: Id,
        id: Id,
        name: String,
        count: usize,
    },
    /// Its place in the data.
    Release(usize),
}

const APP_HEIGHT: f32 = 36.;
const RELEASE_HEIGHT: f32 = 50.;

impl Launcher {
    /// Works out the lines of the list, and selects something if nothing is.
    pub(super) fn arrange(&mut self, cx: &Context<Self>) {
        let query = self.search.read(cx).value();
        let searching = !query.trim().is_empty();
        let releases = self.data.releases();
        let old = self.release.as_ref();
        let old_place = self
            .rows
            .iter()
            .position(|r| old.is_some_and(|o| self.is_row(r, o)));

        // Apps in the order of their newest release.
        let mut apps: Vec<(&Release, Vec<usize>)> = Vec::new();
        for (at, release) in releases.iter().enumerate() {
            if !release.matches(&query) {
                continue;
            }
            match apps.iter_mut().find(|(r, _)| is_same_app(r, release)) {
                Some((_, found)) => found.push(at),
                None => apps.push((release, vec![at])),
            }
        }
        let mut rows = Vec::new();
        for (first, found) in apps {
            let (source, id) = (first.id.source.clone(), first.id.app.clone());
            let app = (source, id);
            let folded = self.folded.contains(&app) && !searching;
            let (source, id) = app;
            rows.push(Row::App {
                source,
                id,
                name: first.app.clone(),
                count: found.len(),
            });
            if !folded {
                rows.extend(found.into_iter().map(Row::Release));
            }
        }

        let still_there = old.is_some_and(|id| self.data.release(id).is_some());
        if !still_there && matches!(self.data.library, Library::Open(_)) {
            // After a removal the next one takes its place.
            let from = old_place.unwrap_or(0).min(rows.len());
            let (before, after) = rows.split_at(from);
            let release = |row: &Row| match row {
                Row::Release(at) => Some(releases[*at].id.clone()),
                Row::App { .. } => None,
            };
            let next = after.iter().find_map(release);
            self.release = next.or_else(|| before.iter().rev().find_map(release));
        }
        self.rows = rows;
    }

    pub(super) fn is_row(&self, row: &Row, id: &ReleaseRef) -> bool {
        self.row_id(row).is_some_and(|row| row == *id)
    }

    pub(super) fn row_id(&self, row: &Row) -> Option<ReleaseRef> {
        match row {
            Row::Release(at) => self.data.releases().get(*at).map(|r| r.id.clone()),
            Row::App { .. } => None,
        }
    }

    /// The run to show on the release's page: the one that is going on, or the last one that was
    /// started from this window, because that is what somebody has just looked at.
    pub(super) fn latest_run(&self) -> Option<&Run> {
        let release = self.release.as_ref()?;
        let writing = self.writing.as_ref().and_then(|run| self.data.run(run));
        if let Some(run) = writing.filter(|run| run.release == *release) {
            return Some(run);
        }
        let mut runs = self
            .data
            .all_runs()
            .iter()
            .filter(|r| r.release == *release);
        runs.find(|r| r.is_running() || r.here)
    }

    pub(super) fn releases_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let list = self.release_list(cx).into_any_element();
        let release = self.release.as_ref().and_then(|id| self.data.release(id));
        let detail = match release {
            Some(release) => {
                let id = SharedString::from(format!("release-{}", release.id));
                parts::page(id, parts::COLUMN, self.release_detail(release, cx))
            }
            None => div().into_any_element(),
        };
        self.two_panes(list, detail, cx)
    }

    fn release_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let sizes = self.rows.iter().map(|row| match row {
            Row::App { .. } => size(px(1.), px(APP_HEIGHT)),
            Row::Release(_) => size(px(1.), px(RELEASE_HEIGHT)),
        });
        let sizes = Rc::new(sizes.collect::<Vec<_>>());
        let list = match self.rows.is_empty() {
            true => muted("Nothing matches.", cx)
                .px_5()
                .py_2()
                .into_any_element(),
            false => v_virtual_list(cx.entity(), "releases", sizes, |this, range, _, cx| {
                range.map(|at| this.release_row(at, cx)).collect::<Vec<_>>()
            })
            .track_scroll(&self.releases_scroll)
            .size_full()
            .into_any_element(),
        };
        v_flex()
            .size_full()
            .child(
                div().px_3().pt_3().pb_1().child(
                    Input::new(&self.search)
                        .id("search")
                        .aria_label("Find a release")
                        .small()
                        .cleanable(true)
                        .prefix(parts::icon(IconName::Search, theme.muted_foreground)),
                ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .vertical_scrollbar(&self.releases_scroll),
            )
            .children(self.footer(cx))
    }

    /// Where else releases come from, whether that works at the moment, and which Rampe this is.
    fn footer(&self, cx: &mut Context<Self>) -> Option<Div> {
        let repositories = &self.data.repositories;
        if self.data.servers.is_empty() && repositories.is_empty() && self.version.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let lines = self.data.servers.iter().enumerate().map(|(at, server)| {
            let (word, color) = match &server.answer {
                None => ("connecting", theme.muted_foreground),
                Some(Ok(())) => ("connected", theme.primary),
                Some(Err(_)) => ("not reachable", theme.warning),
            };
            let why = match &server.answer {
                Some(Err(why)) => why.clone(),
                _ => server.url.clone(),
            };
            h_flex()
                .id(("server", at))
                .role(gpui_kit::Role::Status)
                .aria_label(format!("{} {word}", server.name))
                .test_support()
                .gap_2()
                .tooltip(move |window, cx| Tooltip::new(why.clone()).build(window, cx))
                .child(div().size(px(6.)).flex_none().rounded_full().bg(color))
                .child(div().truncate().child(server.name.to_string()))
                .child(
                    div()
                        .flex_none()
                        .text_color(theme.muted_foreground)
                        .child(word),
                )
        });
        let mut lines: Vec<_> = lines.map(IntoElement::into_any_element).collect();
        let repositories = repositories.iter().enumerate();
        lines.extend(repositories.map(|(at, r)| self.repository_line(at, r, cx)));
        let theme = cx.theme();
        Some(
            v_flex()
                .w_full()
                .flex_none()
                .gap_1()
                .px_5()
                .py_3()
                .border_t_1()
                .border_color(theme.sidebar_border)
                .text_size(px(12.))
                .children(lines)
                .when(!self.version.is_empty(), |this| {
                    this.child(
                        div()
                            .id("version")
                            .role(gpui_kit::Role::Label)
                            .aria_label(self.version.clone())
                            .test_support()
                            .truncate()
                            .text_color(theme.muted_foreground)
                            .child(self.version.clone()),
                    )
                }),
        )
    }

    /// If somebody has to do something about it, a click leads to where that can be done.
    fn repository_line(
        &self,
        at: usize,
        repository: &Repository,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let word = repository.word();
        let color = match &repository.standing {
            Standing::Asking | Standing::Rests(_) => theme.muted_foreground,
            Standing::Answered(_) => theme.primary,
            _ => theme.warning,
        };
        let why = repository.explain(self.now());
        let needs_somebody = repository.needs_somebody();
        h_flex()
            .id(("repository", at))
            .aria_label(format!("{} {word}", repository.name))
            .test_support()
            .gap_2()
            .tooltip(move |window, cx| Tooltip::new(why.clone()).build(window, cx))
            .child(div().size(px(6.)).flex_none().rounded_full().bg(color))
            .child(div().truncate().child(repository.name.to_string()))
            .child(
                div()
                    .flex_none()
                    .text_color(theme.muted_foreground)
                    .child(word),
            )
            .map(|line| match needs_somebody {
                false => line.role(gpui_kit::Role::Status),
                true => line
                    .role(gpui_kit::Role::Button)
                    .cursor_pointer()
                    .hover(|this| this.text_color(theme.primary))
                    .child(div().flex_1())
                    .child(Icon::new(IconName::ChevronRight).size_3())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.go(Section::Settings, window, cx);
                    })),
            })
            .into_any_element()
    }

    fn release_row(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let release = match &self.rows[at] {
            Row::App {
                source,
                id,
                name,
                count,
            } => return self.app_row((source, id), name, *count, cx),
            Row::Release(at) => &self.data.releases()[*at],
        };
        let second = match (&release.details, release.activity) {
            (_, Some(Activity::Preparing)) => "Starting".to_owned(),
            (_, Some(Activity::Running)) => "Running".to_owned(),
            (_, Some(Activity::Building { .. })) => "Building".to_owned(),
            _ if matches!(release.state, State::Downloading { .. }) => release.explain(),
            (Some(details), _) => {
                let ago = model::ago(details.created, self.now());
                match release.quietly() {
                    Some(quietly) => format!("{ago} · {quietly}"),
                    None => ago,
                }
            }
            (None, _) => release.id.release.to_string(),
        };
        let icon = match release.activity {
            Some(_) => parts::busy(cx),
            None => parts::state_icon(&release.state, cx),
        };
        let icon = match release.pinned {
            true => h_flex()
                .gap_1p5()
                .child(parts::icon(Lucide::Pin, cx.theme().muted_foreground))
                .child(icon)
                .into_any_element(),
            false => icon,
        };
        let id = release.id.clone();
        self.row(
            ("release", at).into(),
            release.title.clone().into(),
            (release.title.clone().into(), second.into()),
            icon,
            is_selected(release, self.release.as_ref()),
            !matches!(
                release.state,
                State::Ready
                    | State::Available
                    | State::Downloading { .. }
                    | State::NeedsBuilding
                    | State::BuiltHere
            ),
            move |this, window, cx| this.show_release(id.clone(), window, cx),
            cx,
        )
    }

    fn app_row(
        &self,
        (source, id): (&Id, &Id),
        name: &str,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let app = (source.clone(), id.clone());
        let folded = self.folded.contains(&app);
        let source = match source.as_str() {
            Store::LOCAL => None,
            source => Some(source.to_owned()),
        };
        let chevron = match folded {
            true => IconName::ChevronRight,
            false => IconName::ChevronDown,
        };
        let row = match &source {
            Some(source) => format!("app-{source}/{id}"),
            None => format!("app-{id}"),
        };
        div()
            .w_full()
            .px_2()
            .child(
                h_flex()
                    .id(SharedString::from(row))
                    .test_support()
                    .h(px(APP_HEIGHT))
                    .pt_2()
                    .px_3()
                    .gap_2()
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(name.to_owned()),
                    )
                    .child(count.to_string())
                    .children(source.map(|source| div().flex_none().child(source)))
                    .child(div().flex_1())
                    .child(Icon::new(chevron).size_3())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.folded.remove(&app) {
                            this.folded.insert(app.clone());
                        }
                        this.arrange(cx);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn release_detail(&self, release: &Release, cx: &mut Context<Self>) -> Div {
        let details = release.details.as_ref();
        let runs: Vec<&Run> = {
            let runs = self.data.all_runs().iter();
            runs.filter(|r| r.release == release.id).collect()
        };
        v_flex()
            .child(self.release_header(release, cx))
            .children(match &release.state {
                State::Refused { reason } => Some(self.refused(release, reason, cx)),
                // The card of the run says it all, and has Stop where Play was.
                _ if self.latest_run().is_some_and(Run::is_running) => None,
                _ => Some(self.actions(release, cx).into_any_element()),
            })
            .children(
                release
                    .problem
                    .as_ref()
                    .map(|problem| parts::trouble(problem.heading, problem.text.clone(), cx)),
            )
            .children(self.latest_run().map(|run| self.run_card(release, run, cx)))
            .children(
                details
                    .filter(|d| !d.notes.trim().is_empty())
                    .map(|d| self.notes(release, &d.notes, cx)),
            )
            .when(!runs.is_empty(), |this| {
                this.child(part("Runs", self.short_runs(&runs, cx)))
            })
            .children(details.map(|d| self.facts(release, d, cx)))
    }

    fn release_header(&self, release: &Release, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let meta = match &release.details {
            Some(details) => h_flex()
                .flex_wrap()
                .gap_2()
                .text_color(theme.muted_foreground)
                .child(model::ago(details.created, self.now()))
                .children(model::origin(details).into_iter().enumerate().map(
                    |(at, (word, text))| {
                        h_flex().gap_2().child(dot()).children(word).child(
                            parts::mono(text.clone(), cx)
                                .id(("origin", at))
                                .role(gpui_kit::Role::Label)
                                .aria_label(match word {
                                    Some(word) => format!("{word} {text}"),
                                    None => text,
                                })
                                .test_support(),
                        )
                    },
                ))
                .when(details.commit.as_ref().is_some_and(|c| c.dirty), |this| {
                    this.child(parts::tag("with uncommitted changes", cx))
                })
                .child(dot())
                .child(model::bytes(details.size)),
            None => {
                parts::mono(release.id.release.to_string(), cx).text_color(theme.muted_foreground)
            }
        };
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(muted(release.app.clone(), cx))
                    .children(
                        release
                            .server()
                            .map(|name| parts::tag(format!("from {name}"), cx)),
                    )
                    .when(release.pinned, |this| this.child(parts::tag("Pinned", cx))),
            )
            .child(parts::title(release.title.clone()))
            .child(meta)
    }

    /// Refused is not a state among others: it leaves nothing to press but Remove.
    fn refused(&self, release: &Release, reason: &str, cx: &mut Context<Self>) -> AnyElement {
        let id = release.id.clone();
        let text = format!(
            "{} It can't be started. Ask whoever published it to publish it again.",
            model::sentence(reason)
        );
        v_flex()
            .w_full()
            .gap_4()
            .child(parts::trouble("Refused", text, cx))
            .when(release.stored, |this| {
                this.child(
                    h_flex().child(Button::new("remove").outline().label("Remove…").on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.remove(Where::Here, id.clone(), window, cx);
                        }),
                    )),
                )
            })
            .into_any_element()
    }

    fn actions(&self, release: &Release, cx: &mut Context<Self>) -> Div {
        let details = release.details.as_ref();
        let ready = matches!(release.state, State::Ready | State::BuiltHere);
        let actions = match ready {
            true => details.map(|d| d.actions.as_slice()).unwrap_or_default(),
            false => &[],
        };
        let mut groups = model::groups(actions).into_iter();
        let main = groups.next().unwrap_or_default();
        let alone = groups.len() == 0;
        let choice = main.first().and_then(|first| {
            let shared = alone && main.iter().all(|a| !a.variants.is_empty());
            self.variant_choice(release, first, !shared, cx)
        });
        let others: Vec<_> = main
            .iter()
            .skip(1)
            .map(|action| self.other_action(release, main[0], action, cx))
            .collect();
        let further: Vec<_> = groups
            .map(|group| {
                let buttons = group.iter();
                let buttons = buttons.map(|a| self.other_action(release, group[0], a, cx));
                let buttons: Vec<_> = buttons.collect();
                v_flex()
                    .w_full()
                    .gap_3()
                    .pt_4()
                    .children(self.variant_choice(release, group[0], true, cx))
                    .child(h_flex().flex_wrap().gap_2().children(buttons))
            })
            .collect();
        let percent = |have: u64, size: u64| 100. * have as f32 / size.max(1) as f32;
        let progress = match (&release.state, release.activity) {
            (State::Downloading { have, size, .. }, _) => Some(percent(*have, *size)),
            (
                _,
                Some(Activity::Building {
                    step: Step::Source { have, size },
                    ..
                }),
            ) => Some(percent(have, size)),
            _ => None,
        };
        let built_here = (release.state == State::BuiltHere).then(|| {
            let text = "built on this computer";
            muted(text, cx)
                .id("built-here")
                .role(gpui_kit::Role::Label)
                .aria_label(text)
                .test_support()
                .px_1()
        });
        let waits = main
            .first()
            .is_some_and(|a| release.can_start() && !a.can_start(self.picked(&release.id, a)));
        let text = match waits {
            true => "Ready. Pick a variant to start it.".to_owned(),
            false => release.explain(),
        };
        let state = div().text_color(cx.theme().muted_foreground).child(
            div()
                .id("state")
                .role(gpui_kit::Role::Status)
                .aria_label(text.clone())
                .test_support()
                .child(text),
        );
        // What somebody else wrote stands apart from what Rampe says.
        let needs = release.needs().map(|(heading, text)| {
            v_flex()
                .id("needs")
                .role(gpui_kit::Role::Note)
                .aria_label(format!("{heading} {text}"))
                .test_support()
                .w_full()
                .gap_1()
                .pl_3()
                .border_l_2()
                .border_color(cx.theme().border)
                .child(muted(heading, cx))
                .child(div().child(text))
        });
        v_flex()
            .w_full()
            .gap_3()
            .children(choice.map(|choice| choice.mb_2()))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(self.primary(release, cx))
                    .children(others)
                    .child(self.more(release, cx))
                    .children(built_here),
            )
            .children(progress.map(|percent| {
                Progress::new("progress")
                    .accessibility_label("Download")
                    .value(percent)
                    .small()
                    .w_full()
                    .max_w(px(420.))
            }))
            .child(state)
            .children(needs)
            .children(self.commands(release, cx))
            .children(further)
    }

    /// What Build and Play are going to start, whole and before somebody presses one of them.
    fn commands(&self, release: &Release, cx: &mut Context<Self>) -> Option<AnyElement> {
        let commands = release.commands();
        if commands.is_empty() {
            return None;
        }
        let rows = commands
            .into_iter()
            .enumerate()
            .map(|(at, (what, command))| {
                let label = format!("{what} {}", command.join(" "));
                // Lines end between arguments. Inside of one they do only if it is longer than a
                // line: "--" at the end of one line and its name on the next can't be read.
                let command = command
                    .into_iter()
                    .map(|argument| div().max_w_full().child(argument));
                // As much of it as fits beside the rest. All of it can be scrolled to.
                let command = parts::monospaced(cx)
                    .id(("command", at))
                    .role(gpui_kit::Role::Label)
                    .aria_label(label)
                    .test_support()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap_x(px(7.5))
                    .line_height(px(19.))
                    .max_h(px(19. * 8.))
                    .overflow_y_scroll()
                    .children(command);
                fact(what, command, cx)
            });
        let rows: Vec<_> = rows.collect();
        Some(
            v_flex()
                .w_full()
                .pt_1()
                .gap_2()
                .children(rows)
                .into_any_element(),
        )
    }

    /// A button besides the main one. `first` is the action whose choice of variants it shares.
    fn other_action(
        &self,
        release: &Release,
        first: &Action,
        action: &Action,
        cx: &mut Context<Self>,
    ) -> Button {
        let picked = self.picked(&release.id, first);
        let (id, first, action_id) = (release.id.clone(), first.id.clone(), action.id.clone());
        Button::new(SharedString::from(format!("action-{}", action.id)))
            .outline()
            .large()
            .label(action.label.clone())
            .disabled(!release.can_start() || !action.can_start(picked))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.play(&id, &first, &action_id, window, cx);
            }))
    }

    fn primary(&self, release: &Release, cx: &mut Context<Self>) -> Button {
        let button = Button::new("primary").primary().large().min_w(px(132.));
        let action = release.details.as_ref().and_then(|d| d.actions.first());
        let id = release.id.clone();
        match (&release.state, release.activity, action) {
            (_, Some(Activity::Preparing | Activity::Running), _) => {
                button.label("Starting").loading(true).disabled(true)
            }
            (_, Some(Activity::Building { stopping, .. }), _) => Button::new("stop-build")
                .outline()
                .large()
                .icon(Icon::new(Lucide::Square).size_3p5())
                .label(if stopping { "Stopping" } else { "Stop" })
                .disabled(stopping)
                .on_click(cx.listener(move |this, _, _, _| {
                    this.ask(Intent::StopBuild(id.clone()));
                })),
            (State::NeedsBuilding, ..) => {
                let runs = self.data.all_runs().iter();
                let again = runs.filter(|r| r.release == id).any(Run::is_build);
                button
                    .icon(Icon::new(Lucide::Hammer).size_3p5())
                    .label(if again { "Build again" } else { "Build" })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.build(&id, false, window, cx);
                    }))
            }
            (State::BuildingNotAllowed, ..) => Button::new("allow-building")
                .outline()
                .large()
                .label("Allow building…")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.allow_building(&id.source, window, cx);
                })),
            (State::Ready | State::BuiltHere, None, Some(action)) => {
                let action_id = action.id.clone();
                button
                    .icon(Icon::new(IconName::Play).size_3p5())
                    .label(action.label.clone())
                    .disabled(!action.can_start(self.picked(&id, action)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.play(&id, &action_id, &action_id, window, cx);
                    }))
            }
            (State::Available, ..) => button
                .icon(Icon::new(Lucide::Download).size_4())
                .label("Download")
                .on_click(cx.listener(move |this, _, _, _| {
                    this.ask(Intent::Download(id.clone()));
                })),
            (State::Downloading { stopping, .. }, ..) => Button::new("stop-download")
                .outline()
                .large()
                .label("Stop the download")
                .disabled(*stopping)
                .on_click(cx.listener(move |this, _, _, _| {
                    this.ask(Intent::StopDownload(id.clone()));
                })),
            (state, ..) => button.label(state.word()).disabled(true),
        }
    }

    fn build(
        &mut self,
        release: &ReleaseRef,
        again: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The button may be older than the data.
        if self.data.release(release).is_some_and(Release::can_build) {
            self.leave_text(window, cx);
            self.ask(Intent::Build {
                release: release.clone(),
                again,
            });
        }
    }

    /// What somebody picked for an action that comes first among those that share its choice.
    fn picked(&self, release: &ReleaseRef, first: &Action) -> Option<&Id> {
        self.variants.get(&(release.clone(), first.id.clone()))
    }

    fn play(
        &mut self,
        release: &ReleaseRef,
        first: &Id,
        action: &Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The button may be older than the data.
        let Some(found) = self.data.release(release).filter(|r| r.can_start()) else {
            return;
        };
        let mut actions = found.details.iter().flat_map(|d| &d.actions);
        let Some(action) = actions.find(|a| a.id == *action) else {
            return;
        };
        let picked = self.variants.get(&(release.clone(), first.clone()));
        if !action.can_start(picked) {
            return;
        }
        let play = Intent::Play {
            release: release.clone(),
            action: action.id.clone(),
            variant: action.variant(picked).cloned(),
        };
        self.turn_to_app(window, cx);
        self.ask(play);
    }

    /// The variants for an action, if it has any. `named` says for which one, where another button
    /// doesn't follow this choice.
    fn variant_choice(
        &self,
        release: &Release,
        action: &Action,
        named: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if action.variants.is_empty() {
            return None;
        }
        // Without any variant is a choice of its own, but only where the action works like that.
        let plain = action.is_plain().then_some((None, "Default"));
        let variants = action.variants.iter();
        let variants = variants.map(|v| (Some(v.id.clone()), v.label.as_str()));
        let (ids, labels): (Vec<_>, Vec<_>) = plain.into_iter().chain(variants).unzip();
        let current = action.variant(self.picked(&release.id, action));
        let selected = ids.iter().position(|id| id.as_ref() == current);
        let is_main = release
            .details
            .iter()
            .any(|d| d.actions.first() == Some(action));
        let name = |what: &str| match is_main {
            true => what.to_owned(),
            false => format!("{what}-{}", action.id),
        };
        let radios = labels.into_iter().enumerate().map(|(at, label)| {
            let id = (SharedString::from(name("variant")), at);
            Radio::new(id).label(SharedString::from(label.to_owned()))
        });
        let heading = match named {
            true => format!("Variant for {}", action.label),
            false => "Variant".to_owned(),
        };
        let key = (release.id.clone(), action.id.clone());
        Some(
            v_flex()
                .gap_2()
                .child(muted(heading, cx).text_size(px(13.)))
                .child(
                    RadioGroup::horizontal(SharedString::from(name("variants")))
                        .gap_x_5()
                        .children(radios)
                        .selected_index(selected)
                        .disabled(release.activity.is_some())
                        .on_change(cx.listener(move |this, at: &usize, _, cx| {
                            match &ids[*at] {
                                Some(id) => this.variants.insert(key.clone(), id.clone()),
                                None => this.variants.remove(&key),
                            };
                            cx.notify();
                        })),
                ),
        )
    }

    /// Pin and remove, a step away from Play.
    fn more(&self, release: &Release, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let id = release.id.clone();
        let pinned = release.pinned;
        let running = release.activity.is_some();
        let building = matches!(release.activity, Some(Activity::Building { .. }));
        let built = release.state == State::BuiltHere;
        let removable = release.removable();
        let label = match release.server() {
            Some(_) => "Remove from this computer…",
            None => "Remove…",
        };
        Button::new("more")
            .outline()
            .large()
            .icon(IconName::Ellipsis)
            .accessibility_label("More")
            .dropdown_menu(move |menu, _, _| {
                let (pin, remove) = (this.clone(), this.clone());
                let (pin_id, remove_id) = (id.clone(), id.clone());
                let (pin_label, icon) = match pinned {
                    true => ("Unpin", Lucide::PinOff),
                    false => ("Pin, so cleanup keeps it", Lucide::Pin),
                };
                let why_not = match (pinned, running) {
                    _ if building => Some("Remove… (it is being built)"),
                    (_, true) => Some("Remove… (it is running)"),
                    (true, _) => Some("Remove… (unpin it first)"),
                    _ => None,
                };
                let menu = menu.item(
                    PopupMenuItem::new(pin_label)
                        .icon(Icon::new(icon))
                        .on_click(move |_, _, cx| {
                            let intent = Intent::Pin(Where::Here, pin_id.clone(), !pinned);
                            pin.update(cx, |this, _| this.ask(intent));
                        }),
                );
                let menu = match built {
                    true => {
                        let (again, id) = (this.clone(), id.clone());
                        menu.item(
                            PopupMenuItem::new("Build again")
                                .icon(Icon::new(Lucide::Hammer))
                                .disabled(running)
                                .on_click(move |_, window, cx| {
                                    again.update(cx, |this, cx| {
                                        this.build(&id, true, window, cx);
                                    });
                                }),
                        )
                    }
                    false => menu,
                };
                if !removable {
                    return menu;
                }
                menu.item(
                    PopupMenuItem::new(why_not.unwrap_or(label))
                        .icon(Icon::new(Lucide::Trash))
                        .disabled(why_not.is_some())
                        .on_click(move |_, window, cx| {
                            remove.update(cx, |this, cx| {
                                this.remove(Where::Here, remove_id.clone(), window, cx);
                            });
                        }),
                )
            })
    }

    /// The run that is going on, or the one that has just ended.
    fn run_card(&self, release: &Release, run: &Run, cx: &mut Context<Self>) -> AnyElement {
        let id = run.id.clone();
        let log = Button::new("show-log")
            .ghost()
            .label(if run.shows_log() {
                "Show run"
            } else {
                "Show log"
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show_run(id.clone(), window, cx);
            }));
        let lasted = run.lasted(self.now()).unwrap_or_default();
        let head = h_flex()
            .w_full()
            .gap_2()
            .child(parts::mood_icon(run.mood(), cx))
            .child(
                div()
                    .id("card")
                    .role(gpui_kit::Role::Status)
                    .aria_label(run.outcome())
                    .test_support()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(run.outcome()),
            )
            .children(run.kind().map(|kind| muted(kind, cx)))
            .children(run.variant.clone().map(|v| muted(v, cx)))
            .child(div().flex_1())
            .child(muted(lasted, cx));
        let card = parts::panel(cx).child(head);
        if !run.is_running() {
            let card = card
                .children(run.explain().map(|text| muted(text, cx)))
                .children(run.sending.as_ref().and_then(|s| self.sending(run, s, cx)));
            if !run.is_build() {
                return card
                    .child(self.note_editor(Some(log), cx))
                    .into_any_element();
            }
            // Nobody has to say anything about a build.
            let shown = run.shows_log().then(|| self.log(run, cx));
            return card
                .children(shown)
                .child(h_flex().child(log))
                .into_any_element();
        }
        let id = run.id.clone();
        let shown = run.is_build().then(|| self.log(run, cx));
        let text = match run.here {
            true if run.is_build() => "Nothing starts when it has ended.",
            true => "When it ends, its log is kept and you can write a note.",
            false => "It was started outside this window, so it has to be stopped there.",
        };
        card.child(muted(text, cx))
            .children(shown)
            .child(
                h_flex()
                    .gap_2()
                    .when(run.here, |this| {
                        this.child(
                            Button::new("stop")
                                .outline()
                                .icon(Icon::new(Lucide::Square).size_3p5())
                                .label(if run.stopping { "Stopping" } else { "Stop" })
                                .disabled(run.stopping)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.turn_to_app(window, cx);
                                    this.ask(Intent::Stop(id.clone()));
                                })),
                        )
                    })
                    .child(log)
                    .child(div().flex_1())
                    .child(self.more(release, cx)),
            )
            .into_any_element()
    }

    fn notes(&self, release: &Release, notes: &str, cx: &mut Context<Self>) -> Div {
        let id = SharedString::from(format!("notes-{}", release.id));
        let code = cx.theme().muted;
        div()
            .w_full()
            .text_size(px(14.5))
            .line_height(px(23.))
            .child(
                TextView::markdown(id, notes.to_owned())
                    .selectable(true)
                    .inline_code_style(
                        StyleRefinement::default()
                            .bg(code)
                            .rounded(px(4.))
                            .px(px(4.))
                            .py(px(2.)),
                    )
                    .style(
                        TextViewStyle::default()
                            .paragraph_gap(rems(0.85))
                            .heading_font_size(|level, _| match level {
                                1 => px(18.),
                                2 => px(16.),
                                _ => px(14.5),
                            }),
                    ),
            )
    }

    /// The last runs of a release, each a way to its page.
    fn short_runs(&self, runs: &[&Run], cx: &mut Context<Self>) -> Div {
        const SHOWN: usize = 5;
        let theme = cx.theme();
        let lines = runs.iter().take(SHOWN).enumerate().map(|(at, run)| {
            let id = run.id.clone();
            let note = run.note.lines().next().unwrap_or_default();
            let note = match run.kind() {
                Some(kind) if note.is_empty() => kind.to_owned(),
                Some(kind) => format!("{kind} · {note}"),
                None => note.to_owned(),
            };
            h_flex()
                .id(("run-of-release", at))
                .test_support()
                .w_full()
                .h(px(38.))
                .px_3()
                .gap_3()
                .rounded(theme.radius)
                .hover(|s| s.bg(theme.list_hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_run(id.clone(), window, cx);
                }))
                .child(parts::mood_icon(run.mood(), cx))
                .child(
                    div()
                        .w(px(150.))
                        .flex_none()
                        .truncate()
                        .child(run.outcome()),
                )
                .child(
                    muted(model::ago(run.started, self.now()), cx)
                        .w(px(96.))
                        .flex_none(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(note),
                )
        });
        let lines: Vec<_> = lines.collect();
        v_flex()
            .w_full()
            // The text lines up with the page, the highlight reaches out of it.
            .mx(rems(-0.75))
            .mt(px(-6.))
            .children(lines)
            .when(runs.len() > SHOWN, |this| {
                this.child(
                    h_flex().child(
                        Button::new("all-runs")
                            .ghost()
                            .label(format!("All {} runs", runs.len()))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.go(Section::Runs, window, cx);
                            })),
                    ),
                )
            })
    }

    fn facts(&self, release: &Release, details: &Details, cx: &mut Context<Self>) -> Div {
        let platforms: Vec<_> = details.targets.iter().map(|t| model::platform(t)).collect();
        let id = release.id.release.to_string();
        let revision = details.revision.clone();
        let commit = details.commit.as_ref().map(|c| c.id.clone());
        let commit_name = match revision {
            Some(_) => "Packaging",
            None => "Commit",
        };
        let copied = |name: &'static str, text: String| {
            h_flex()
                .gap_1()
                .child(parts::mono(text.clone(), cx).truncate())
                .child(Clipboard::new(name).value(text))
        };
        let rows = v_flex()
            .w_full()
            .gap_2()
            .child(fact("Published", model::date(details.created), cx))
            .child(fact("Release", copied("copy-release", id), cx))
            .children(revision.map(|r| fact("Revision", copied("copy-revision", r), cx)))
            .children(commit.map(|c| fact(commit_name, copied("copy-commit", c), cx)))
            .child(fact("Builds for", platforms.join(", "), cx))
            .children(
                details
                    .source
                    .map(|bytes| fact("Source", model::bytes(bytes), cx)),
            )
            .child(fact(
                "Signed by",
                h_flex()
                    .gap_2()
                    .child(parts::mono(details.key.clone(), cx))
                    .child(muted(
                        match release.server() {
                            None => "this computer".to_owned(),
                            Some(name) => name.to_string(),
                        },
                        cx,
                    )),
                cx,
            ));
        part("Details", rows)
    }
}

fn is_same_app(one: &Release, other: &Release) -> bool {
    one.id.source == other.id.source && one.id.app == other.id.app
}
