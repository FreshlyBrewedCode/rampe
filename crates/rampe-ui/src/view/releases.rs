//! The list of releases and the page of one.

use std::rc::Rc;

use gpui_kit::{
    AnyElement, Context, Div, FontWeight, SharedString, StyleRefinement, TestSupportExt,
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
use crate::model::{self, Activity, Choice, Details, Intent, Release, Run, State, Where};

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
        if !still_there {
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
            .children(self.servers(cx))
    }

    /// Where else releases come from, and whether that works at the moment.
    fn servers(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.data.servers.is_empty() {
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
        let lines: Vec<_> = lines.collect();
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
                .children(lines),
        )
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
            _ if matches!(release.state, State::Downloading { .. }) => release.explain(),
            (Some(details), _) => model::ago(details.created, self.now()),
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
            (release.title.clone().into(), second.into()),
            icon,
            is_selected(release, self.release.as_ref()),
            !matches!(
                release.state,
                State::Ready | State::Available | State::Downloading { .. } | State::NeedsBuilding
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
                    .children(source.map(|source| {
                        h_flex()
                            .gap_1()
                            .flex_none()
                            .child(Icon::new(Lucide::Server).size_3())
                            .child(source)
                    }))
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
                _ if release.activity == Some(Activity::Running) => None,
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
                .child(dot())
                .child(parts::mono(model::origin(details), cx))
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
        let variants = details.map(|d| d.variants.as_slice()).unwrap_or_default();
        let choosing = !variants.is_empty() && release.state == State::Ready;
        let others = details.map(|d| d.actions.as_slice()).unwrap_or_default();
        let others = others.iter().skip(1).map(|action| {
            let (id, action_id) = (release.id.clone(), action.id.clone());
            Button::new(SharedString::from(format!("action-{}", action.id)))
                .outline()
                .large()
                .label(action.label.clone())
                .disabled(!release.can_start())
                .on_click(cx.listener(move |this, _, _, _| this.play(&id, &action_id)))
        });
        let others: Vec<_> = others.collect();
        let progress = match release.state {
            State::Downloading { have, size, .. } => Some(100. * have as f32 / size.max(1) as f32),
            _ => None,
        };
        let state = div().text_color(cx.theme().muted_foreground).child(
            div()
                .id("state")
                .role(gpui_kit::Role::Status)
                .aria_label(release.explain())
                .test_support()
                .child(release.explain()),
        );
        v_flex()
            .w_full()
            .gap_3()
            .when(choosing, |this| {
                this.child(self.variant_choice(release, variants, cx).mb_2())
            })
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(self.primary(release, cx))
                    .when(release.state == State::Ready, |this| this.children(others))
                    .child(self.more(release, cx)),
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
    }

    fn primary(&self, release: &Release, cx: &mut Context<Self>) -> Button {
        let button = Button::new("primary").primary().large().min_w(px(132.));
        let action = release.details.as_ref().and_then(|d| d.actions.first());
        let id = release.id.clone();
        match (&release.state, release.activity, action) {
            (State::Ready, Some(Activity::Preparing), _) => {
                button.label("Starting").loading(true).disabled(true)
            }
            (State::Ready, None, Some(action)) => {
                let action_id = action.id.clone();
                button
                    .icon(Icon::new(IconName::Play).size_3p5())
                    .label(action.label.clone())
                    .on_click(cx.listener(move |this, _, _, _| this.play(&id, &action_id)))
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

    fn play(&mut self, release: &ReleaseRef, action: &Id) {
        // The button may be older than the data.
        if !self.data.release(release).is_some_and(Release::can_start) {
            return;
        }
        self.ask(Intent::Play {
            release: release.clone(),
            action: action.clone(),
            variant: self.variants.get(release).cloned(),
        });
    }

    fn variant_choice(
        &self,
        release: &Release,
        variants: &[Choice],
        cx: &mut Context<Self>,
    ) -> Div {
        let chosen = self.variants.get(&release.id);
        let chosen = variants.iter().position(|v| Some(&v.id) == chosen);
        let radio = |at: usize, label: &str| {
            Radio::new(("variant", at)).label(SharedString::from(label.to_owned()))
        };
        let all = std::iter::once(radio(0, "Default")).chain(
            variants
                .iter()
                .enumerate()
                .map(|(at, v)| radio(at + 1, &v.label)),
        );
        let ids: Vec<Id> = variants.iter().map(|v| v.id.clone()).collect();
        let id = release.id.clone();
        v_flex()
            .gap_2()
            .child(muted("Variant", cx).text_size(px(13.)))
            .child(
                RadioGroup::horizontal("variants")
                    .gap_x_5()
                    .children(all)
                    .selected_index(Some(chosen.map_or(0, |at| at + 1)))
                    .disabled(release.activity.is_some())
                    .on_change(cx.listener(move |this, at: &usize, _, cx| {
                        match at.checked_sub(1) {
                            Some(at) => this.variants.insert(id.clone(), ids[at].clone()),
                            None => this.variants.remove(&id),
                        };
                        cx.notify();
                    })),
            )
    }

    /// Pin and remove, a step away from Play.
    fn more(&self, release: &Release, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let id = release.id.clone();
        let pinned = release.pinned;
        let running = release.activity.is_some();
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
            .label("Show log")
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
            .children(run.variant.clone().map(|v| muted(v, cx)))
            .child(div().flex_1())
            .child(muted(lasted, cx));
        let card = parts::panel(cx).child(head);
        if !run.is_running() {
            return card
                .children(run.explain().map(|text| muted(text, cx)))
                .children(run.sending.as_ref().and_then(|s| self.sending(run, s, cx)))
                .child(self.note_editor(Some(log), cx))
                .into_any_element();
        }
        let id = run.id.clone();
        let text = match run.here {
            true => "When it ends, its log is kept and you can write a note.",
            false => "It was started outside this window, so it has to be stopped there.",
        };
        card.child(muted(text, cx))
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
                                .on_click(cx.listener(move |this, _, _, _| {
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
            let note = run.note.lines().next().unwrap_or_default().to_owned();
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
        let commit = details.commit.as_ref().map(|c| c.id.clone());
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
            .children(commit.map(|c| fact("Commit", copied("copy-commit", c), cx)))
            .child(fact("Builds for", platforms.join(", "), cx))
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
