//! Starts the application: one instance, menus, theme, links, the window.

use crate::{
    assets::Assets,
    instance::{self, Claim},
    link, mock, theme,
    view::{self, Launcher, Prepare},
};
use gpui_kit::{
    App, AppContext, Bounds, Entity, Menu, MenuItem, OsAction, TitlebarOptions, Window,
    WindowBounds, WindowOptions, actions,
    component::{GlobalState, Theme, input},
    px, size,
};
use std::{path::PathBuf, process::ExitCode, rc::Rc, time::Duration};

actions!(rampe_app, [Quit, About, CloseWindow]);

/// What reaches the window from outside.
#[derive(Debug)]
enum Event {
    Url(String),
    Focus,
}

pub fn run(args: Vec<String>) -> ExitCode {
    let url = args.into_iter().find(|a| a.starts_with("rampe:"));
    let dir = state_dir();
    let first = match instance::claim(&dir, url.as_deref().unwrap_or("focus")) {
        Ok(Claim::First(first)) => first,
        Ok(Claim::Handed) => {
            log("already running, handed over");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("rampe: {}: {error}", dir.display());
            return ExitCode::FAILURE;
        }
    };
    log("first instance");

    let (events, incoming) = async_channel::unbounded();
    if let Some(url) = url {
        let _ = events.try_send(Event::Url(url));
    }
    first.listen({
        let events = events.clone();
        move |line| {
            let _ = events.try_send(if line == "focus" {
                Event::Focus
            } else {
                Event::Url(line)
            });
        }
    });

    let app = gpui_kit::application().with_assets(Assets);
    // Registered before `run`: macOS delivers the link that launched the app right after start.
    app.on_open_urls(move |urls| {
        for url in urls {
            let _ = events.try_send(Event::Url(url));
        }
    });
    app.run(move |cx| {
        prepare(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let opening = gpui_kit::open_window(window_options(cx), cx, |window, cx| {
            sync_appearance(window, cx);
            window.observe_window_appearance(sync_appearance).detach();
            launcher(worker(), window, cx)
        });
        cx.activate(true);
        cx.spawn(async move |cx| {
            let (window, launcher) = match opening.await {
                Ok(opened) => opened,
                Err(error) => {
                    log(&format!("no window: {error:#}"));
                    cx.update(|cx| cx.quit());
                    return;
                }
            };
            log("window open");
            while let Ok(event) = incoming.recv().await {
                log(&format!("event {event:?}"));
                let _ = window.update(cx, |_, window, cx| {
                    cx.activate(true);
                    window.activate_window();
                    if let Event::Url(url) = event
                        && let Some(link) = link::parse(&url)
                    {
                        launcher.update(cx, |view, cx| {
                            view.open(link, cx);
                            log(&format!("showing {:?}", view.selected_id()));
                        });
                    }
                });
            }
        })
        .detach();
    });
    ExitCode::SUCCESS
}

/// Everything a window needs before it opens. Shared with tests and screenshots.
pub fn prepare(cx: &mut App) {
    gpui_kit::init(cx);
    theme::install(cx);
    view::bind_keys(cx);
    cx.bind_keys([
        gpui_kit::KeyBinding::new(view::shortcut!("q"), Quit, None),
        gpui_kit::KeyBinding::new(view::shortcut!("w"), CloseWindow, None),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &CloseWindow, cx| {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    });
    cx.set_menus(menus());
    let owned = menus().into_iter().map(Menu::owned).collect();
    GlobalState::global_mut(cx).set_app_menus(owned);
}

fn menus() -> Vec<Menu> {
    vec![
        Menu::new("Rampe").items([
            MenuItem::action("About Rampe", About),
            MenuItem::separator(),
            MenuItem::action("Quit Rampe", Quit),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
            MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll),
            MenuItem::separator(),
            MenuItem::action("Find a Release", view::FindRelease),
        ]),
        Menu::new("Window").items([MenuItem::action("Close", CloseWindow)]),
    ]
}

pub fn launcher(prepare: Prepare, window: &mut Window, cx: &mut App) -> Entity<Launcher> {
    cx.new(|cx| Launcher::new(mock::releases(), prepare, window, cx))
}

fn sync_appearance(window: &mut Window, cx: &mut App) {
    match theme::forced() {
        Some(mode) => Theme::change(mode, None, cx),
        None => Theme::sync_system_appearance(Some(window), cx),
    }
}

fn window_options(cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1080.), px(720.)),
            cx,
        ))),
        window_min_size: Some(size(px(760.), px(480.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Rampe".into()),
            appears_transparent: true,
            traffic_light_position: Some(gpui_kit::point(px(16.), px(16.))),
        }),
        app_id: Some("dev.rampe.Rampe".into()),
        ..Default::default()
    }
}

/// Pretends to download on its own thread.
fn worker() -> Prepare {
    Rc::new(|_| {
        let (send, receive) = async_channel::bounded(4);
        std::thread::spawn(move || {
            for step in 0..=100u8 {
                if send.send_blocking(f32::from(step)).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
        });
        receive
    })
}

fn state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RAMPE_UI_DIR") {
        return dir.into();
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| ".".into()));
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Rampe")
    } else {
        std::env::var_os("XDG_STATE_HOME")
            .map_or_else(|| home.join(".local/state"), PathBuf::from)
            .join("rampe")
    }
}

fn log(line: &str) {
    use std::io::Write;
    eprintln!("rampe: {line}");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state_dir().join("ui.log"))
    {
        let _ = writeln!(file, "{} {line}", std::process::id());
    }
}
