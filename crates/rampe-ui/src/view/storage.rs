//! What is kept, how large it is and why, for every place that keeps something.

use gpui_kit::{
    AnyElement, Context, Div, FontWeight,
    assets::IconName as Lucide,
    component::{
        ActiveTheme, Disableable, Icon, IconName, Sizable, button::Button, h_flex, v_flex,
    },
    div,
    prelude::*,
    px, relative,
};

use super::Launcher;
use super::parts::{self, muted};
use crate::model::{self, Intent, Item, Place};

const SIZE: f32 = 84.;
const BUTTONS: f32 = 164.;

impl Launcher {
    pub(super) fn storage_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let places = match &self.data.storage {
            None => {
                let line = muted("Large stores take a moment.", cx).into_any_element();
                return parts::empty(IconName::HardDrive, "Measuring", [line], cx);
            }
            Some(Err(reason)) => {
                let line = muted(reason.clone(), cx).into_any_element();
                let icon = IconName::TriangleAlert;
                return parts::empty(icon, "The storage can't be measured", [line], cx);
            }
            Some(Ok(places)) => places,
        };
        let places = places.iter().map(|place| self.place(place, cx));
        let places: Vec<_> = places.collect();
        parts::page("storage", parts::TABLE, v_flex().children(places))
    }

    fn place(&self, place: &Place, cx: &mut Context<Self>) -> Div {
        v_flex()
            .w_full()
            .gap_7()
            .child(
                v_flex()
                    .gap_1()
                    .child(muted(place.name.clone(), cx))
                    .child(parts::title(model::bytes(place.total)))
                    .child(
                        parts::mono(place.location.clone(), cx)
                            .text_color(cx.theme().muted_foreground),
                    ),
            )
            .child(self.shares(place, cx))
            .child(self.cleanup(place, cx))
            .when(!place.items.is_empty(), |this| {
                this.child(self.items(place, cx))
            })
            .when(place.expired > 0, |this| {
                let text = match place.expired {
                    1 => "1 more release has expired. Only its description is left.".to_owned(),
                    n => {
                        format!("{n} more releases have expired. Only their descriptions are left.")
                    }
                };
                this.child(muted(text, cx))
            })
    }

    /// What the space goes to, in shades of the one accent colour.
    fn shares(&self, place: &Place, cx: &mut Context<Self>) -> Div {
        let accent = cx.theme().primary;
        let parts: Vec<_> = place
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

    fn cleanup(&self, place: &Place, cx: &mut Context<Self>) -> Div {
        let text = place.cleanup.explain();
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
                                .id("cleanup")
                                .role(gpui_kit::Role::Status)
                                .aria_label(text.clone())
                                .child(text),
                        ),
                    )
                    .child(
                        Button::new("clean")
                            .outline()
                            .label("Clean now…")
                            .disabled(place.cleanup.is_empty())
                            .on_click(move |_, window, cx| {
                                let send = send.clone();
                                parts::confirm(
                                    "Clean up this computer?".into(),
                                    ask.clone(),
                                    "Clean up",
                                    move |_, _| send(Intent::Clean),
                                    window,
                                    cx,
                                );
                            }),
                    ),
            )
            .child(muted(model::policy(&place.policy), cx).text_size(px(13.)))
    }

    fn items(&self, place: &Place, cx: &mut Context<Self>) -> Div {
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
        let rows = place.items.iter().enumerate();
        let rows: Vec<_> = rows.map(|(at, item)| self.item(at, item, cx)).collect();
        v_flex().w_full().child(head).children(rows)
    }

    fn item(&self, at: usize, item: &Item, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (pin, remove, show) = (
            item.release.clone(),
            item.release.clone(),
            item.release.clone(),
        );
        let pinned = item.pinned;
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
                            .id(("item", at))
                            .truncate()
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme.primary))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.show_release(show.clone(), window, cx);
                            }))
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
                    .child(
                        Button::new(("pin", at))
                            .outline()
                            .small()
                            .icon(Icon::new(match pinned {
                                true => Lucide::PinOff,
                                false => Lucide::Pin,
                            }))
                            .label(if pinned { "Unpin" } else { "Pin" })
                            .on_click(cx.listener(move |this, _, _, _| {
                                this.ask(Intent::Pin(pin.clone(), !pinned));
                            })),
                    )
                    .child(
                        Button::new(("remove", at))
                            .outline()
                            .small()
                            .label("Remove…")
                            .disabled(pinned || item.in_use)
                            .when(pinned, |this| this.tooltip("Unpin it first"))
                            .when(item.in_use, |this| this.tooltip("It is in use"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.remove(remove.clone(), window, cx);
                            })),
                    ),
            )
    }
}
