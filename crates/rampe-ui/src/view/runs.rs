//! The list of runs and the page of one.

use gpui_kit::{
    AnyElement, Context, Div, SharedString, TestSupportExt,
    assets::IconName as Lucide,
    component::{
        ActiveTheme, Icon, IconName, button::Button, clipboard::Clipboard, h_flex,
        scroll::ScrollableElement, v_flex,
    },
    div,
    prelude::*,
    px, uniform_list,
};

use super::Launcher;
use super::parts::{self, dot, fact, muted, part};
use crate::model::{self, Intent, Mood, Run, Sending};

impl Launcher {
    pub(super) fn runs_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let runs = match &self.data.runs {
            Ok(runs) if runs.is_empty() => {
                let text =
                    "Start a release. Its log, the files it leaves and your note are kept here.";
                let line = muted(text, cx).into_any_element();
                return parts::empty(IconName::Play, "No runs yet", [line], cx);
            }
            Err(reason) => {
                let line = muted(reason.clone(), cx).into_any_element();
                let icon = IconName::TriangleAlert;
                return parts::empty(icon, "The runs can't be read", [line], cx);
            }
            Ok(runs) => runs,
        };
        let list = div()
            .relative()
            .size_full()
            .pt_2()
            .child(
                uniform_list(
                    "runs",
                    runs.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range.map(|at| this.run_row(at, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.runs_scroll)
                .size_full(),
            )
            .vertical_scrollbar(&self.runs_scroll);
        let detail = match self.run.as_ref().and_then(|id| self.data.run(id)) {
            Some(run) => {
                let id = SharedString::from(format!("run-{}", run.id));
                parts::page(id, parts::COLUMN, self.run_detail(run, cx))
            }
            None => div().into_any_element(),
        };
        self.two_panes(list, detail, cx)
    }

    fn run_row(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let run = &self.data.all_runs()[at];
        let ago = model::ago(run.started, self.now());
        let sending = match (&run.sending, &run.note_sending) {
            (Some(Sending::Unsent), _) => Some("not sent"),
            (Some(Sending::Now), _) | (_, Some(Sending::Now)) => Some("sending"),
            (Some(Sending::Failed { .. }), _) => Some("sending failed"),
            _ if run.is_unsent() => Some("note not sent"),
            _ => None,
        };
        // There is room for one more thing, so the more urgent one. What wasn't what was published
        // says so first.
        let more = sending.or(run
            .kind()
            .is_none()
            .then_some(run.variant.as_deref())
            .flatten());
        let second = match (run.kind(), more.or(run.from.as_deref())) {
            (Some(kind), Some(more)) => format!("{kind} · {more}"),
            (Some(kind), None) => format!("{kind} · {ago}"),
            (None, Some(more)) => format!("{ago} · {more}"),
            (None, None) => ago,
        };
        let label = match run.kind() {
            Some(kind) => format!("{}, {kind}", run.title),
            None => run.title.clone(),
        };
        let id = run.id.clone();
        self.row(
            ("run", at).into(),
            label.into(),
            (run.title.clone().into(), second.into()),
            parts::mood_icon(run.mood(), cx),
            self.run.as_ref() == Some(&run.id),
            false,
            move |this, window, cx| this.show_run(id.clone(), window, cx),
            cx,
        )
    }

    fn run_detail(&self, run: &Run, cx: &mut Context<Self>) -> Div {
        let bad = run.mood() == Mood::Bad;
        let explain = run.explain().map(|text| match bad {
            true => parts::trouble(run.outcome(), text, cx).into_any_element(),
            false => muted(text, cx).into_any_element(),
        });
        v_flex()
            .child(self.run_header(run, cx))
            .children(run.about().map(|text| {
                div()
                    .id("about-run")
                    .role(gpui_kit::Role::Label)
                    .aria_label(text)
                    .test_support()
                    .child(muted(text, cx))
            }))
            .children(explain)
            .children(run.sending.as_ref().and_then(|s| self.sending(run, s, cx)))
            .children(match (&run.from, run.is_running()) {
                (Some(_), _) if run.note.is_empty() => None,
                (Some(_), _) => {
                    let arrived = run.note_arrived.map(|at| model::ago(at, self.now()));
                    let arrived =
                        arrived.map(|ago| muted(format!("Arrived {ago}"), cx).text_size(px(13.)));
                    let note = v_flex().gap_2().child(run.note.clone()).children(arrived);
                    Some(part("Note", note).into_any_element())
                }
                (None, true) => {
                    let text = "The note can be written when it has ended.";
                    Some(muted(text, cx).into_any_element())
                }
                (None, false) => {
                    Some(part("Your note", self.note_editor(None, cx)).into_any_element())
                }
            })
            .child(part("Log", self.log(run, cx)))
            .when(!run.files.is_empty() || run.files_dropped > 0, |this| {
                this.child(part("Files it left", self.files(run, cx)))
            })
            .child(self.run_facts(run, cx))
    }

    fn run_header(&self, run: &Run, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let outcome = run.outcome();
        v_flex()
            .gap_1()
            .child(muted(run.app.clone(), cx))
            .child(parts::title(run.title.clone()))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .text_color(theme.muted_foreground)
                    .child(parts::mood_icon(run.mood(), cx))
                    .child(
                        div()
                            .id("outcome")
                            .role(gpui_kit::Role::Status)
                            .aria_label(outcome.clone())
                            .test_support()
                            .text_color(match run.mood() {
                                Mood::Bad => theme.danger,
                                _ => theme.foreground,
                            })
                            .child(outcome),
                    )
                    .children(
                        run.lasted(self.now())
                            .map(|text| h_flex().gap_2().child(dot()).child(text)),
                    )
                    .children(
                        run.variant
                            .clone()
                            .map(|text| h_flex().gap_2().child(dot()).child(text)),
                    )
                    .child(dot())
                    .child(model::ago(run.started, self.now())),
            )
    }

    /// What is wrong with sending the report or the note, if something is. The line below the note
    /// says the rest.
    pub(super) fn sending(
        &self,
        run: &Run,
        sending: &Sending,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if run.is_running() {
            return None;
        }
        let id = run.id.clone();
        let button = |label: &'static str| {
            Button::new("send")
                .outline()
                .label(label)
                .on_click(cx.listener(move |this, _, _, _| this.ask(Intent::Send(id.clone()))))
        };
        let server = &run.release.source;
        let (heading, reason) = match (sending, &run.note_sending) {
            (Sending::Unsent, _) => {
                let text = format!("The report goes to {server} as soon as that answers.");
                let row = h_flex().gap_3().child(button("Send now"));
                return Some(row.child(muted(text, cx)).into_any_element());
            }
            (Sending::Failed { reason, .. }, _) => ("The report wasn't sent", reason),
            (
                Sending::Sent,
                Some(Sending::Failed { reason, .. } | Sending::ServerTooOld { reason }),
            ) => ("The note wasn't sent", reason),
            _ => return None,
        };
        let failed = v_flex()
            .w_full()
            .gap_3()
            .items_start()
            .child(parts::trouble(heading, model::sentence(reason), cx))
            .child(button("Send again"));
        Some(failed.into_any_element())
    }

    pub(super) fn log(&self, run: &Run, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let log = match &self.data.log {
            Some((id, log)) if *id == run.id => log.clone(),
            _ => return muted("Reading…", cx).into_any_element(),
        };
        if log.is_empty() {
            return muted("It printed nothing.", cx).into_any_element();
        }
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
                            .role(gpui_kit::Role::Label)
                            .aria_label(log.clone())
                            .test_support()
                            .w_full()
                            .max_h(px(280.))
                            .overflow_y_scroll()
                            .track_scroll(&self.log_scroll)
                            .p_3()
                            .child(
                                parts::mono(log.clone(), cx)
                                    .text_size(px(12.))
                                    .line_height(px(18.)),
                            ),
                    )
                    .vertical_scrollbar(&self.log_scroll),
            )
            .child(
                h_flex()
                    .gap_1()
                    .text_size(px(13.))
                    .child(muted("The end of its output", cx))
                    .child(
                        Clipboard::new("copy-log")
                            .tooltip("Copy the log")
                            .value(log),
                    ),
            )
            .into_any_element()
    }

    fn files(&self, run: &Run, cx: &mut Context<Self>) -> Div {
        const SHOWN: usize = 12;
        let lines = run.files.iter().take(SHOWN).map(|file| {
            h_flex()
                .w_full()
                .gap_4()
                .child(
                    parts::mono(file.path.clone(), cx)
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                )
                .child(muted(model::bytes(file.bytes), cx).flex_none())
        });
        let lines: Vec<_> = lines.collect();
        let more = run.files.len().saturating_sub(SHOWN);
        let folder = run.folder.join("files");
        v_flex()
            .w_full()
            .gap_2()
            .children(lines)
            .when(more > 0, |this| {
                this.child(muted(
                    format!("and {}", model::count(more, "more file")),
                    cx,
                ))
            })
            .when(run.files_dropped > 0, |this| {
                let files = model::count(run.files_dropped, "file");
                this.child(muted(
                    format!("{files} not kept: too large, or no plain files."),
                    cx,
                ))
            })
            .when(!run.files.is_empty(), |this| {
                this.child(
                    h_flex().pt_1().child(
                        Button::new("open-files")
                            .outline()
                            .icon(Icon::new(Lucide::FolderOpen).size_4())
                            .label("Open folder")
                            .on_click(move |_, _, cx| cx.reveal_path(&folder)),
                    ),
                )
            })
    }

    fn run_facts(&self, run: &Run, cx: &mut Context<Self>) -> Div {
        let id = run.release.clone();
        let release = match self.data.release(&run.release) {
            Some(release) => h_flex()
                .child(
                    div()
                        .id("to-release")
                        .role(gpui_kit::Role::Link)
                        .test_support()
                        .truncate()
                        .cursor_pointer()
                        .text_color(cx.theme().link)
                        .hover(|s| s.underline())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.show_release(id.clone(), window, cx);
                        }))
                        .child(release.title.clone()),
                )
                .into_any_element(),
            None => h_flex()
                .gap_2()
                .child(parts::mono(run.release.release.to_string(), cx))
                .child(muted("removed", cx))
                .into_any_element(),
        };
        let folder = run.folder.clone();
        part(
            "Details",
            v_flex()
                .w_full()
                .gap_2()
                .child(fact("Release", release, cx))
                .child(fact("Action", run.action.clone(), cx))
                .child(fact("Started", model::date(run.started), cx))
                .children(run.from.clone().map(|from| fact("Sent by", from, cx)))
                .child(fact("Run", parts::mono(run.id.to_string(), cx), cx))
                .child(
                    h_flex().pt_1().child(
                        Button::new("open-run")
                            .outline()
                            .icon(Icon::new(Lucide::FolderOpen).size_4())
                            .label("Show in folder")
                            .on_click(move |_, _, cx| cx.reveal_path(&folder)),
                    ),
                ),
        )
    }
}
