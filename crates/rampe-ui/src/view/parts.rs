//! Pieces that several pages use.

use gpui_kit::{
    AnyElement, App, Div, FontWeight, Hsla, Pixels, Role, ScrollHandle, SharedString,
    TestSupportExt, Window,
    assets::IconName as Lucide,
    component::{
        ActiveTheme, Icon, IconName, Sizable, StyledExt, button::ButtonVariant, h_flex,
        spinner::Spinner, v_flex,
    },
    div,
    prelude::*,
    px,
};

use rampe_core::building::BuildingQuestion;

use crate::model::{self, Mood, State, Where};
use crate::project::Going;

/// Text that explains rather than leads.
pub fn muted(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

pub fn title(text: impl Into<SharedString>) -> impl IntoElement {
    let text = text.into();
    div()
        .id("title")
        .role(Role::Heading)
        .aria_label(text.clone())
        .test_support()
        .text_size(px(25.))
        .line_height(px(32.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

/// A part of a page with its heading.
pub fn part(heading: impl Into<SharedString>, content: impl IntoElement) -> Div {
    v_flex()
        .w_full()
        .gap_3()
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(heading.into()),
        )
        .child(content)
}

/// An id that is plain for this computer and carries the name of a build server.
pub fn named(at: &Where, what: &str) -> SharedString {
    match at {
        Where::Here => what.to_owned(),
        Where::Server(name) => format!("{what}-{name}"),
    }
    .into()
}

pub fn mono(text: impl Into<SharedString>, cx: &App) -> Div {
    monospaced(cx).child(text.into())
}

/// A box for text in which every character is as wide as the next.
pub fn monospaced(cx: &App) -> Div {
    div()
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(px(12.5))
}

/// A name and its value, aligned with the others below each other.
pub fn fact(name: impl Into<SharedString>, value: impl IntoElement, cx: &App) -> Div {
    h_flex()
        .w_full()
        .items_start()
        .gap_4()
        .child(muted(name, cx).w(px(112.)).flex_none())
        .child(div().flex_1().min_w_0().child(value))
}

/// A bordered box for something that is going on.
pub fn panel(cx: &App) -> Div {
    v_flex()
        .w_full()
        .p_4()
        .gap_3()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().muted.opacity(0.45))
}

/// Says what went wrong, and what now.
pub fn trouble(heading: impl Into<SharedString>, text: impl Into<SharedString>, cx: &App) -> Div {
    let danger = cx.theme().danger;
    let heading = heading.into();
    let text = text.into();
    h_flex()
        .w_full()
        .items_start()
        .gap_3()
        .p_4()
        .rounded(cx.theme().radius_lg)
        .bg(danger.opacity(0.09))
        .child(icon(IconName::TriangleAlert, danger).mt(px(3.)))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(danger)
                        .child(heading),
                )
                .child(
                    div()
                        .id("trouble")
                        .role(Role::Status)
                        .aria_label(text.clone())
                        .test_support()
                        .child(text),
                ),
        )
}

/// A page that has nothing to show, and what to do about it.
pub fn empty(
    icon: impl Into<Icon>,
    heading: &'static str,
    lines: impl IntoIterator<Item = AnyElement>,
    cx: &App,
) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .p_10()
        .child(
            v_flex()
                .max_w(px(460.))
                .gap_3()
                .items_center()
                .text_center()
                .child(
                    icon.into()
                        .size_8()
                        .text_color(cx.theme().muted_foreground.opacity(0.6)),
                )
                .child(
                    div()
                        .id("empty")
                        .role(Role::Heading)
                        .aria_label(heading)
                        .test_support()
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(heading),
                )
                .children(lines),
        )
        .into_any_element()
}

/// Something to type into a terminal.
pub fn command(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    mono(text, cx)
        .px_3()
        .py_1p5()
        .rounded(cx.theme().radius)
        .bg(cx.theme().muted)
        .into_any_element()
}

pub fn icon(icon: impl Into<Icon>, color: Hsla) -> Icon {
    icon.into().size_3p5().text_color(color)
}

/// A word on a quiet background.
pub fn tag(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .flex_none()
        .px_1p5()
        .rounded(px(5.))
        .bg(cx.theme().muted)
        .text_size(px(12.))
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

pub fn dot() -> Div {
    div().child("·")
}

pub fn state_icon(state: &State, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let quiet = theme.muted_foreground.opacity(0.7);
    match state {
        State::Ready => icon(IconName::CircleCheck, theme.primary),
        State::Available => icon(Lucide::Download, quiet),
        State::Downloading { .. } => return busy(cx),
        State::BuildingNotAllowed | State::NeedsBuilding => icon(Lucide::Hammer, quiet),
        State::BuiltHere => icon(IconName::CircleCheck, theme.primary),
        State::Expired => icon(Lucide::Archive, quiet),
        State::OtherPlatform => icon(Lucide::MonitorOff, quiet),
        State::OnlyBranch => icon(Lucide::GitBranch, quiet),
        State::Refused { .. } => icon(Lucide::ShieldX, theme.danger),
    }
    .into_any_element()
}

pub fn mood_icon(mood: Mood, cx: &App) -> AnyElement {
    let theme = cx.theme();
    match mood {
        Mood::Busy => return busy(cx),
        Mood::Good => icon(IconName::CircleCheck, theme.primary),
        Mood::Quiet => icon(Lucide::CircleStop, theme.muted_foreground),
        Mood::Bad => icon(IconName::CircleX, theme.danger),
    }
    .into_any_element()
}

pub fn busy(cx: &App) -> AnyElement {
    Spinner::new()
        .with_size(px(14.))
        .color(cx.theme().primary)
        .into_any_element()
}

/// Something in the bar that somebody can turn to later. `what` is for whoever has it read aloud.
pub fn chip(
    id: &'static str,
    mark: Lucide,
    label: String,
    what: &str,
    cx: &App,
) -> gpui_kit::component::button::Button {
    use gpui_kit::component::button::{Button, ButtonVariants};
    let quiet = cx.theme().muted_foreground;
    Button::new(id)
        .ghost()
        .small()
        .accessibility_label(format!("{label}, {what}"))
        .child(
            h_flex()
                .gap_2()
                .max_w(px(340.))
                .text_color(quiet)
                .child(icon(mark, quiet))
                .child(div().truncate().child(label)),
        )
}

/// Asks before something that can't be undone. `done` runs only after a press on `button`.
pub fn confirm(
    heading: String,
    text: String,
    button: &'static str,
    done: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    confirm_or(heading, text, button, done, |_| {}, window, cx);
}

/// As [`confirm`]. `cancelled` runs when the question goes away without a press on `button`.
pub fn confirm_or(
    heading: String,
    text: String,
    button: &'static str,
    done: impl Fn(&mut Window, &mut App) + 'static,
    cancelled: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    use gpui_kit::component::WindowExt;
    let done = std::rc::Rc::new(done);
    let cancelled = std::rc::Rc::new(cancelled);
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let (done, cancelled) = (done.clone(), cancelled.clone());
        dialog
            .width(px(420.))
            .title(heading.clone())
            .description(text.clone())
            .confirm()
            .ok_text(button)
            .ok_variant(ButtonVariant::Danger)
            .on_ok(move |_, window, cx| {
                done(window, cx);
                true
            })
            .on_cancel(move |_, _, cx| {
                cancelled(cx);
                true
            })
    });
}

/// A source that a link invites to.
pub struct Offer {
    pub heading: String,
    /// What it means to trust it.
    pub text: &'static str,
    /// Where it is, with a word for that.
    pub place: (&'static str, String),
    pub keys: Vec<String>,
    /// What else somebody should notice.
    pub note: Option<String>,
}

/// Asks whether to trust a source. Other than in [`confirm`], the Enter key only closes it: this
/// opens by itself when somebody follows a link, maybe while typing something else.
pub fn confirm_source(
    offer: Offer,
    done: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    use gpui_kit::component::{
        WindowExt,
        button::{Button, ButtonVariants},
        dialog::DialogFooter,
    };
    let done = std::rc::Rc::new(done);
    window.open_dialog(cx, move |dialog, _, cx| {
        let keys = offer.keys.iter().map(|key| {
            fact(
                "Key",
                mono(key.clone(), cx)
                    .id("fingerprint")
                    .role(Role::Label)
                    .aria_label(key.clone())
                    .test_support(),
                cx,
            )
        });
        let keys: Vec<_> = keys.collect();
        let (what, place) = offer.place.clone();
        let done = done.clone();
        dialog
            .width(px(480.))
            .title(offer.heading.clone())
            .child(
                v_flex()
                    .gap_4()
                    .child(muted(offer.text, cx))
                    .child(
                        v_flex()
                            .gap_2()
                            .child(fact(what, mono(place, cx), cx))
                            .children(keys),
                    )
                    .children(offer.note.clone().map(|text| {
                        muted(text.clone(), cx)
                            .id("offer-note")
                            .role(Role::Status)
                            .aria_label(text)
                            .test_support()
                    })),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("cancel")
                            .outline()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("trust")
                            .primary()
                            .label("Trust and add")
                            .on_click(move |_, window, cx| {
                                done(window, cx);
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}

/// Asks whether releases of a source may be built here, `whose` follows “releases”.
pub fn confirm_building(
    whose: String,
    question: BuildingQuestion,
    done: impl Fn(BuildingQuestion) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let paragraphs = model::paragraphs(&question).into_iter();
    let ask = Question {
        heading: format!("Allow building releases {whose}?"),
        paragraphs: paragraphs.map(|text| (text, false)).collect(),
        lists: Vec::new(),
        button: ("allow", "Allow building"),
    };
    confirm_question(ask, move |_, _| done(question.clone()), window, cx);
}

/// Something that takes several paragraphs to say.
pub struct Question {
    pub heading: String,
    /// Each with whether it is something to compare letter by letter, such as an address.
    pub paragraphs: Vec<(String, bool)>,
    /// Below that: some words each, and files with their sizes.
    pub lists: Vec<(String, Vec<Going>)>,
    /// The id and the text of the button that agrees.
    pub button: (&'static str, &'static str),
}

/// Asks for a decision that needs some reading. As in [`confirm_source`], the Enter key only closes
/// it, and the button that stands out changes nothing.
pub fn confirm_question(
    question: Question,
    done: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    use gpui_kit::component::{
        WindowExt,
        button::{Button, ButtonVariants},
        dialog::DialogFooter,
        scroll::ScrollableElement,
    };
    let done = std::rc::Rc::new(done);
    window.open_dialog(cx, move |dialog, window, cx| {
        let paragraphs = question.paragraphs.iter();
        let size = |size: Option<u64>| match size {
            None => "removed".to_owned(),
            Some(0) => "empty".to_owned(),
            Some(size) => model::bytes(size),
        };
        let whole = paragraphs.clone().map(|(text, _)| text.clone());
        let listed = question.lists.iter().flat_map(|(text, files)| {
            let files = files.iter();
            let files = files.map(|(path, bytes)| format!("{path}, {}", size(*bytes)));
            std::iter::once(text.clone()).chain(files)
        });
        let whole: Vec<_> = whole.chain(listed).collect();
        let whole = whole.join("\n");
        let paragraphs = paragraphs.map(|(text, exact)| match exact {
            true => mono(text.clone(), cx)
                .w_full()
                .text_color(cx.theme().foreground),
            false => div().w_full().child(text.clone()),
        });
        let paragraphs: Vec<_> = paragraphs.collect();
        let lists = question.lists.iter().map(|(text, files)| {
            let files = files.iter().map(|(path, bytes)| {
                let path = mono(path.clone(), cx).text_color(cx.theme().foreground);
                let size = div().flex_none().text_size(px(13.)).child(size(*bytes));
                h_flex()
                    .w_full()
                    .gap_4()
                    .items_start()
                    .child(path.flex_1().min_w_0())
                    .child(size)
            });
            v_flex()
                .w_full()
                .gap_3()
                .child(text.clone())
                .child(v_flex().w_full().gap_1p5().children(files))
        });
        let lists: Vec<_> = lists.collect();
        let done = done.clone();
        let highest = (window.viewport_size().height - px(220.)).max(px(120.));
        let (id, label) = question.button;
        dialog
            .width(px(540.))
            .title(question.heading.clone())
            .child(
                div()
                    .id("question-page")
                    .w_full()
                    .max_h(highest)
                    .overflow_y_scrollbar()
                    .child(
                        v_flex()
                            .id("question")
                            .role(Role::Document)
                            .aria_label(whole)
                            .test_support()
                            .w_full()
                            .gap_3()
                            .text_color(cx.theme().muted_foreground)
                            .children(paragraphs)
                            .children(lists),
                    ),
            )
            .footer(
                DialogFooter::new()
                    // The first one has the keyboard.
                    .child(
                        Button::new("cancel")
                            .primary()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(Button::new(id).outline().label(label).on_click(
                        move |_, window, cx| {
                            done(window, cx);
                            window.close_dialog(cx);
                        },
                    )),
            )
    });
}

/// The end of what a program has printed.
pub fn log(text: String, scroll: &ScrollHandle, cx: &App) -> AnyElement {
    use gpui_kit::component::{clipboard::Clipboard, scroll::ScrollableElement};
    if text.is_empty() {
        return muted("It printed nothing.", cx).into_any_element();
    }
    let theme = cx.theme();
    v_flex()
        .w_full()
        .gap_2()
        .child(
            div()
                .relative()
                .w_full()
                .rounded(theme.radius)
                .bg(theme.muted)
                .child(
                    div()
                        .id("log")
                        .role(Role::Label)
                        .aria_label(text.clone())
                        .test_support()
                        .w_full()
                        .max_h(px(280.))
                        .overflow_y_scroll()
                        .track_scroll(scroll)
                        .p_3()
                        .child(
                            mono(text.clone(), cx)
                                .text_size(px(12.))
                                .line_height(px(18.)),
                        ),
                )
                .vertical_scrollbar(scroll),
        )
        .child(
            h_flex()
                .gap_1()
                .text_size(px(13.))
                .child(muted("The end of its output", cx))
                .child(
                    Clipboard::new("copy-log")
                        .tooltip("Copy the log")
                        .value(text),
                ),
        )
        .into_any_element()
}

/// The width of text that is comfortable to read.
pub const COLUMN: Pixels = px(760.);

/// The width of a table that is comfortable to follow from one side to the other.
pub const TABLE: Pixels = px(1040.);

/// A page that scrolls when it is too long.
pub fn page(id: impl Into<gpui_kit::ElementId>, width: Pixels, content: Div) -> AnyElement {
    use gpui_kit::component::scroll::ScrollableElement;
    div()
        .id(id)
        .size_full()
        .overflow_y_scrollbar()
        .child(
            content
                .w_full()
                .max_w(width)
                .px_10()
                .pt_8()
                .pb_12()
                .gap_7()
                .v_flex(),
        )
        .into_any_element()
}

/// A page with one column of text in the middle.
pub fn centred(id: impl Into<gpui_kit::ElementId>, content: Div) -> AnyElement {
    use gpui_kit::component::scroll::ScrollableElement;
    div()
        .id(id)
        .size_full()
        .overflow_y_scrollbar()
        .child(
            h_flex()
                .w_full()
                .justify_center()
                .child(content.w_full().max_w(COLUMN).px_10().pt_8().pb_12()),
        )
        .into_any_element()
}

/// Something that changes by itself, for whoever has the page read aloud.
pub fn status(id: &'static str, text: String, cx: &App) -> Div {
    div().child(
        muted(text.clone(), cx)
            .id(id)
            .role(Role::Status)
            .aria_label(text)
            .test_support(),
    )
}

/// A thing to decide where nobody did anything wrong and nothing is lost, so that it doesn't look
/// like an error.
pub fn calm(
    heading: &'static str,
    id: &'static str,
    text: String,
    below: Option<Div>,
    cx: &App,
) -> Div {
    panel(cx).child(
        v_flex()
            .w_full()
            .gap_1()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(heading))
            .child(status(id, text, cx))
            .children(below),
    )
}
