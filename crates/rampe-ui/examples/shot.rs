//! Renders the window offscreen: `shot <directory>`. No display server, only Vulkan or Metal.

use gpui_kit::{
    AppContext, HeadlessAppContext,
    base::Root,
    component::{Theme, ThemeMode},
    platform, px, size,
    test::TestWindowExt,
};
use rampe_ui::{app, assets::Assets, mock, view::Launcher};
use std::{path::PathBuf, rc::Rc, sync::Arc};

/// A name, and the steps that lead to it.
type Scene = (&'static str, fn(&mut gpui_kit::Window, &mut gpui_kit::App));

const SCENES: [Scene; 4] = [
    ("ready", |_, _| {}),
    ("downloading", |window, cx| {
        window.click(("release", 1usize), cx);
        window.click("primary", cx);
    }),
    ("refused", |window, cx| {
        window.click(("release", 5usize), cx);
    }),
    ("search", |window, cx| {
        window.click("search", cx);
        window.input("water", cx);
    }),
];

fn main() {
    let out = PathBuf::from(std::env::args().nth(1).expect("usage: shot <directory>"));
    std::fs::create_dir_all(&out).expect("create the output directory");
    for (name, steps) in SCENES {
        for (mode, suffix) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
            let path = out.join(format!("{name}-{suffix}.png"));
            render(steps, mode).save(&path).expect("write the PNG");
            println!("{}", path.display());
        }
    }
}

fn render(
    steps: fn(&mut gpui_kit::Window, &mut gpui_kit::App),
    mode: ThemeMode,
) -> image::RgbaImage {
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(Assets),
        platform::current_headless_renderer,
    );
    cx.update(|cx| {
        app::prepare(cx);
        Theme::change(mode, None, cx);
    });
    let window = cx
        .open_window(size(px(1080.), px(720.)), |window, cx| {
            let view = cx.new(|cx| {
                let mut view = Launcher::new(
                    mock::releases(),
                    Rc::new(|_| {
                        let (send, receive) = async_channel::unbounded();
                        send.try_send(62.).unwrap();
                        // Keeps the download open for the picture.
                        std::mem::forget(send);
                        receive
                    }),
                    window,
                    cx,
                );
                view.hide_menu_bar();
                view
            });
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("open the offscreen window")
        .into();
    cx.simulate_window_scale_factor_change(window, 2.);
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        steps(window, cx);
    })
    .expect("run the scene");
    // Animations run on the test clock. Give each one a frame to start and one to end.
    for _ in 0..4 {
        cx.advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .expect("draw a frame");
    }
    cx.capture_screenshot(window)
        .expect("a Vulkan or Metal renderer")
}
