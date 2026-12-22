//! The window without a display: real components, clicks, keys, and their results.

use gpui_kit::{
    AppContext, Entity, TestAppContext, WindowHandle,
    base::Root,
    component::{ActiveTheme, Theme, ThemeMode},
    px, size,
    test::{TestQueryExt, TestWindowExt},
};
use rampe_ui::{app, link::Link, mock, view::Launcher};
use std::{cell::RefCell, rc::Rc};

type Progress = Rc<RefCell<Option<async_channel::Sender<f32>>>>;

fn open(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<Launcher>, Progress) {
    cx.update(app::prepare);
    let progress = Progress::default();
    let feed = progress.clone();
    let mut launcher = None;
    let window = cx.open_window(size(px(1080.), px(720.)), |window, cx| {
        let view = cx.new(|cx| {
            Launcher::new(
                mock::releases(),
                Rc::new(move |_| {
                    let (send, receive) = async_channel::unbounded();
                    *feed.borrow_mut() = Some(send);
                    receive
                }),
                window,
                cx,
            )
        });
        launcher = Some(view.clone());
        Root::new(view, window, cx)
    });
    (window, launcher.unwrap(), progress)
}

#[gpui_kit::test]
fn draws_only_the_visible_rows(cx: &mut TestAppContext) {
    let (window, _, _) = open(cx);
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        let rows = window.find_all_by_role(gpui_kit::Role::ListItem).len();
        assert!((8..30).contains(&rows), "{rows} rows for 200 releases");
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_click_and_the_arrow_keys_select(cx: &mut TestAppContext) {
    let (window, launcher, _) = open(cx);
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("release", 2usize), cx);
        assert_eq!(launcher.read(cx).selected_id(), Some("r-0198"));
        assert_eq!(
            window.find("title").label(),
            Some("Two players share one lantern")
        );
        window.press("down", cx);
        assert_eq!(launcher.read(cx).selected_id(), Some("r-0197"));
        window.press("up", cx);
        window.press("up", cx);
        assert_eq!(launcher.read(cx).selected_id(), Some("r-0199"));
    })
    .unwrap();
}

#[gpui_kit::test]
fn typing_filters_the_list(cx: &mut TestAppContext) {
    let (window, _, _) = open(cx);
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("search", cx);
        window.input("r-0042", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find_all_by_role(gpui_kit::Role::ListItem).len(), 1);
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_download_reports_progress_and_ends_ready(cx: &mut TestAppContext) {
    let (window, _, progress) = open(cx);
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("release", 1usize), cx);
        window.click("primary", cx);
        assert_eq!(window.find("primary").disabled(), Some(true));
    })
    .unwrap();
    let send = progress.borrow_mut().take().unwrap();
    send.try_send(40.).unwrap();
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find_by_label("Download").numeric_value(), Some(40.));
    })
    .unwrap();
    drop(send);
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("primary").label(), Some("Play"));
        window.click("primary", cx);
        assert!(
            window
                .find("message")
                .label()
                .unwrap()
                .starts_with("Started")
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_link_selects_and_never_starts(cx: &mut TestAppContext) {
    let (window, launcher, progress) = open(cx);
    cx.update_window(window.into(), |_, window, cx| {
        launcher.update(cx, |view, cx| view.open(Link::Release("r-0150".into()), cx));
        window.render_frame(cx);
        assert_eq!(launcher.read(cx).selected_id(), Some("r-0150"));
        assert!(
            window.try_find(("release", 50usize)).is_some(),
            "scrolled to"
        );

        launcher.update(cx, |view, cx| view.open(Link::Release("nope".into()), cx));
        window.render_frame(cx);
        assert_eq!(launcher.read(cx).selected_id(), Some("r-0150"));
        assert_eq!(
            window.find("message").label(),
            Some("There is no release nope here.")
        );
    })
    .unwrap();
    assert!(progress.borrow().is_none(), "nothing was prepared");
}

#[gpui_kit::test]
fn both_themes_are_ours(cx: &mut TestAppContext) {
    let _ = open(cx);
    cx.update(|cx| {
        let light = cx.theme().background;
        assert_eq!(cx.theme().theme_name().as_ref(), "Rampe Light");
        Theme::change(ThemeMode::Dark, None, cx);
        assert_eq!(cx.theme().theme_name().as_ref(), "Rampe Dark");
        assert!(cx.theme().background.l < 0.2 && light.l > 0.9);
    });
}
