use crate::{
    link::Link,
    mock::{Release, State},
};
use async_channel::Receiver;
use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, Hsla, KeyBinding, ScrollStrategy, SharedString,
    Subscription, Task, TestSupportExt, UniformListScrollHandle, Window, actions,
    assets::IconName as Lucide,
    component::{
        ActiveTheme, Disableable, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::AppMenuBar,
        progress::Progress,
        scroll::ScrollableElement,
        tab::{Tab, TabBar},
        text::{TextView, TextViewStyle},
        v_flex,
    },
    div,
    prelude::*,
    px, rems, uniform_list,
};
use std::rc::Rc;

/// `KeyBinding::new` panics on GPUI's `secondary-` alias, so name the platform's key here.
macro_rules! shortcut {
    ($key:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}
pub(crate) use shortcut;

actions!(rampe, [NextRelease, PreviousRelease, FindRelease]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("down", NextRelease, Some("ReleaseList")),
        KeyBinding::new("up", PreviousRelease, Some("ReleaseList")),
        KeyBinding::new(shortcut!("f"), FindRelease, None),
    ]);
}

/// Starts preparing a release and reports percent. The channel closes when it is done.
/// The app passes a real worker, tests pass a channel they feed themselves.
pub type Prepare = Rc<dyn Fn(&Release) -> Receiver<f32>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Notes,
    Runs,
    Files,
}

const PAGES: [(Page, &str); 3] = [
    (Page::Notes, "Notes"),
    (Page::Runs, "Runs"),
    (Page::Files, "Files"),
];

pub struct Launcher {
    releases: Vec<Release>,
    shown: Vec<usize>,
    selected: Option<usize>,
    page: Page,
    preparing: Option<(usize, f32)>,
    message: Option<SharedString>,
    prepare: Prepare,
    search: Entity<InputState>,
    note: Entity<InputState>,
    menu_bar: Option<Entity<AppMenuBar>>,
    list_focus: FocusHandle,
    list_scroll: UniformListScrollHandle,
    work: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Launcher {
    pub fn new(
        releases: Vec<Release>,
        prepare: Prepare,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a release"));
        let note = cx.new(|cx| InputState::new(window, cx).placeholder("Write a note back"));
        let changed = cx.subscribe(&search, |this, search, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let query = search.read(cx).value().to_lowercase();
                this.filter(&query);
                cx.notify();
            }
        });
        // macOS has its own menu bar at the top of the screen.
        let menu_bar = (!cfg!(target_os = "macos")).then(|| AppMenuBar::new(cx));
        Self {
            shown: (0..releases.len()).collect(),
            selected: (!releases.is_empty()).then_some(0),
            releases,
            page: Page::Notes,
            preparing: None,
            message: None,
            prepare,
            search,
            note,
            menu_bar,
            list_focus: cx.focus_handle(),
            list_scroll: UniformListScrollHandle::new(),
            work: None,
            _subscriptions: vec![changed],
        }
    }

    /// Screenshots look the same on every platform without the in-window menu.
    pub fn hide_menu_bar(&mut self) {
        self.menu_bar = None;
    }

    pub fn selected_id(&self) -> Option<&str> {
        self.selected.map(|ix| self.releases[ix].id.as_str())
    }

    pub fn open(&mut self, link: Link, cx: &mut Context<Self>) {
        let Link::Release(id) = link;
        match self.releases.iter().position(|r| r.id == id) {
            Some(ix) => {
                if !self.shown.contains(&ix) {
                    self.shown = (0..self.releases.len()).collect();
                }
                self.select(ix, cx);
                self.message = None;
            }
            None => {
                self.message = Some(format!("There is no release {id} here.").into());
            }
        }
        cx.notify();
    }

    fn filter(&mut self, query: &str) {
        self.shown = (0..self.releases.len())
            .filter(|&ix| {
                let r = &self.releases[ix];
                r.title.to_lowercase().contains(query) || r.id.contains(query)
            })
            .collect();
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.selected = Some(ix);
        self.message = None;
        if let Some(row) = self.shown.iter().position(|&s| s == ix) {
            self.list_scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let row = self
            .selected
            .and_then(|ix| self.shown.iter().position(|&s| s == ix));
        let next = match row {
            Some(row) => row
                .saturating_add_signed(by)
                .min(self.shown.len().saturating_sub(1)),
            None => 0,
        };
        if let Some(&ix) = self.shown.get(next) {
            self.select(ix, cx);
        }
    }

    pub fn start_primary(&mut self, cx: &mut Context<Self>) {
        let Some(ix) = self.selected else { return };
        match self.releases[ix].state {
            State::Ready => self.message = Some("Started. The log is under Runs.".into()),
            State::Available if self.preparing.is_none() => {
                let progress = (self.prepare)(&self.releases[ix]);
                self.preparing = Some((ix, 0.));
                self.work = Some(cx.spawn(async move |this, cx| {
                    while let Ok(percent) = progress.recv().await {
                        let alive = this.update(cx, |this, cx| {
                            this.preparing = Some((ix, percent));
                            cx.notify();
                        });
                        if alive.is_err() {
                            return;
                        }
                    }
                    let _ = this.update(cx, |this, cx| {
                        this.preparing = None;
                        this.releases[ix].state = State::Ready;
                        cx.notify();
                    });
                }));
            }
            _ => {}
        }
        cx.notify();
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let release = &self.releases[ix];
        let selected = self.selected == Some(ix);
        let dim = matches!(release.state, State::Expired | State::OtherPlatform);
        let row = h_flex()
            .id(("release", ix))
            .role(gpui_kit::Role::ListItem)
            .aria_label(release.title.clone())
            .test_support()
            .w_full()
            .px_3()
            .h(px(50.))
            .gap_3()
            .rounded(theme.radius)
            .when(selected, |this| this.bg(theme.sidebar_accent))
            .when(!selected, |this| this.hover(|s| s.bg(theme.list_hover)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.list_focus.focus(window, cx);
                this.select(ix, cx);
            }))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.5))
                            .when(dim, |this| this.text_color(theme.muted_foreground))
                            .child(release.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child(release.age.clone()),
                    ),
            )
            .child(match self.preparing {
                Some((busy, _)) if busy == ix => Icon::new(IconName::LoaderCircle)
                    .size_3p5()
                    .text_color(theme.primary)
                    .into_any_element(),
                _ => state_icon(release.state, cx),
            });
        // The list measures rows by their content, so the gutter sits outside.
        div().w_full().px_2().child(row).into_any_element()
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .w(px(292.))
            .flex_none()
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border)
            // Room for the traffic lights, which AppKit draws over the sidebar.
            .when(cfg!(target_os = "macos"), |this| this.pt(px(30.)))
            .child(
                v_flex()
                    .px_4()
                    .pt_4()
                    .pb_3()
                    .gap_3()
                    .child(
                        div()
                            .px_1()
                            .text_size(px(15.))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Sunward Court"),
                    )
                    .child(
                        Input::new(&self.search)
                            .id("search")
                            .aria_label("Find a release")
                            .small()
                            .cleanable(true)
                            .prefix(
                                Icon::new(IconName::Search)
                                    .size_3p5()
                                    .text_color(theme.muted_foreground),
                            ),
                    ),
            )
            .child(
                div()
                    .key_context("ReleaseList")
                    .track_focus(&self.list_focus)
                    .on_action(cx.listener(|this, _: &NextRelease, _, cx| this.step(1, cx)))
                    .on_action(cx.listener(|this, _: &PreviousRelease, _, cx| this.step(-1, cx)))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(if self.shown.is_empty() {
                        div()
                            .px_5()
                            .text_color(theme.muted_foreground)
                            .child("Nothing matches.")
                            .into_any_element()
                    } else {
                        uniform_list(
                            "releases",
                            self.shown.len(),
                            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                range
                                    .map(|row| this.row(this.shown[row], cx))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.list_scroll)
                        .size_full()
                        .into_any_element()
                    })
                    .vertical_scrollbar(&self.list_scroll),
            )
    }

    fn primary_button(&self, ix: usize, cx: &mut Context<Self>) -> Button {
        let release = &self.releases[ix];
        let busy = matches!(self.preparing, Some((p, _)) if p == ix);
        let button = Button::new("primary")
            .primary()
            .large()
            .min_w(px(132.))
            .on_click(cx.listener(|this, _, _, cx| this.start_primary(cx)));
        match release.state {
            State::Ready => button
                .icon(Icon::new(IconName::Play).size_4())
                .label("Play"),
            State::Available if busy => button.label("Downloading").disabled(true),
            State::Available => button
                .icon(Icon::new(Lucide::Download).size_4())
                .label("Download")
                .disabled(self.preparing.is_some()),
            other => button.label(other.label()).disabled(true),
        }
    }

    fn detail(&self, ix: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let release = &self.releases[ix];
        let muted = theme.muted_foreground;
        let code = theme.muted;
        let progress = self.preparing.filter(|(p, _)| *p == ix).map(|(_, v)| v);
        let explain = match release.state {
            State::Refused => Some("Its signature does not match the key you trust."),
            State::NeedsBuild => Some("You have not allowed this source to build here."),
            State::Expired => Some("The files were cleaned up. The notes stay."),
            State::OtherPlatform => Some("Made for Linux only."),
            _ => None,
        };
        v_flex()
            .w_full()
            .max_w(px(760.))
            .px_10()
            .pt_10()
            .pb_12()
            .gap_6()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .id("title")
                            .role(gpui_kit::Role::Heading)
                            .aria_label(release.title.clone())
                            .test_support()
                            .text_size(px(25.))
                            .line_height(px(32.))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(release.title.clone()),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .text_color(muted)
                            .child(release.age.clone())
                            .child("·")
                            .child(
                                div()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_size(px(12.5))
                                    .child(release.commit.clone()),
                            )
                            .child("·")
                            .child(format!("{} MB", release.size_mb)),
                    ),
            )
            .child(
                h_flex()
                    .gap_4()
                    .min_h(px(40.))
                    .child(self.primary_button(ix, cx))
                    .when_some(progress, |this, value| {
                        this.child(
                            h_flex()
                                .flex_1()
                                .gap_3()
                                .child(
                                    Progress::new("progress")
                                        .accessibility_label("Download")
                                        .value(value)
                                        .small()
                                        .flex_1(),
                                )
                                .child(
                                    div()
                                        .w(px(40.))
                                        .text_color(muted)
                                        .child(format!("{value:.0}%")),
                                ),
                        )
                    })
                    .when_some(
                        self.message
                            .clone()
                            .or(explain.map(SharedString::from))
                            .filter(|_| progress.is_none()),
                        |this, text| {
                            this.child(
                                div()
                                    .id("message")
                                    .role(gpui_kit::Role::Status)
                                    .aria_label(text.clone())
                                    .test_support()
                                    .flex_1()
                                    .text_color(muted)
                                    .child(text),
                            )
                        },
                    ),
            )
            .child(
                h_flex().child(
                    TabBar::new("pages")
                        .segmented()
                        .selected_index(
                            PAGES.iter().position(|(p, _)| *p == self.page).unwrap_or(0),
                        )
                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                            this.page = PAGES[*ix].0;
                            cx.notify();
                        }))
                        .children(PAGES.map(|(_, label)| Tab::new().label(label).px_4())),
                ),
            )
            .child(match self.page {
                Page::Notes => div()
                    .text_size(px(14.5))
                    .line_height(px(23.))
                    .child(
                        TextView::markdown(("notes", ix), release.notes.clone())
                            .selectable(true)
                            .inline_code_style(
                                gpui_kit::StyleRefinement::default()
                                    .bg(code)
                                    .rounded(px(4.))
                                    .px(px(4.))
                                    .py(px(2.)),
                            )
                            .style(
                                TextViewStyle::default()
                                    .paragraph_gap(rems(0.85))
                                    .heading_font_size(|level, _| match level {
                                        1 => px(20.),
                                        2 => px(16.5),
                                        _ => px(14.5),
                                    }),
                            ),
                    )
                    .into_any_element(),
                Page::Runs => div()
                    .text_color(muted)
                    .child("No runs yet. Press Play and its log appears here.")
                    .into_any_element(),
                Page::Files => v_flex()
                    .gap_1()
                    .child("Sunward.app")
                    .child(
                        div()
                            .text_color(muted)
                            .child(format!("{} MB on this Mac", release.size_mb)),
                    )
                    .into_any_element(),
            })
    }

    fn note_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.note.read(cx).value().trim().is_empty();
        h_flex()
            .w_full()
            .max_w(px(760.))
            .px_10()
            .py_4()
            .gap_2()
            .child(
                Input::new(&self.note)
                    .id("note")
                    .aria_label("Note")
                    .flex_1(),
            )
            .child(
                Button::new("send")
                    .label("Send")
                    .disabled(empty)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.note
                            .update(cx, |note, cx| note.set_value("", window, cx));
                        this.message = Some("Your note is on its way.".into());
                        cx.notify();
                    })),
            )
    }
}

fn state_icon(state: State, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let icon = |icon: Icon, color: Hsla| icon.size_3p5().text_color(color).into_any_element();
    let quiet = theme.muted_foreground.opacity(0.7);
    match state {
        State::Ready => icon(Icon::new(IconName::CircleCheck), theme.primary),
        State::Available => icon(Icon::new(Lucide::Download), quiet),
        State::NeedsBuild => icon(Icon::new(Lucide::Hammer), quiet),
        State::OtherPlatform => icon(Icon::new(Lucide::MonitorOff), quiet),
        State::Refused => icon(Icon::new(Lucide::ShieldX), theme.danger),
        State::Expired => div().into_any_element(),
    }
}

impl Render for Launcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_action(cx.listener(|this, _: &FindRelease, window, cx| {
                this.search.update(cx, |s, cx| s.focus(window, cx));
            }))
            .when_some(self.menu_bar.clone(), |this, bar| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .bg(theme.sidebar)
                        .border_b_1()
                        .border_color(theme.border)
                        .child(bar),
                )
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(self.sidebar(cx))
                    .child(match self.selected {
                        Some(ix) => v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(
                                div().flex_1().min_h_0().child(
                                    div()
                                        .id(("detail", ix))
                                        .size_full()
                                        .overflow_y_scrollbar()
                                        .child(self.detail(ix, cx)),
                                ),
                            )
                            .child(self.note_bar(cx))
                            .into_any_element(),
                        None => div()
                            .p_10()
                            .text_color(cx.theme().muted_foreground)
                            .child("No releases yet.")
                            .into_any_element(),
                    }),
            )
    }
}
