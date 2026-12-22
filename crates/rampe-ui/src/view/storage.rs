//! What is kept, how large it is and why, for every place that keeps something.

use gpui_kit::{
    AnyElement, Context, Div, ElementId, FontWeight, SharedString,
    assets::IconName as Lucide,
    component::{ActiveTheme, Disableable, Icon, Sizable, button::Button, h_flex, v_flex},
    div,
    prelude::*,
    px, relative,
};
use jiff::Timestamp;

use super::Launcher;
use super::parts::{self, muted, named};
use crate::model::{self, Intent, Item, Kept, Place, Where};
use crate::settings;

const SIZE: f32 = 84.;
const BUTTONS: f32 = 164.;

fn numbered(place: &Place, what: &'static str, at: usize) -> ElementId {
    match &place.at {
        Where::Here => (what, at).into(),
        Where::Server(name) => SharedString::from(format!("{what}-{name}-{at}")).into(),
    }
}

impl Launcher {
    pub(super) fn storage_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let places = self.data.storage.iter().enumerate();
        let places = places.map(|(at, place)| {
            self.place(place, cx).when(at > 0, |this| {
                this.pt_8().border_t_1().border_color(cx.theme().border)
            })
        });
        let places: Vec<_> = places.collect();
        parts::page("storage", parts::TABLE, v_flex().children(places))
    }

    fn place(&self, place: &Place, cx: &mut Context<Self>) -> Div {
        let total = match &place.kept {
            Some(Ok(kept)) => model::bytes(kept.total),
            Some(Err(_)) => "Unknown".into(),
            None => "Measuring".into(),
        };
        let head = h_flex().w_full().items_start().child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(muted(
                    match &place.at {
                        Where::Here => place.name.clone(),
                        Where::Server(name) => format!("Build server {name}"),
                    },
                    cx,
                ))
                .child(parts::title(total))
                .child(
                    parts::mono(place.location.clone(), cx).text_color(cx.theme().muted_foreground),
                ),
        );
        let page = v_flex().w_full().gap_7().child(head);
        match &place.kept {
            None => page,
            Some(Err(reason)) => {
                page.child(parts::trouble("It can't be measured", reason.clone(), cx))
            }
            Some(Ok(kept)) => page
                .children(place.outdated.as_ref().map(|reason| {
                    let text = format!("{reason} What is below is from before that.");
                    parts::trouble("It can't be measured now", text, cx)
                }))
                .child(self.shares(kept, cx))
                .child(self.cleanup(place, kept, cx))
                .when(!kept.items.is_empty(), |this| {
                    this.child(self.items(place, kept, cx))
                })
                .when(kept.expired > 0, |this| {
                    this.child(muted(without_files(&place.at, kept.expired), cx))
                }),
        }
    }

    /// What the space goes to, in shades of the one accent colour.
    fn shares(&self, kept: &Kept, cx: &mut Context<Self>) -> Div {
        let accent = cx.theme().primary;
        let parts: Vec<_> = kept
            .parts
            .iter()
            .zip([1., 0.6, 0.35, 0.18])
            .filter(|((_, bytes), _)| *bytes > 0)
            .map(|((name, bytes), shade)| (*name, *bytes, accent.opacity(shade)))
            .collect();
        let sum = parts.iter().map(|(_, bytes, _)| bytes).sum::<u64>().max(1);
        let bar = parts.iter().map(|(_, bytes, color)| {
            div()
                .h_full()
                .min_w(px(3.))
                .w(relative(*bytes as f32 / sum as f32))
                .bg(*color)
        });
        let legend = parts.iter().map(|(name, bytes, color)| {
            h_flex()
                .gap_2()
                .child(div().size(px(9.)).rounded(px(3.)).bg(*color))
                .child(*name)
                .child(muted(model::bytes(*bytes), cx))
        });
        let (bar, legend): (Vec<_>, Vec<_>) = (bar.collect(), legend.collect());
        v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .h(px(10.))
                    .gap(px(2.))
                    .rounded_full()
                    .overflow_hidden()
                    .children(bar),
            )
            .child(h_flex().flex_wrap().gap_x_5().gap_y_1().children(legend))
    }

    fn cleanup(&self, place: &Place, kept: &Kept, cx: &mut Context<Self>) -> Div {
        let text = kept.cleanup.explain();
        let heading = match &place.at {
            Where::Here => "Clean up this computer?".to_owned(),
            Where::Server(name) => format!("Clean up {name}, for everybody?"),
        };
        let at = place.at.clone();
        let ask = text.clone();
        let send = self.send.clone();
        parts::panel(cx)
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .items_start()
                    .child(
                        div().flex_1().min_w_0().child(
                            div()
                                .id(named(&place.at, "cleanup"))
                                .role(gpui_kit::Role::Status)
                                .aria_label(text.clone())
                                .child(text),
                        ),
                    )
                    .child(
                        Button::new(named(&place.at, "clean"))
                            .outline()
                            .label("Clean now…")
                            .disabled(kept.cleanup.is_empty())
                            .on_click(move |_, window, cx| {
                                let (send, at) = (send.clone(), at.clone());
                                parts::confirm(
                                    heading.clone(),
                                    ask.clone(),
                                    "Clean up",
                                    move |_, _| send(Intent::Clean(at.clone())),
                                    window,
                                    cx,
                                );
                            }),
                    ),
            )
            .child(muted(policy(place, kept, self.now()), cx).text_size(px(13.)))
    }

    fn items(&self, place: &Place, kept: &Kept, cx: &mut Context<Self>) -> Div {
        let head = h_flex()
            .w_full()
            .gap_4()
            .pb_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_size(px(12.))
            .text_color(cx.theme().muted_foreground)
            .child(div().flex_1().child("Release"))
            .child(div().w(px(SIZE)).flex_none().text_right().child("Size"))
            .child(div().w(px(BUTTONS)).flex_none());
        let rows = kept.items.iter().enumerate();
        let rows = rows.map(|(at, item)| self.item(place, at, item, cx));
        let rows: Vec<_> = rows.collect();
        v_flex().w_full().child(head).children(rows)
    }

    fn item(&self, place: &Place, at: usize, item: &Item, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (pin, remove, show) = (
            item.release.clone(),
            item.release.clone(),
            item.release.clone(),
        );
        let pinned = item.pinned;
        let (pin_at, remove_at) = (place.at.clone(), place.at.clone());
        let known = self.data.release(&item.release).is_some();
        let about = match item.refused {
            // Its title can't be believed, so it needs its id to be told from others.
            true => format!("{} · {} · {}", item.app, item.release.release, item.why),
            false => format!("{} · {}", item.app, item.why),
        };
        h_flex()
            .w_full()
            .gap_4()
            .py_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id(numbered(place, "item", at))
                            .truncate()
                            .when(known, |this| {
                                this.cursor_pointer()
                                    .hover(|s| s.text_color(theme.primary))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.show_release(show.clone(), window, cx);
                                    }))
                            })
                            .child(item.title.clone()),
                    )
                    .child(
                        muted(about, cx)
                            .text_size(px(12.5))
                            .when(!item.keep, |this| {
                                this.text_color(theme.warning)
                                    .font_weight(FontWeight::MEDIUM)
                            })
                            .truncate(),
                    ),
            )
            .child(
                div()
                    .w(px(SIZE))
                    .flex_none()
                    .text_right()
                    .child(model::bytes(item.bytes)),
            )
            .child(
                h_flex()
                    .w(px(BUTTONS))
                    .flex_none()
                    .gap_2()
                    .justify_end()
                    .when(!item.changeable, |this| this.invisible())
                    .child(
                        Button::new(numbered(place, "pin", at))
                            .outline()
                            .small()
                            .icon(Icon::new(match pinned {
                                true => Lucide::PinOff,
                                false => Lucide::Pin,
                            }))
                            .label(if pinned { "Unpin" } else { "Pin" })
                            .on_click(cx.listener(move |this, _, _, _| {
                                this.ask(Intent::Pin(pin_at.clone(), pin.clone(), !pinned));
                            })),
                    )
                    .child(
                        Button::new(numbered(place, "remove", at))
                            .outline()
                            .small()
                            .label("Remove…")
                            .disabled(pinned || item.in_use)
                            .when(pinned, |this| this.tooltip("Unpin it first"))
                            .when(item.in_use, |this| this.tooltip("It is in use"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.remove(remove_at.clone(), remove.clone(), window, cx);
                            })),
                    ),
            )
    }
}

/// The policy, when it is applied, and when it last was.
fn policy(place: &Place, kept: &Kept, now: Timestamp) -> String {
    let when = match kept.settings.automatic {
        true => "Cleanup runs by itself.",
        false => "Cleanup runs only when you ask for it.",
    };
    let mut text = format!("{} {when}", settings::policy(&kept.settings));
    if let Some(last) = &kept.last_cleanup {
        let ago = model::ago(last.at, now);
        let itself = if last.automatic { " by itself" } else { "" };
        text += &match last.freed {
            0 => format!(" It last ran{itself} {ago} and had nothing to remove."),
            freed => format!(
                " It last ran{itself} {ago} and freed {}.",
                model::bytes(freed)
            ),
        };
    }
    if let Some(problem) = &place.problem
        && kept.settings.automatic
    {
        text += &format!(" The last attempt didn't work and is made again later. {problem}");
    }
    text
}

fn without_files(at: &Where, releases: usize) -> String {
    match (at, releases) {
        (Where::Here, 1) => "1 more release has no files here, only its description.".into(),
        (Where::Here, n) => {
            format!("{n} more releases have no files here, only their descriptions.")
        }
        (Where::Server(_), 1) => "1 more release has expired. Only its description is left.".into(),
        (Where::Server(_), n) => {
            format!("{n} more releases have expired. Only their descriptions are left.")
        }
    }
}
