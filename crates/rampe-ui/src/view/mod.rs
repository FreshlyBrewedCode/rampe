//! Draws a [`Snapshot`] and sends [`Intent`]s. Holds only what belongs to looking: which page,
//! what is selected, what is being typed.

mod parts;
mod projects;
mod releases;
mod runs;
mod settings;
mod storage;

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, KeyBinding,
    MouseDownEvent, Role, ScrollEvent, ScrollHandle, ScrollStrategy, SharedString, Subscription,
    Task, TestSupportExt, UniformListScrollHandle, Window, actions,
    assets::IconName as Lucide,
    canvas,
    component::{
        ActiveTheme, IconName, Sizable, TitleBar, VirtualListScrollHandle, WindowExt,
        button::{Button, ButtonVariants},
        h_flex,
        input::{InputEvent, InputState, TextareaState},
        notification::Notification,
        tab::{Tab, TabBar},
        v_flex,
    },
    div,
    prelude::*,
    px,
};
use jiff::Timestamp;
use rampe_core::link::Link;
use rampe_core::linked::Linked;
use rampe_core::model::Id;
use rampe_core::repositories::LinkedRepository;
use rampe_core::run::MadeHere;
use rampe_core::store::ReleaseRef;

use crate::model::{self, Intent, Library, Mood, Notice, Release, Run, Snapshot, Where};
use crate::repository::Standing;
use parts::Offer;
use projects::Board;
pub use projects::Pick;
use releases::Row;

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

actions!(
    rampe,
    [
        Next,
        Previous,
        FindRelease,
        ShowReleases,
        ShowProjects,
        ShowRuns,
        ShowStorage,
        ShowSettings,
        SaveNote,
        CloseWindow
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("down", Next, Some("Rows")),
        KeyBinding::new("up", Previous, Some("Rows")),
        KeyBinding::new(shortcut!("f"), FindRelease, None),
        KeyBinding::new(shortcut!("1"), ShowReleases, None),
        KeyBinding::new(shortcut!("2"), ShowProjects, None),
        KeyBinding::new(shortcut!("3"), ShowRuns, None),
        KeyBinding::new(shortcut!("4"), ShowStorage, None),
        KeyBinding::new(shortcut!("5"), ShowSettings, None),
        KeyBinding::new(shortcut!(","), ShowSettings, None),
        KeyBinding::new(shortcut!("s"), SaveNote, None),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Releases,
    Projects,
    Runs,
    Storage,
    Settings,
}

const SECTIONS: [(Section, &str); 5] = [
    (Section::Releases, "Releases"),
    (Section::Projects, "Projects"),
    (Section::Runs, "Runs"),
    (Section::Storage, "Storage"),
    (Section::Settings, "Settings"),
];

const SIDEBAR: gpui_kit::Pixels = px(292.);

/// A note that nobody goes on typing for this long is saved by itself, because somebody may be
/// waiting for it.
const NOTE_REST: Duration = Duration::from_secs(60);

/// Somebody who did something in the window this short a time ago is still at it.
const AT_IT: Duration = Duration::from_secs(5);

/// Something that ends when this window closes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Own {
    pub title: String,
    pub is_build: bool,
}

/// Whether a source has answered since this window was opened. The order is that of what counts
/// if there are several: one that hasn't yet can still have what somebody looks for.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Answers {
    NotYet,
    No,
    Yes,
}

/// Where intents go. The app passes the engine, tests pass a list.
pub type Send = Rc<dyn Fn(Intent)>;

pub struct Launcher {
    data: Snapshot,
    send: Send,
    clock: Rc<dyn Fn() -> Timestamp>,
    /// Which Rampe this is. Empty if nobody said.
    version: SharedString,
    section: Section,
    release: Option<ReleaseRef>,
    run: Option<Id>,
    /// The variant that was picked in a release for an action and those that share its choice.
    variants: BTreeMap<(ReleaseRef, Id), Id>,
    /// Apps whose releases are folded away.
    folded: BTreeSet<(Id, Id)>,
    rows: Vec<Row>,
    /// Releases that nobody has opened here yet.
    unopened: BTreeSet<ReleaseRef>,
    /// A link that came before the releases were read, or before its build server answered.
    link: Option<Link>,
    search: Entity<InputState>,
    note: Entity<TextareaState>,
    /// The run whose note is in the editor, and that note as it is in the store.
    note_of: Option<(Id, String)>,
    /// What was typed and isn't in the store.
    drafts: BTreeMap<Id, String>,
    /// The question whether to stop what runs is open, or was answered with yes.
    quitting: bool,
    /// Saves the drafts when nobody types any more.
    save_later: Task<()>,
    /// Runs that ended and whose note was asked for, or left for later.
    asked: BTreeSet<Id>,
    /// The ones that were left for later.
    later: BTreeSet<Id>,
    /// Stays on the page of its release while somebody writes its note, also if another run of the
    /// same release starts.
    writing: Option<Id>,
    /// The last key, click or scrolling.
    touched: Option<Instant>,
    form: settings::Form,
    board: Board,
    closing: bool,
    /// The window itself, for shortcuts on a page that nothing has the keyboard of.
    focus: FocusHandle,
    rows_focus: FocusHandle,
    releases_scroll: VirtualListScrollHandle,
    runs_scroll: UniformListScrollHandle,
    log_scroll: ScrollHandle,
    /// The run whose log the engine was asked for last.
    log_of: Option<Id>,
    _tick: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Launcher {
    pub fn new(send: Send, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a release"));
        let note = cx.new(|cx| TextareaState::new(window, cx).placeholder("What did you notice?"));
        let this = cx.weak_entity();
        let subscriptions = vec![
            cx.intercept_keystrokes(move |_, _, cx| {
                let _ = this.update(cx, |this, cx| this.touch(cx));
            }),
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.arrange(cx);
                    cx.notify();
                }
            }),
            cx.subscribe(&note, |this, note, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.keep_draft(note.read(cx).value().to_string(), cx);
                    cx.notify();
                }
            }),
        ];
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            focus,
            data: Snapshot::default(),
            send,
            clock: Rc::new(Timestamp::now),
            version: SharedString::default(),
            section: Section::Releases,
            release: None,
            run: None,
            variants: BTreeMap::new(),
            folded: BTreeSet::new(),
            rows: Vec::new(),
            unopened: BTreeSet::new(),
            link: None,
            search,
            note,
            note_of: None,
            drafts: BTreeMap::new(),
            quitting: false,
            save_later: Task::ready(()),
            asked: BTreeSet::new(),
            later: BTreeSet::new(),
            writing: None,
            touched: None,
            form: settings::Form::new(window, cx),
            board: Board::new(window, cx),
            closing: false,
            rows_focus: cx.focus_handle(),
            releases_scroll: VirtualListScrollHandle::new(),
            runs_scroll: UniformListScrollHandle::new(),
            log_scroll: ScrollHandle::new(),
            log_of: None,
            _tick: Self::tick(cx),
            _subscriptions: subscriptions,
        }
    }

    /// Ages and running times go on without anything else happening.
    fn tick(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            for second in 1u64.. {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    let running = this.data.all_runs().iter().any(Run::is_running);
                    if running || second.is_multiple_of(30) {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
    }

    // What comes from outside

    /// Shows new data. What is selected and typed stays, unless a run from this window has just
    /// ended and nobody is doing anything else: that comes to the front with its note.
    pub fn show(&mut self, data: Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        let log_changed = self.data.log != data.log;
        let run = |data: &Snapshot| data.log.as_ref().map(|(run, _)| run.clone());
        // Whoever has scrolled up in a log that grows is reading there.
        let follows = run(&self.data) != run(&data) || self.is_log_at_end();
        let note = self.note_of.as_ref().map(|(run, _)| run.clone());
        self.writing = note.filter(|_| self.is_note_focused(window, cx));
        self.compare_projects(&data, window, cx);
        self.data = data;
        self.follow_rename();
        self.arrange(cx);
        self.arrange_projects(cx);
        if let Some(link) = self.link.take() {
            self.open(link, window, cx);
        }
        if log_changed && follows {
            self.log_scroll.scroll_to_bottom();
        }
        cx.notify();
        self.sync_projects(window, cx);
        if !self.is_readable() {
            // It says so, and what was selected and is being typed is still there afterwards.
            return;
        }
        let known = |run: &Id| self.data.run(run).is_some();
        if !self.run.as_ref().is_some_and(known) {
            self.run = self.data.all_runs().first().map(|r| r.id.clone());
        }
        self.follow_log();
        self.sync_note(window, cx);
        self.sync_settings(window, cx);
        self.tell_failed(window, cx);
        let runs = self.data.all_runs().iter();
        let ended = runs.filter(|r| r.here && !r.is_running() && !self.asked.contains(&r.id));
        let ended: Vec<Run> = ended.cloned().collect();
        // The newest one is first, and gets the keyboard if any does.
        for run in ended {
            self.asked.insert(run.id.clone());
            match run.is_build() {
                true => self.tell_built(&run, window, cx),
                false => self.ask_for_note(run.id, window, cx),
            }
        }
    }

    /// A build can take long, so whoever is somewhere else by then hears what came of it. There is
    /// nothing to write about it, so it doesn't come to the front.
    fn tell_built(&mut self, run: &Run, window: &mut Window, cx: &mut Context<Self>) {
        let on_screen = match self.section {
            Section::Releases => self.release.as_ref() == Some(&run.release),
            Section::Runs => self.run.as_ref() == Some(&run.id),
            Section::Projects | Section::Storage | Section::Settings => false,
        };
        let title = &run.title;
        let (text, bad) = match run.mood() {
            Mood::Good => (format!("“{title}” is built."), false),
            Mood::Bad => (format!("Building “{title}” failed."), true),
            Mood::Busy | Mood::Quiet => return,
        };
        if !on_screen && !self.closing {
            self.tell(Notice { text, bad }, window, cx);
        }
    }

    /// How far the log has been scrolled, for tests.
    pub fn log_offset(&self) -> gpui_kit::Pixels {
        self.log_scroll.offset().y
    }

    fn is_log_at_end(&self) -> bool {
        let (scrolled, longest) = (self.log_scroll.offset().y, self.log_scroll.max_offset().y);
        scrolled + longest <= px(8.)
    }

    /// Whether the store could be read, so that something that is missing is really gone.
    fn is_readable(&self) -> bool {
        matches!(self.data.library, Library::Open(_)) && self.data.runs.is_ok()
    }

    pub fn tell(&mut self, notice: Notice, window: &mut Window, cx: &mut Context<Self>) {
        let text = notice.text;
        window.push_notification(
            match notice.bad {
                true => Notification::error(text).autohide(false),
                false => Notification::success(text),
            },
            cx,
        );
    }

    /// Follows a link. It selects or asks, and never starts or adds anything by itself.
    pub fn open(&mut self, link: Link, window: &mut Window, cx: &mut Context<Self>) {
        // What an earlier link or click ran into has nothing to do with this one.
        window.clear_notifications(cx);
        if matches!(self.data.library, Library::Opening) {
            self.link = Some(link);
            return;
        }
        let (key, app, release) = match link {
            Link::Source { url, key, name } => {
                let linked = Linked::new(name, url, vec![key]);
                return self.offer_server(linked, window, cx);
            }
            Link::Repository {
                repository,
                key,
                name,
            } => {
                let linked = LinkedRepository::new(name, repository, vec![key]);
                return self.offer_repository(linked, window, cx);
            }
            Link::Release { key, app, release } => (key, app, release),
        };
        // Several sources can have the same key: a computer can serve its releases and put them on
        // GitHub too.
        let sources = self.sources_with(&key);
        let releases = self.data.releases().iter();
        let releases = releases.filter(|r| r.id.app == app && r.id.release == release);
        let found: Vec<_> = releases
            .filter(|r| match &r.details {
                Some(details) => details.key == key,
                // Of a refused release only the source is known.
                None => sources.iter().any(|(name, _)| Some(*name) == r.server()),
            })
            .collect();
        // What was published here, and then the first source that has it.
        let place = |r: &&&Release| {
            sources
                .iter()
                .position(|(name, _)| Some(*name) == r.server())
        };
        if let Some(id) = found.iter().min_by_key(place).map(|r| r.id.clone()) {
            return self.show_release(id, window, cx);
        }
        let names: Vec<_> = sources.iter().map(|(name, _)| name.as_str()).collect();
        let names = names.join(" and ");
        let text = match sources.iter().map(|(_, answers)| *answers).min() {
            // It may be newer than what is here.
            Some(Answers::NotYet) => {
                self.link = Some(Link::Release { key, app, release });
                return;
            }
            Some(Answers::No) => {
                format!("The release {release} isn't here, and {names} can't be reached.")
            }
            Some(Answers::Yes) if sources.len() > 1 => {
                format!("{names} don't have the release {release}.")
            }
            Some(Answers::Yes) => format!("{names} doesn't have the release {release}."),
            None => format!(
                "The release {release} isn't here. If it is from another computer or a repository, open the invite link of that first."
            ),
        };
        self.tell(Notice { text, bad: true }, window, cx);
    }

    /// The build servers and then the repositories with this key.
    fn sources_with(&self, key: &str) -> Vec<(&Id, Answers)> {
        let servers = self.data.servers.iter();
        let servers = servers.filter(|server| server.keys.iter().any(|k| k == key));
        let servers = servers.map(|server| {
            let answers = match &server.answer {
                None => Answers::NotYet,
                Some(Err(_)) => Answers::No,
                Some(Ok(())) => Answers::Yes,
            };
            (&server.name, answers)
        });
        let repositories = self.data.repositories.iter().filter(|r| r.counts());
        let repositories = repositories.filter(|r| {
            let mut keys = r.linked.iter().flat_map(|linked| &linked.keys);
            keys.any(|k| k.id() == key)
        });
        let repositories = repositories.map(|r| {
            let answers = match &r.standing {
                Standing::Asking => Answers::NotYet,
                Standing::Answered(_) => Answers::Yes,
                _ => Answers::No,
            };
            (&r.name, answers)
        });
        servers.chain(repositories).collect()
    }

    /// Shows whose releases this computer would run, and adds the server only if that is agreed.
    fn offer_server(&mut self, mut linked: Linked, window: &mut Window, cx: &mut Context<Self>) {
        let same = |server: &&model::Server| {
            server.url == linked.url.as_str()
                && linked.keys.iter().all(|k| server.keys.contains(&k.id()))
        };
        if let Some(server) = self.data.servers.iter().find(same) {
            let text = format!("{} is trusted already.", server.name);
            return self.tell(Notice { text, bad: false }, window, cx);
        }
        let renamed = self.rename_offered(&mut linked.name);
        let question = Offer {
            heading: format!("Trust the build server “{}”?", linked.name),
            text: "This computer will show and run what this build server signs. Add it only if you know whose it is, and if this key is the one that “rampe key show” prints there.",
            place: ("Address", linked.url.to_string()),
            keys: linked.keys.iter().map(|key| key.id()).collect(),
            note: renamed,
        };
        self.offer(question, Intent::AddServer(Box::new(linked)), window, cx);
    }

    /// The same for a repository on GitHub.
    fn offer_repository(
        &mut self,
        mut linked: LinkedRepository,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same = |known: &&LinkedRepository| {
            known.repository == linked.repository
                && known.api == linked.api
                && linked.keys.iter().all(|key| known.keys.contains(key))
        };
        let mut known = self.data.repositories.iter();
        if let Some(known) = known.find(|r| r.linked.as_ref().is_some_and(|l| same(&l))) {
            let text = match known.counts() {
                true => format!("{} is trusted already.", known.name),
                false => known.explain(self.now()),
            };
            let bad = !known.counts();
            return self.tell(Notice { text, bad }, window, cx);
        }
        let renamed = self.rename_offered(&mut linked.name);
        // The same repository with another key is another source. Somebody should notice.
        let mut known = self.data.repositories.iter().filter(|r| r.counts());
        let other = known.find(|r| {
            let known = r.linked.as_ref();
            known.is_some_and(|known| known.repository == linked.repository)
        });
        let other = other.map(|other| {
            format!(
                "{} is this repository too, with another key. Its releases and those of this one stay apart.",
                other.name
            )
        });
        let notes: Vec<_> = renamed.into_iter().chain(other).collect();
        let question = Offer {
            heading: format!("Trust the releases of “{}”?", linked.name),
            text: "This computer will show and run releases in this GitHub repository that are signed with this key. Add it only if you know whose the key is, and if it is the one that “rampe key show” prints there. That somebody can write to the repository is not enough.",
            place: ("On GitHub", linked.repository.to_string()),
            keys: linked.keys.iter().map(|key| key.id()).collect(),
            note: (!notes.is_empty()).then(|| notes.join(" ")),
        };
        self.offer(
            question,
            Intent::AddRepository(Box::new(linked)),
            window,
            cx,
        );
    }

    /// Gives something that somebody offers a free name, and says so if that isn't its own.
    fn rename_offered(&self, name: &mut Id) -> Option<String> {
        let free = model::free_name(name, &self.data);
        let wanted = std::mem::replace(name, free);
        (*name != wanted)
            .then(|| format!("It calls itself “{wanted}”, which is taken on this computer."))
    }

    fn offer(&self, question: Offer, agreed: Intent, window: &mut Window, cx: &mut Context<Self>) {
        let send = self.send.clone();
        let this = cx.weak_entity();
        parts::confirm_source(
            question,
            move |window, cx| {
                send(agreed.clone());
                let _ = this.update(cx, |view, cx| view.forget_pasted(window, cx));
            },
            window,
            cx,
        );
    }

    /// What was typed and not saved, for whoever closes the window.
    pub fn unsaved(&self) -> Vec<Intent> {
        let words = self.unkept_words().into_iter().map(Intent::Project);
        let others = self.form.unsaved().chain(words);
        self.unsaved_notes().chain(others).collect()
    }

    fn unsaved_notes(&self) -> impl Iterator<Item = Intent> {
        let drafts = self.drafts.iter();
        drafts.map(|(run, note)| Intent::SaveNote(run.clone(), note.clone()))
    }

    /// The window stays for a moment and then closes. Nothing comes to the front any more.
    pub fn close_soon(&mut self) {
        self.closing = true;
    }

    pub fn is_closing(&self) -> bool {
        self.closing
    }

    /// What only this window can stop: apps, and builds also before their command runs.
    pub fn running_here(&self) -> Vec<Own> {
        let runs = self.data.all_runs().iter();
        let runs = runs.filter(|r| r.here && r.is_running()).map(|r| Own {
            title: r.title.clone(),
            is_build: r.is_build(),
        });
        let releases = self.data.releases().iter();
        let before = releases.filter(|r| r.activity.is_some_and(|a| a.is_before_build()));
        let before = before.map(|r| Own {
            title: r.title.clone(),
            is_build: true,
        });
        runs.chain(before).collect()
    }

    /// Asks whether to stop what is [running here](Self::running_here) and leave. `done` runs only
    /// if so. Asked again while the question is open, or while Rampe is closing, it does nothing.
    pub(crate) fn ask_to_quit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl Fn(&mut App) + 'static,
    ) {
        if std::mem::replace(&mut self.quitting, true) {
            return;
        }
        let own = self.running_here();
        let builds = own.iter().filter(|own| own.is_build).count();
        let what = match (&own[..], builds) {
            ([one], 0) => format!("“{}” is still running", one.title),
            ([one], _) => format!("“{}” is still being built", one.title),
            (many, 0) => format!("{} apps are still running", many.len()),
            (many, n) if n == many.len() => format!("{n} apps are still being built"),
            (many, _) => format!("{} apps are still running or being built", many.len()),
        };
        let text = match (&own[..], builds) {
            ([_], 1) => {
                "Closing Rampe stops that. Then nothing of it is left but its log, and it can be built again."
            }
            _ => "Closing Rampe stops it too, so that its log and how it ended are kept.",
        };
        let this = cx.weak_entity();
        parts::confirm_or(
            what,
            text.into(),
            "Stop and close",
            move |_, cx| done(cx),
            move |cx| {
                let _ = this.update(cx, |view, _| view.quitting = false);
            },
            window,
            cx,
        );
    }

    /// For pictures and tests that must look the same every time.
    pub fn set_clock(&mut self, clock: impl Fn() -> Timestamp + 'static) {
        self.clock = Rc::new(clock);
    }

    pub fn set_version(&mut self, version: impl Into<SharedString>) {
        self.version = version.into();
    }

    pub fn selected_release(&self) -> Option<&ReleaseRef> {
        self.release.as_ref()
    }

    pub fn section(&self) -> Section {
        self.section
    }

    // Moving around

    pub fn go(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        if self.section != section {
            if matches!(section, Section::Storage | Section::Settings) {
                self.ask(Intent::Measure);
            }
            if self.section == Section::Settings {
                self.leave_settings(window, cx);
            }
            // What had the keyboard isn't on the screen any more.
            match section {
                Section::Releases | Section::Projects | Section::Runs => {
                    self.rows_focus.focus(window, cx);
                }
                Section::Storage | Section::Settings => self.focus.focus(window, cx),
            }
        }
        self.section = section;
        self.sync_settings(window, cx);
        self.writing = None;
        self.follow_log();
        self.follow_program();
        self.sync_note(window, cx);
        self.sync_words(window, cx);
        cx.notify();
    }

    pub fn show_release(&mut self, id: ReleaseRef, window: &mut Window, cx: &mut Context<Self>) {
        // It must not stay hidden behind a filter or a folded app.
        let hidden = !self.rows.iter().any(|row| self.is_row(row, &id));
        if hidden {
            self.folded.remove(&(id.source.clone(), id.app.clone()));
            self.search.update(cx, |s, cx| s.set_value("", window, cx));
            self.arrange(cx);
        }
        if let Some(row) = self.rows.iter().position(|row| self.is_row(row, &id)) {
            let strategy = ScrollStrategy::Nearest;
            self.releases_scroll.scroll_to_item(row, strategy);
        }
        self.release = Some(id);
        self.go(Section::Releases, window, cx);
    }

    pub fn show_run(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.data.all_runs().iter().position(|r| r.id == id) {
            self.runs_scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.run = Some(id);
        self.go(Section::Runs, window, cx);
    }

    fn step(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        match self.section {
            Section::Releases => {
                let all: Vec<_> = self.rows.iter().filter_map(|r| self.row_id(r)).collect();
                if let Some(id) = next(&all, self.release.as_ref(), by) {
                    self.show_release(id, window, cx);
                }
            }
            Section::Runs => {
                let all: Vec<_> = self.data.all_runs().iter().map(|r| r.id.clone()).collect();
                if let Some(id) = next(&all, self.run.as_ref(), by) {
                    self.show_run(id, window, cx);
                }
            }
            Section::Projects => self.step_branch(by, window, cx),
            Section::Storage | Section::Settings => {}
        }
    }

    /// Only the log that is on the screen is worth reading again and again.
    fn follow_log(&mut self) {
        let shown = match self.section {
            Section::Runs => self.run.clone(),
            Section::Releases => {
                let run = self.latest_run().filter(|run| run.shows_log());
                run.map(|run| run.id.clone())
            }
            Section::Projects | Section::Storage | Section::Settings => None,
        };
        if self.log_of != shown {
            self.log_of = shown.clone();
            self.ask(Intent::ShowLog(shown));
        }
    }

    /// Asks whether releases of a source may be built here, wherever that is wanted.
    fn allow_building(&self, source: &Id, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.data.source(source);
        // Without a question the source is gone, or can't be read. The next data says so.
        let Some(question) = source.and_then(|s| Some((s.whose(), s.question.clone()?))) else {
            return;
        };
        let (whose, question) = question;
        let send = self.send.clone();
        parts::confirm_building(
            whose,
            question,
            move |question| send(Intent::AllowBuilding(Box::new(question))),
            window,
            cx,
        );
    }

    fn ask(&self, intent: Intent) {
        (self.send)(intent);
    }

    fn now(&self) -> Timestamp {
        (self.clock)()
    }

    // The note

    /// The run that the page on the screen lets somebody write about.
    fn run_to_note(&self) -> Option<&Run> {
        let run = match self.section {
            // Nobody has seen anything of the app in a build. Its own page has a note all the same.
            Section::Releases => self.latest_run().filter(|run| !run.is_build()),
            Section::Runs => self.data.run(self.run.as_ref()?),
            Section::Projects | Section::Storage | Section::Settings => None,
        };
        run.filter(|r| !r.is_running() && r.from.is_none())
    }

    /// Puts the right note into the editor, without losing what is being typed.
    fn sync_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drafts.retain(|run, draft| {
            let saved = self.data.run(run);
            saved.is_none_or(|run| run.note != draft.trim_end())
        });
        let run = self.run_to_note().map(|r| (r.id.clone(), r.note.clone()));
        if let Some((run, _)) = &run {
            self.later.remove(run);
        }
        if run == self.note_of {
            return;
        }
        let id = |note: &Option<(Id, String)>| note.as_ref().map(|(run, _)| run.clone());
        if id(&run) != id(&self.note_of) {
            // Whoever goes on typing doesn't mean this one.
            if self.is_note_focused(window, cx) {
                self.rows_focus.focus(window, cx);
            }
        }
        let draft = run.as_ref().and_then(|(id, _)| self.drafts.get(id));
        let text = match (draft, &run) {
            (Some(draft), _) => draft.clone(),
            (None, Some((_, saved))) => saved.clone(),
            (None, None) => String::new(),
        };
        self.note_of = run;
        let note = self.note.clone();
        // Saving must not move the cursor of somebody who goes on typing.
        if note.read(cx).value().trim_end() != text.trim_end() {
            note.update(cx, |note, cx| note.set_value(text, window, cx));
        }
    }

    /// Asks for the note of a run that has just ended. Whoever is typing, answering a question or
    /// doing something in the window keeps the page and the keyboard. Then the run is only
    /// mentioned in the bar.
    fn ask_for_note(&mut self, run: Id, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        match self.is_busy(window, cx) {
            false => self.show_note(run, window, cx),
            true if self.is_noted(&run) => {}
            true => {
                self.later.insert(run);
            }
        }
    }

    /// Shows a run and puts the cursor into its note.
    fn show_note(&mut self, run: Id, window: &mut Window, cx: &mut Context<Self>) {
        // A filter that somebody typed stays. Then the run is shown on its own page.
        let release = self.data.run(&run).map(|r| r.release.clone());
        let release = release.filter(|id| {
            let filtered = !self.search.read(cx).value().trim().is_empty();
            let listed = self.rows.iter().any(|row| self.is_row(row, id));
            self.data.release(id).is_some() && (listed || !filtered)
        });
        if !self.is_noted(&run)
            && let Some(release) = release
        {
            self.show_release(release, window, cx);
        }
        if !self.is_noted(&run) {
            self.show_run(run.clone(), window, cx);
        }
        if self.is_noted(&run) {
            self.note.focus_handle(cx).focus(window, cx);
        }
    }

    /// Whether the note of this run can be written on the page that is shown.
    fn is_noted(&self, run: &Id) -> bool {
        self.run_to_note().is_some_and(|r| r.id == *run)
    }

    fn touch(&mut self, cx: &mut Context<Self>) {
        self.touched = Some(cx.background_executor().now());
    }

    /// Notices clicks and scrolling anywhere in the window, also in a dialog, and keeps none of it.
    fn touches(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let that = this.clone();
                window.on_mouse_event(move |_: &MouseDownEvent, _, _, cx| {
                    let _ = this.update(cx, |this, cx| this.touch(cx));
                });
                window.on_mouse_event(move |_: &ScrollEvent, _, _, cx| {
                    let _ = that.update(cx, |this, cx| this.touch(cx));
                });
            },
        )
        .absolute()
        .size_0()
    }

    fn is_note_focused(&self, window: &Window, cx: &App) -> bool {
        self.note_of.is_some() && self.note.focus_handle(cx).is_focused(window)
    }

    /// Whether keys go into one of the text fields on the page.
    fn is_typing(&self, window: &Window, cx: &App) -> bool {
        let searching =
            self.section == Section::Releases && self.search.focus_handle(cx).is_focused(window);
        searching
            || self.is_note_focused(window, cx)
            || self.form.is_focused(window, cx)
            || matches!(self.section, Section::Projects | Section::Releases)
                && self.board.is_focused(window, cx)
    }

    fn leave_text(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_typing(window, cx) {
            self.rows_focus.focus(window, cx);
        }
    }

    /// Somebody starts or stops an app here, and is done with everything else in this window.
    fn turn_to_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_text(window, cx);
        self.touched = None;
        self.writing = None;
    }

    fn keep_draft(&mut self, text: String, cx: &mut Context<Self>) {
        let Some((run, saved)) = &self.note_of else {
            return;
        };
        if text.trim_end() == saved {
            self.drafts.remove(run);
            return;
        }
        self.drafts.insert(run.clone(), text);
        self.save_later = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTE_REST).await;
            let _ = this.update(cx, |this, _| {
                this.unsaved_notes().for_each(|note| this.ask(note));
            });
        });
    }

    fn save_note(&mut self) {
        let Some((run, _)) = &self.note_of else {
            return;
        };
        if let Some(text) = self.drafts.get(run) {
            self.ask(Intent::SaveNote(run.clone(), text.clone()));
        }
    }

    // The frame

    fn bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let unsent = self.data.all_runs().iter().filter(|r| r.is_unsent());
        let unsent = unsent.count();
        let selected = SECTIONS.iter().position(|(s, _)| *s == self.section);
        let tabs = SECTIONS.map(|(section, label)| {
            let tab = Tab::new().label(label).px_4();
            match section == Section::Runs && unsent > 0 {
                true => tab.suffix(
                    div()
                        .mr_2()
                        .px_1p5()
                        .rounded_full()
                        .bg(theme.primary)
                        .text_color(theme.primary_foreground)
                        .text_size(px(11.))
                        .child(unsent.to_string()),
                ),
                false => tab,
            }
        });
        TitleBar::new()
            .h(px(50.))
            .bg(theme.title_bar)
            // Its own button would close the window without asking.
            .on_close_window(|_, window, cx| window.dispatch_action(Box::new(CloseWindow), cx))
            .child(
                TabBar::new("sections")
                    // Room beside the three buttons of a Mac window.
                    .when(cfg!(target_os = "macos"), |tabs| tabs.ml_3())
                    .segmented()
                    .selected_index(selected.unwrap_or(0))
                    .on_click(cx.listener(|this, ix: &usize, window, cx| {
                        this.go(SECTIONS[*ix].0, window, cx);
                    }))
                    .children(tabs),
            )
            .child(
                h_flex()
                    .pr_4()
                    .gap_2()
                    .children(self.later_chip(cx))
                    .children(self.later_branch_chip(cx))
                    .children(self.running_chip(cx)),
            )
    }

    /// The way to a run that ended while somebody was doing something else.
    fn later_chip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let wanting = |run: &&Run| self.later.contains(&run.id) && run.note.is_empty();
        let mut later = self.data.all_runs().iter().filter(wanting);
        let run = later.next()?;
        let more = match later.count() {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        let label = format!("{}{more} ended", run.title);
        let run = run.id.clone();
        Some(
            parts::chip("later", Lucide::NotebookPen, label, "write a note", cx)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_note(run.clone(), window, cx);
                }))
                .into_any_element(),
        )
    }

    /// The same for a branch with changes.
    fn later_branch_chip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (label, at) = self.later_branch()?;
        Some(
            parts::chip("later-branch", Lucide::Pencil, label, "send it", cx)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_words(at.clone(), window, cx);
                }))
                .into_any_element(),
        )
    }

    /// What runs now, visible from every page.
    fn running_chip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut running = self.data.all_runs().iter().filter(|r| r.is_running());
        let run = running.next()?;
        let more = match running.count() {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        let what = match run.made_here {
            Some(MadeHere::Build) => "Building ",
            _ => "",
        };
        let label = format!("{what}{}{more} · {}", run.title, run.lasted(self.now())?);
        let id = run.release.clone();
        let known = self.data.release(&id).is_some();
        let run = run.id.clone();
        Some(
            Button::new("running")
                .ghost()
                .small()
                .child(
                    h_flex()
                        .gap_2()
                        .max_w(px(340.))
                        .child(parts::busy(cx))
                        .child(div().truncate().child(label)),
                )
                .on_click(cx.listener(move |this, _, window, cx| match known {
                    true => this.show_release(id.clone(), window, cx),
                    false => this.show_run(run.clone(), window, cx),
                }))
                .into_any_element(),
        )
    }

    /// A list on the left and one thing from it on the right.
    fn two_panes(
        &self,
        list: impl IntoElement,
        detail: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .size_full()
            .items_start()
            .child(
                v_flex()
                    .w(SIDEBAR)
                    .flex_none()
                    .h_full()
                    .bg(theme.sidebar)
                    .border_r_1()
                    .border_color(theme.sidebar_border)
                    .key_context("Rows")
                    .track_focus(&self.rows_focus)
                    .on_action(cx.listener(|this, _: &Next, window, cx| this.step(1, window, cx)))
                    .on_action(
                        cx.listener(|this, _: &Previous, window, cx| this.step(-1, window, cx)),
                    )
                    .child(list),
            )
            .child(div().flex_1().min_w_0().h_full().child(detail))
            .into_any_element()
    }

    /// A line of a list: two lines of text and an icon. `label` is for whoever has it read aloud.
    #[allow(clippy::too_many_arguments)]
    fn row(
        &self,
        id: gpui_kit::ElementId,
        label: SharedString,
        texts: (SharedString, SharedString),
        icon: AnyElement,
        selected: bool,
        is_new: bool,
        dim: bool,
        pick: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (first, second) = texts;
        let row = h_flex()
            .id(id)
            .role(Role::ListItem)
            .aria_label(label)
            .aria_selected(selected)
            .test_support()
            .w_full()
            .h(px(50.))
            .px_3()
            .gap_3()
            .rounded(theme.radius)
            .when(selected, |this| this.bg(theme.sidebar_accent))
            .when(!selected, |this| this.hover(|s| s.bg(theme.list_hover)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.rows_focus.focus(window, cx);
                pick(this, window, cx);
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
                            .when(is_new, |this| this.font_weight(FontWeight::SEMIBOLD))
                            .child(first),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child(second),
                    ),
            )
            .child(div().flex_none().child(icon));
        // The list measures rows by their content, so the gutter sits outside.
        div().w_full().px_2().child(row).into_any_element()
    }

    /// Whether there is a store without any release in it.
    fn is_empty(&self) -> bool {
        matches!(&self.data.library, Library::Open(releases) if releases.is_empty())
    }

    /// Whether the page has a list at its side.
    fn has_rows(&self) -> bool {
        match self.section {
            Section::Releases => true,
            Section::Projects => !self.data.projects.all.is_empty(),
            Section::Runs => !self.data.all_runs().is_empty(),
            Section::Storage | Section::Settings => false,
        }
    }

    /// What to show instead of the pages when there is nothing for them.
    fn nothing(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // It is the only place without the line below the list that says so.
        let trouble = self.data.repositories.iter();
        let trouble: Vec<_> = trouble.filter(|r| r.needs_somebody()).collect();
        if !trouble.is_empty() && self.is_empty() && self.section == Section::Releases {
            let lines = trouble.into_iter().map(|repository| {
                let text = format!("{}: {}", repository.name, repository.explain(self.now()));
                parts::muted(text, cx).into_any_element()
            });
            let lines: Vec<_> = lines.collect();
            let settings = Button::new("to-settings")
                .outline()
                .label("Open Settings")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.go(Section::Settings, window, cx);
                }));
            return Some(parts::empty(
                Lucide::PackageOpen,
                "No releases yet",
                lines.into_iter().chain([settings.into_any_element()]),
                cx,
            ));
        }
        let cx: &App = cx;
        let line = |text: String| parts::muted(text, cx).into_any_element();
        let first_steps = || {
            [
                parts::command("rampe key create", cx),
                line("Once per machine. Then, in the folder of an app with a rampe.toml:".into()),
                parts::command("rampe publish", cx),
            ]
        };
        match &self.data.library {
            Library::Opening => Some(div().into_any_element()),
            // The way to a first build server is there too.
            Library::Missing(_) if self.section == Section::Settings => None,
            Library::Missing(_) if self.section == Section::Projects => None,
            Library::Missing(path) => {
                let place = format!(
                    "Releases will be kept in {}. To get them from another computer, open the invite link of its build server, or paste it in Settings. To publish the first one here, run:",
                    path.display()
                );
                let lines = std::iter::once(line(place)).chain(first_steps());
                Some(parts::empty(
                    Lucide::PackageOpen,
                    "Nothing here yet",
                    lines,
                    cx,
                ))
            }
            Library::Broken { store, reason } => Some(parts::empty(
                IconName::TriangleAlert,
                "The store can't be read",
                [
                    line(reason.clone()),
                    parts::command(store.display().to_string(), cx),
                    line("As soon as that is fixed, this window shows it.".into()),
                ],
                cx,
            )),
            Library::Open(_) if self.is_empty() && self.section == Section::Releases => {
                let text = "Releases appear here as soon as they are published: here, on a build server or in a repository on GitHub that this computer trusts. On this machine:";
                let lines = std::iter::once(line(text.into())).chain(first_steps());
                Some(parts::empty(
                    Lucide::PackageOpen,
                    "No releases yet",
                    lines,
                    cx,
                ))
            }
            Library::Open(_) => None,
        }
    }

    fn note_editor(&self, beside: Option<Button>, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::component::{Disableable, input::Textarea};
        let unsaved = self
            .note_of
            .as_ref()
            .is_some_and(|(run, _)| self.drafts.contains_key(run));
        let run = self
            .note_of
            .as_ref()
            .and_then(|(run, _)| self.data.run(run));
        let status = run.map(|r| r.note_state(unsaved)).unwrap_or_default();
        v_flex()
            .w_full()
            .gap_2()
            .child(
                div()
                    .id("note-area")
                    .test_support()
                    .child(Textarea::new(&self.note).aria_label("Note").h(px(84.))),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .child(
                        Button::new("save-note")
                            .outline()
                            .label("Save note")
                            .disabled(!unsaved)
                            .on_click(cx.listener(|this, _, _, _| this.save_note())),
                    )
                    .child(
                        parts::muted(status.clone(), cx)
                            .id("note-state")
                            .role(Role::Status)
                            .aria_label(status)
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(13.)),
                    )
                    .children(beside),
            )
    }

    /// Asks before a release is removed from this computer or from a build server.
    fn remove(&self, at: Where, id: ReleaseRef, window: &mut Window, cx: &mut Context<Self>) {
        let release = self.data.release(&id);
        let named = release.filter(|r| r.details.is_some());
        let what = match named {
            Some(release) => format!("“{}”", release.title),
            None => id.release.to_string(),
        };
        let size = match self.data.bytes_at(&at, &id) {
            0 => String::new(),
            size => format!(", up to {},", model::bytes(size)),
        };
        let comma = if size.is_empty() { "," } else { &size };
        let runs = self.data.all_runs().iter().filter(|r| r.release == id);
        let stays = match runs.count() {
            0 => String::new(),
            1 => " Its run stays, with the log and your note.".to_owned(),
            n => format!(" Its {n} runs stay, with logs and your notes."),
        };
        let (heading, text) = match (&at, model::server_of(&id)) {
            (Where::Server(server), _) => (
                format!("Remove {what} from {server}?"),
                format!(
                    "This removes it for everybody: its files{size} and its description. It can't be undone. Reports stay there, and files that are on this computer stay here."
                ),
            ),
            (Where::Here, Some(server)) => (
                format!("Remove {what} from this computer?"),
                format!(
                    "This removes its files{size} from here. As long as {server} has them, they can be downloaded again.{stays}"
                ),
            ),
            (Where::Here, None) => (
                format!("Remove {what}?"),
                format!(
                    "This removes its files{comma} its description and its place in the list. It can't be undone.{stays}"
                ),
            ),
        };
        let send = self.send.clone();
        parts::confirm(
            heading,
            text,
            "Remove",
            move |_, _| send(Intent::Remove(at.clone(), id.clone())),
            window,
            cx,
        );
    }
}

/// The one that is `by` places away from `now`, or the first.
fn next<T: Clone + PartialEq>(all: &[T], now: Option<&T>, by: isize) -> Option<T> {
    let at = all.iter().position(|one| Some(one) == now);
    let to = at.map_or(0, |at| at.saturating_add_signed(by));
    all.get(to.min(all.len().saturating_sub(1))).cloned()
}

fn is_selected(release: &Release, selected: Option<&ReleaseRef>) -> bool {
    Some(&release.id) == selected
}

impl Render for Launcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bar = self.bar(cx).into_any_element();
        let nothing = self.nothing(cx);
        let has_rows = nothing.is_none() && self.has_rows();
        let content = match nothing {
            Some(nothing) => nothing,
            None => match self.section {
                Section::Releases => self.releases_page(cx),
                Section::Projects => self.projects_page(cx),
                Section::Runs => self.runs_page(cx),
                Section::Storage => self.storage_page(cx),
                Section::Settings => self.settings_page(cx),
            },
        };
        let theme = cx.theme();
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_action(cx.listener(|this, _: &FindRelease, window, cx| {
                // Where there is a list of branches, somebody looks for one of those.
                let branches = this.section == Section::Projects;
                let search = match branches && !this.data.projects.all.is_empty() {
                    true => this.board.search.clone(),
                    false => {
                        this.go(Section::Releases, window, cx);
                        this.search.clone()
                    }
                };
                search.update(cx, |s, cx| s.focus(window, cx));
            }))
            .on_action(cx.listener(|this, _: &ShowReleases, window, cx| {
                this.go(Section::Releases, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowProjects, window, cx| {
                this.go(Section::Projects, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowRuns, window, cx| {
                this.go(Section::Runs, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowStorage, window, cx| {
                this.go(Section::Storage, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowSettings, window, cx| {
                this.go(Section::Settings, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SaveNote, _, _| this.save_note()))
            .child(self.touches(cx))
            .child(bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    // Keys do nothing while something has the keyboard that isn't drawn.
                    .when(!has_rows, |this| this.track_focus(&self.rows_focus))
                    .child(content),
            )
    }
}
