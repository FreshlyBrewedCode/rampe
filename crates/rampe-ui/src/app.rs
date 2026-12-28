//! Starts the application: one instance, menus, theme, links, the window.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

use async_channel::Receiver;
use gpui_kit::{
    AnyWindowHandle, App, AsyncApp, Bounds, Entity, KeyBinding, Menu, MenuItem, OsAction,
    TitlebarOptions, Window, WindowBounds, WindowOptions, actions,
    component::{Theme, TitleBar, input},
    prelude::*,
    px, size,
};
use rampe_core::link::Link;
use rampe_core::store::Store;

use crate::assets::Assets;
use crate::engine::{self, Engine};
use crate::instance::{self, Claim, Closed};
use crate::view::{self, CloseWindow, Launcher, shortcut};
use crate::{model, theme};

actions!(rampe_app, [Quit]);

/// What reaches the window from outside.
#[derive(Debug)]
enum Outside {
    Link(String),
    Focus,
    Quit,
}

const FOCUS: &str = "focus";
const QUIT: &str = "quit";

/// Asks the window that is open on the store in `root` to close, as its own menu does, and waits
/// for that. It asks the person first if something is running.
pub fn quit(root: &Path, patience: Duration) -> std::io::Result<Closed> {
    instance::close(&state_dir(root), QUIT, patience)
}

/// Opens the window on the store in `root`, or brings the one that is open to the front. A `link`
/// says what to show, `version` who is running.
pub fn run(root: PathBuf, link: Option<String>, version: String) -> ExitCode {
    let log = Log(state_dir(&root).join("ui.log"));
    let first = match instance::claim(&state_dir(&root), link.as_deref().unwrap_or(FOCUS)) {
        Ok(Claim::First(first)) => first,
        Ok(Claim::Handed) => {
            log.line("already running, handed over");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("error: {}: {error}", state_dir(&root).display());
            return ExitCode::FAILURE;
        }
    };
    log.start(&version);

    let (outside, incoming) = async_channel::unbounded();
    if let Some(link) = link {
        let _ = outside.try_send(Outside::Link(link));
    }
    first.listen({
        let outside = outside.clone();
        move |line| {
            let _ = outside.try_send(match line.as_str() {
                FOCUS => Outside::Focus,
                QUIT => Outside::Quit,
                _ => Outside::Link(line),
            });
        }
    });

    let app = gpui_kit::application().with_assets(Assets);
    // Registered before `run`: macOS delivers the link that launched the app right after start.
    app.on_open_urls(move |urls| {
        for url in urls {
            let _ = outside.try_send(Outside::Link(url));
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
        let (engine, events) = Engine::start(root);
        let opening = gpui_kit::open_window(window_options(cx), cx, {
            let engine = engine.clone();
            move |window, cx| {
                sync_appearance(window, cx);
                window.observe_window_appearance(sync_appearance).detach();
                let send = Rc::new(move |intent| engine.send(intent));
                cx.new(|cx| {
                    let mut launcher = Launcher::new(send, window, cx);
                    launcher.set_version(version);
                    launcher
                })
            }
        });
        cx.activate(true);
        cx.spawn(async move |cx| {
            let (window, launcher) = match opening.await {
                Ok((window, launcher)) => (window, launcher),
                Err(error) => {
                    log.line(&format!("no window: {error:#}"));
                    cx.update(|cx| cx.quit());
                    return;
                }
            };
            log.line("window open");
            let _ = window.update(cx, |_, window, cx| {
                ask_before_closing(window, &engine, &launcher, cx);
            });
            cx.spawn({
                let launcher = launcher.clone();
                async move |cx| follow_engine(events, window, launcher, cx).await
            })
            .detach();
            follow_outside(incoming, window, launcher, &log, cx).await;
        })
        .detach();
    });
    ExitCode::SUCCESS
}

async fn follow_engine(
    events: Receiver<engine::Event>,
    window: AnyWindowHandle,
    launcher: Entity<Launcher>,
    cx: &mut AsyncApp,
) {
    while let Ok(event) = events.recv().await {
        let mut event = Some(event);
        let shown = window.update(cx, |_, window, cx| {
            launcher.update(cx, |view, cx| {
                // Only the last of several pictures of the store is worth drawing.
                let mut last = None;
                while let Some(event) = event.take().or_else(|| events.try_recv().ok()) {
                    match event {
                        engine::Event::Changed(snapshot) => last = Some(snapshot),
                        engine::Event::Notice(notice) => view.tell(notice, window, cx),
                        engine::Event::Leaving(leaving) => {
                            view.ask_to_remove(leaving, window, cx);
                        }
                    }
                }
                if let Some(snapshot) = last {
                    view.show(*snapshot, window, cx);
                }
            });
        });
        if shown.is_err() {
            return;
        }
    }
}

async fn follow_outside(
    incoming: Receiver<Outside>,
    window: AnyWindowHandle,
    launcher: Entity<Launcher>,
    log: &Log,
    cx: &mut AsyncApp,
) {
    while let Ok(event) = incoming.recv().await {
        log.line(&format!("{event:?}"));
        let shown = window.update(cx, |_, window, cx| {
            cx.activate(true);
            window.activate_window();
            let url = match event {
                Outside::Link(url) => url,
                Outside::Focus => return,
                Outside::Quit => return window.dispatch_action(Box::new(Quit), cx),
            };
            launcher.update(cx, |view, cx| match url.parse::<Link>() {
                Ok(link) => view.open(link, window, cx),
                Err(e) => {
                    let text = model::sentence(&e.message);
                    view.tell(model::Notice { text, bad: true }, window, cx);
                }
            });
        });
        if shown.is_err() {
            return;
        }
    }
}

/// Closing the window ends Rampe, and an app that Rampe started would lose its log then. So that
/// is asked first. Notes that were typed are saved and sent, and so are the last reports. The
/// result says whether the window may close now. If not, it closes later by itself, unless
/// somebody wants to stay.
pub fn closer(
    engine: Engine,
    launcher: Entity<Launcher>,
) -> impl Fn(&mut Window, &mut App) -> bool + 'static {
    let save = {
        let (engine, launcher) = (engine.clone(), launcher.clone());
        move |cx: &mut App| {
            for intent in launcher.read(cx).unsaved() {
                match intent {
                    // A build server can take a while to answer, so this one is waited for below.
                    model::Intent::ChangePolicy(model::Where::Server(_), _) => engine.send(intent),
                    intent => engine.perform(intent),
                }
            }
        }
    };
    move |window, cx| {
        save(cx);
        if launcher.read(cx).is_closing() {
            return false;
        }
        let finish = {
            let (engine, launcher, save) = (engine.clone(), launcher.clone(), save.clone());
            move |cx: &mut App| {
                launcher.update(cx, |view, _| view.close_soon());
                let (stopping, sending) = (engine.clone(), engine.clone());
                let save = save.clone();
                cx.spawn(async move |cx| {
                    let background = cx.background_executor().clone();
                    background.spawn(async move { stopping.stop_all() }).await;
                    // The window is still there, and so is whoever types in it.
                    cx.update(|cx| save(cx));
                    background.spawn(async move { sending.finish() }).await;
                    cx.update(|cx| {
                        save(cx);
                        cx.quit();
                    });
                })
                .detach();
            }
        };
        if !launcher.read(cx).running_here().is_empty() {
            launcher.update(cx, |view, cx| view.ask_to_quit(window, cx, finish));
            return false;
        }
        if engine.is_sending() {
            let text = "Sending what was last done here, then Rampe closes.".into();
            launcher.update(cx, |view, cx| {
                view.tell(model::Notice { text, bad: false }, window, cx);
            });
            finish(cx);
            return false;
        }
        // One may be about to start.
        engine.stop_all();
        true
    }
}

fn ask_before_closing(
    window: &mut Window,
    engine: &Engine,
    launcher: &Entity<Launcher>,
    cx: &mut App,
) {
    let handle = window.window_handle();
    let may_close = Rc::new(closer(engine.clone(), launcher.clone()));
    window.on_window_should_close(cx, {
        let may_close = may_close.clone();
        move |window, cx| may_close(window, cx)
    });
    let ask = move |cx: &mut App| {
        let may_close = may_close.clone();
        // The window is busy while it handles the key or click that led here.
        cx.defer(move |cx| {
            let close = handle.update(cx, |_, window, cx| may_close(window, cx));
            if close.unwrap_or(true) {
                cx.quit();
            }
        });
    };
    cx.on_action({
        let ask = ask.clone();
        move |_: &Quit, cx| ask(cx)
    });
    cx.on_action(move |_: &CloseWindow, cx| ask(cx));
}

/// Everything a window needs before it opens. Shared with tests and pictures.
pub fn prepare(cx: &mut App) {
    gpui_kit::init(cx);
    theme::install(cx);
    view::bind_keys(cx);
    cx.bind_keys([
        KeyBinding::new(shortcut!("q"), Quit, None),
        KeyBinding::new(shortcut!("w"), CloseWindow, None),
    ]);
    cx.set_menus(menus());
}

fn menus() -> Vec<Menu> {
    vec![
        Menu::new("Rampe").items([
            MenuItem::action("Settings…", view::ShowSettings),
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
            MenuItem::action("Find", view::FindRelease),
            MenuItem::action("Save Note", view::SaveNote),
        ]),
        Menu::new("View").items([
            MenuItem::action("Releases", view::ShowReleases),
            MenuItem::action("Projects", view::ShowProjects),
            MenuItem::action("Runs", view::ShowRuns),
            MenuItem::action("Storage", view::ShowStorage),
            MenuItem::action("Settings", view::ShowSettings),
        ]),
        Menu::new("Window").items([MenuItem::action("Close", CloseWindow)]),
    ]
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
            size(px(1080.), px(740.)),
            cx,
        ))),
        window_min_size: Some(size(px(860.), px(520.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Rampe".into()),
            appears_transparent: true,
            traffic_light_position: Some(gpui_kit::point(px(18.), px(18.))),
        }),
        app_id: Some("dev.rampe.Rampe".into()),
        ..TitleBar::window_options()
    }
}

/// Where the lock, the socket and the log of the window are. Never inside a store, which holds
/// nothing but what core puts there. Another store is another window.
fn state_dir(root: &Path) -> PathBuf {
    let base = std::env::var_os("RAMPE_UI_DIR").map_or_else(
        || {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| ".".into()));
            match cfg!(target_os = "macos") {
                true => home.join("Library/Application Support/dev.rampe.Rampe"),
                false => std::env::var_os("XDG_STATE_HOME")
                    .map_or_else(|| home.join(".local/state"), PathBuf::from)
                    .join("rampe"),
            }
        },
        PathBuf::from,
    );
    state_dir_in(base, Store::default_root().ok().as_deref(), root)
}

fn state_dir_in(base: PathBuf, default: Option<&Path>, root: &Path) -> PathBuf {
    let root = without_links(root);
    if default.is_some_and(|default| without_links(default) == root) {
        return base;
    }
    let mut hash = DefaultHasher::new();
    root.hash(&mut hash);
    base.join(format!("{:016x}", hash.finish()))
}

/// The path without symbolic links, also of what doesn't exist yet: a store has the same one
/// before and after it is made. Whoever takes it from a run sees it like this too.
fn without_links(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    for there in path.ancestors() {
        let (Ok(mut real), Ok(rest)) = (there.canonicalize(), path.strip_prefix(there)) else {
            continue;
        };
        // These will be plain directories, so `..` is simply the one before.
        for part in rest.components() {
            match part {
                Component::ParentDir => drop(real.pop()),
                part => real.push(part),
            }
        }
        return real;
    }
    path
}

/// A few lines about starts and links, for when somebody asks why nothing happened.
struct Log(PathBuf);

impl Log {
    fn start(&self, version: &str) {
        let _ = std::fs::write(&self.0, "");
        self.line(&format!("first instance, {version}"));
    }

    fn line(&self, line: &str) {
        use std::io::Write;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0);
        if let Ok(mut file) = file {
            let _ = writeln!(file, "{} {line}", std::process::id());
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_store_has_one_window_whatever_its_path_looks_like() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        let (real, link) = (top.join("real"), top.join("link"));
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let base = top.join("windows");
        let of = |root: &Path| state_dir_in(base.clone(), Some(&link.join("default")), root);

        // A plain path, before and after the store is made.
        let plain = of(&real.join("new"));
        assert_eq!(plain.parent(), Some(&*base));
        // Behind a link, also below directories that don't exist.
        assert_eq!(of(&link.join("new")), plain);
        assert_eq!(of(&link.join("other/../new")), plain);
        let deep = of(&link.join("a/b"));
        assert_ne!(deep, plain);
        std::fs::create_dir_all(real.join("a/b")).unwrap();
        std::fs::create_dir(real.join("new")).unwrap();
        for path in [link.join("new"), real.join("new"), link.join("a/../new")] {
            assert_eq!(of(&path), plain, "{}", path.display());
        }
        assert_eq!(of(&link.join("a/b")), deep);
        // The link is the store itself.
        assert_eq!(of(&link), of(&real));

        assert_eq!(of(&real.join("default")), base);
        std::fs::create_dir(real.join("default")).unwrap();
        assert_eq!(of(&real.join("default")), base);
    }
}
