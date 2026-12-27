//! What a person can decide: where releases come from, what is downloaded before anybody asks, and
//! cleanup.
//! Everything is saved as soon as it is changed, so there is no button for that.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use gpui_kit::{
    AnyElement, App, Context, Div, Entity, Focusable, FontWeight, Role, SharedString, Subscription,
    Task, TestSupportExt, Window,
    assets::IconName as Lucide,
    component::{
        ActiveTheme, Disableable, IconName, Sizable,
        button::{Button, ButtonVariants},
        clipboard::Clipboard,
        h_flex,
        input::{Input, InputEvent, InputState},
        link::Link as WebLink,
        radio::{Radio, RadioGroup},
        switch::Switch,
        v_flex,
    },
    div,
    prelude::*,
    px,
};
use rampe_core::link::Link;
use rampe_core::linked::Preparation;
use rampe_core::model::Id;
use rampe_core::repositories::LinkedRepository;
use rampe_core::token::Advice;

use super::parts::{self, fact, mono, muted, named, part};
use super::{Launcher, Section};
use crate::model::{self, Intent, Kept, Library, Notice, Place, Server, Source, SourceKind, Where};
use crate::repository::{self, Repository, Secret, Standing};
use crate::settings::{self, App as KnownApp, Changing, Number, PolicyChange, Saving};

/// A number is saved when nobody has typed for this long. Enter and leaving the field don't wait.
const REST: Duration = Duration::from_millis(900);

const PREPARATIONS: [(Preparation, &str); 3] = [
    (Preparation::Nothing, "Nothing"),
    (Preparation::Newest, "The newest"),
    (Preparation::All, "All"),
];

/// What is being typed or was just changed on this page.
pub(super) struct Form {
    link: Entity<InputState>,
    link_problem: Option<String>,
    name: Entity<InputState>,
    name_problem: Option<String>,
    renaming: Option<Id>,
    /// A rename that was asked for, until the data has it.
    renamed: Option<(Id, Id)>,
    token: Option<TokenField>,
    fields: BTreeMap<(Where, Number), Field>,
    /// Switches that were pressed, until the data has it.
    automatic: BTreeMap<Where, bool>,
    /// Switches that were pressed for nothing: that wasn't saved.
    automatic_failed: BTreeMap<Where, bool>,
    /// Where something was changed since this page was opened.
    changed: BTreeSet<Where>,
    /// Where something was still being saved when this page was left.
    left: BTreeSet<Where>,
    save_later: Task<()>,
    _subscriptions: [Subscription; 2],
}

/// Where somebody types or pastes a token. It exists only while it is open, and nothing of what is
/// in it is anywhere else in the window.
struct TokenField {
    linked: LinkedRepository,
    input: Entity<InputState>,
    /// Why somebody should think again about this one.
    warning: Option<String>,
    /// Why it is no token. Never repeats it.
    problem: Option<String>,
    _events: Subscription,
}

struct Field {
    input: Entity<InputState>,
    /// What somebody typed and what isn't dealt with yet.
    typed: Option<String>,
    /// What was asked for and isn't in the data yet.
    asked: Option<PolicyChange>,
    /// What was asked for and wasn't saved. It stays in the field, for another attempt.
    failed: Option<PolicyChange>,
    problem: Option<&'static str>,
    _events: Subscription,
}

impl Form {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Launcher>) -> Self {
        let link = cx.new(|cx| InputState::new(window, cx).placeholder("rampe://source?…"));
        let name = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = [
            cx.subscribe_in(&link, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    this.form.link_problem = None;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.follow_pasted(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&name, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    this.form.name_problem = None;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.rename(window, cx),
                _ => {}
            }),
        ];
        Form {
            link,
            link_problem: None,
            name,
            name_problem: None,
            renaming: None,
            renamed: None,
            token: None,
            fields: BTreeMap::new(),
            automatic: BTreeMap::new(),
            automatic_failed: BTreeMap::new(),
            changed: BTreeSet::new(),
            left: BTreeSet::new(),
            save_later: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    pub(super) fn is_focused(&self, window: &Window, cx: &App) -> bool {
        let numbers = self.fields.values().map(|field| &field.input);
        let token = self.token.iter().map(|field| &field.input);
        let mut inputs = numbers.chain(token).chain([&self.link, &self.name]);
        inputs.any(|input| input.focus_handle(cx).is_focused(window))
    }

    /// Whether something at this place wasn't saved and is still on the page.
    fn has_failed(&self, at: &Where) -> bool {
        let mut fields = self.fields.iter();
        self.automatic_failed.contains_key(at)
            || fields.any(|((place, _), field)| place == at && field.failed.is_some())
    }

    /// Numbers that were typed a moment ago, for whoever closes the window.
    pub(super) fn unsaved(&self) -> impl Iterator<Item = Intent> {
        self.fields.iter().filter_map(|((at, number), field)| {
            let change = number.parse(field.typed.as_ref()?).ok()?;
            Some(Intent::ChangePolicy(at.clone(), change))
        })
    }
}

/// What a place keeps, if it said so.
fn kept(place: &Place) -> Option<&Kept> {
    place.kept.as_ref()?.as_ref().ok()
}

// What is typed and pressed
impl Launcher {
    /// After new data: takes over what isn't being changed right now.
    pub(super) fn sync_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let renaming = self.form.renaming.as_ref();
        if renaming.is_some_and(|name| !self.data.is_taken(name)) {
            self.form.renaming = None;
        }
        // It is for this repository and for no other that has its name now.
        let is_same = |field: &TokenField| {
            let known = self.data.repository(&field.linked.name);
            let linked = known.filter(|r| r.counts()).and_then(|r| r.linked.as_ref());
            linked.is_some_and(|linked| linked.is_same_repository(&field.linked))
        };
        if self
            .form
            .token
            .as_ref()
            .is_some_and(|field| !is_same(field))
        {
            self.close_token(window, cx);
        }
        if self.section != Section::Settings {
            return;
        }
        let mut editable = BTreeSet::new();
        for place in &self.data.storage {
            let Some(kept) = kept(place).filter(|kept| kept.changing == Changing::Allowed) else {
                continue;
            };
            editable.insert(place.at.clone());
            let failed = matches!(place.saving, Some(Saving::Failed(_)));
            let is_so = |on: &bool| *on == kept.settings.automatic;
            if let Some(on) = self.form.automatic.get(&place.at).copied()
                && (failed || is_so(&on))
            {
                self.form.automatic.remove(&place.at);
                self.form.automatic_failed.insert(place.at.clone(), on);
            }
            if self.form.automatic_failed.get(&place.at).is_some_and(is_so) {
                self.form.automatic_failed.remove(&place.at);
            }
            for number in Number::ALL {
                let text = number.text(&kept.settings);
                let key = (place.at.clone(), number);
                let Some(field) = self.form.fields.get_mut(&key) else {
                    let field = new_field(text, key.clone(), window, cx);
                    self.form.fields.insert(key, field);
                    continue;
                };
                let is_so =
                    |change: &PolicyChange| change.applied_to(&kept.settings) == kept.settings;
                if failed {
                    field.failed = field.asked.take().or(field.failed);
                }
                field.asked = field.asked.filter(|asked| !is_so(asked));
                field.failed = field.failed.filter(|failed| !is_so(failed));
                let is_free = field.typed.is_none() && field.problem.is_none();
                if !is_free || field.asked.is_some() || field.failed.is_some() {
                    continue;
                }
                let shown = field.input.read(cx).value();
                // The cursor of somebody who typed the same in another way stays where it is.
                let same = number
                    .parse(&shown)
                    .is_ok_and(|a| number.parse(&text) == Ok(a));
                let focused = field.input.focus_handle(cx).is_focused(window);
                if *shown != *text && !(same && focused) {
                    let input = field.input.clone();
                    input.update(cx, |input, cx| input.set_value(text, window, cx));
                }
            }
        }
        let gone = |at: &Where| !editable.contains(at);
        self.form.fields.retain(|(at, _), _| !gone(at));
        self.form.automatic.retain(|at, _| !gone(at));
        self.form.automatic_failed.retain(|at, _| !gone(at));
    }

    /// Somebody who left the page while something was being saved has to hear that it wasn't.
    pub(super) fn tell_failed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut failed = Vec::new();
        self.form.left.retain(|at| {
            let place = self.data.storage.iter().find(|place| place.at == *at);
            match place.map(|place| (place, &place.saving)) {
                Some((_, Some(Saving::Now))) => return true,
                Some((place, Some(Saving::Failed(reason)))) => {
                    let of = format!("The cleanup of {} wasn't saved. {reason}", place.name);
                    failed.push(match at {
                        Where::Here => format!("That cleanup wasn't saved. {reason}"),
                        Where::Server(_) => of,
                    });
                }
                _ => {}
            }
            false
        });
        for text in failed {
            self.tell(Notice { text, bad: true }, window, cx);
        }
    }

    /// Whoever leaves the page is done with everything on it. Valid numbers count, others don't.
    pub(super) fn leave_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settle(cx);
        self.close_token(window, cx);
        let asked = self.form.fields.iter().filter(|(_, f)| f.asked.is_some());
        let asked = asked.map(|((at, _), _)| at.clone());
        self.form.left = asked.chain(self.form.automatic.keys().cloned()).collect();
        self.form.fields.clear();
        self.form.automatic.clear();
        self.form.automatic_failed.clear();
        self.form.changed.clear();
        self.form.renaming = None;
        self.form.link_problem = None;
    }

    /// Saves the numbers that were typed, or says what is wrong with them.
    fn settle(&mut self, cx: &mut Context<Self>) {
        let mut changes = Vec::new();
        for ((at, number), field) in &mut self.form.fields {
            let Some(text) = field.typed.take() else {
                continue;
            };
            let change = match number.parse(&text) {
                Ok(change) => change,
                Err(problem) => {
                    field.problem = Some(problem);
                    continue;
                }
            };
            let place = self.data.storage.iter().find(|place| place.at == *at);
            let now = place.and_then(kept).map(|kept| kept.settings);
            let is_so = now.is_some_and(|now| change.applied_to(&now) == now);
            // Another change may be on its way, and this one takes it back.
            if !is_so || field.asked.is_some() {
                field.asked = Some(change);
                changes.push((at.clone(), change));
            }
        }
        for (at, change) in changes {
            self.change_policy(at, change);
        }
        cx.notify();
    }

    /// Asks once more for everything that wasn't saved there.
    fn save_again(&mut self, at: &Where, cx: &mut Context<Self>) {
        let mut changes = Vec::new();
        for ((place, _), field) in &mut self.form.fields {
            if place == at
                && let Some(change) = field.failed.take()
            {
                field.asked = Some(change);
                changes.push(change);
            }
        }
        if let Some(on) = self.form.automatic_failed.remove(at) {
            self.form.automatic.insert(at.clone(), on);
            changes.push(PolicyChange::Automatic(on));
        }
        for change in changes {
            self.change_policy(at.clone(), change);
        }
        cx.notify();
    }

    fn change_policy(&mut self, at: Where, change: PolicyChange) {
        self.form.changed.insert(at.clone());
        self.ask(Intent::ChangePolicy(at, change));
    }

    /// The same as opening the link from anywhere else. It asks, and refuses the same.
    fn follow_pasted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.form.link.read(cx).value();
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.form.link_problem = match text.parse::<Link>() {
            Ok(link @ (Link::Source { .. } | Link::Repository { .. })) => {
                self.open(link, window, cx);
                None
            }
            Ok(Link::Release { .. }) => Some(
                "This link leads to a release. The one that “rampe server invite” prints starts with rampe://source."
                    .into(),
            ),
            Err(e) => Some(model::sentence(&e.message)),
        };
        cx.notify();
    }

    /// The link did what it was pasted for.
    pub(super) fn forget_pasted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.form.link.clone();
        input.update(cx, |input, cx| input.set_value("", window, cx));
    }

    fn start_renaming(&mut self, name: Id, window: &mut Window, cx: &mut Context<Self>) {
        self.form.name.update(cx, |input, cx| {
            input.set_value(name.to_string(), window, cx);
            input.focus(window, cx);
        });
        self.form.renaming = Some(name);
        self.form.name_problem = None;
        cx.notify();
    }

    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = self.form.renaming.clone() else {
            return;
        };
        let text = self.form.name.read(cx).value();
        match settings::new_name(&text, &old, &self.data) {
            Err(problem) => self.form.name_problem = Some(problem),
            Ok(new) => {
                self.stop_renaming(window, cx);
                if new != old {
                    self.form.renamed = Some((old.clone(), new.clone()));
                    self.ask(match self.data.server(&old) {
                        Some(_) => Intent::RenameServer(old, new),
                        None => Intent::RenameRepository(old, new),
                    });
                }
            }
        }
        cx.notify();
    }

    fn stop_renaming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form.renaming = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn open_token(
        &mut self,
        linked: LinkedRepository,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_token(window, cx);
        // Masked, it is drawn as dots, it can't be copied out again, and no input method, screen
        // reader or spell checker gets it. That it is a password isn't said to the system:
        // there that is an offer to remember it.
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Paste the token")
        });
        let events = cx.subscribe_in(&input, window, |this, input, event, window, cx| {
            match event {
                InputEvent::Change => {
                    // Not more of it than that takes.
                    let start = input.read(cx).text().chars().take(repository::TOKEN_START);
                    let warning = repository::token_warning(&start.collect::<String>());
                    if let Some(field) = &mut this.form.token {
                        (field.warning, field.problem) = (warning, None);
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.set_token(window, cx),
                _ => {}
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.form.token = Some(TokenField {
            linked,
            input,
            warning: None,
            problem: None,
            _events: events,
        });
        cx.notify();
    }

    /// Also empties the field: something in the library may hold on to it for a while.
    fn close_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.form.token.take() else {
            return;
        };
        if field.input.focus_handle(cx).is_focused(window) {
            self.focus.focus(window, cx);
        }
        field
            .input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    /// The only way that a token takes out of the field.
    fn set_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = &mut self.form.token else {
            return;
        };
        match Secret::read(&field.input.read(cx).value()) {
            Err(problem) => field.problem = Some(problem),
            Ok(secret) => {
                let linked = Box::new(field.linked.clone());
                self.close_token(window, cx);
                self.ask(Intent::SetToken(linked, secret));
            }
        }
        cx.notify();
    }

    fn remove_token(&mut self, name: Id, window: &mut Window, cx: &mut Context<Self>) {
        let send = self.send.clone();
        parts::confirm(
            format!("Remove the token of {name}?"),
            "Without it GitHub shows nothing of a private repository. What is on this computer stays. The token itself goes on working until it expires or you delete it on GitHub.".into(),
            "Remove",
            move |_, _| send(Intent::RemoveToken(name.clone())),
            window,
            cx,
        );
    }

    /// What was selected and folded of a source stays so under its new name.
    pub(super) fn follow_rename(&mut self) {
        let there = |name: &Id| self.data.is_taken(name);
        let Some((old, new)) = self
            .form
            .renamed
            .take_if(|(old, new)| there(new) && !there(old))
        else {
            return;
        };
        if let Some(release) = self.release.as_mut().filter(|r| r.source == old) {
            release.source = new.clone();
        }
        let folded = std::mem::take(&mut self.folded).into_iter();
        self.folded = folded
            .map(|(source, app)| (if source == old { new.clone() } else { source }, app))
            .collect();
        let variants = std::mem::take(&mut self.variants).into_iter();
        self.variants = variants
            .map(|((mut release, action), variant)| {
                if release.source == old {
                    release.source = new.clone();
                }
                ((release, action), variant)
            })
            .collect();
    }

    /// Asks before a build server or a repository goes, with what it takes along.
    pub(super) fn forget(&mut self, name: Id, window: &mut Window, cx: &mut Context<Self>) {
        let releases = self.data.releases().iter();
        let releases: Vec<_> = releases.filter(|r| r.server() == Some(&name)).collect();
        let pinned: Vec<_> = releases.iter().filter(|r| r.pinned).collect();
        if let [first, ..] = &pinned[..] {
            let text = match pinned.len() {
                1 => format!(
                    "“{}” from {name} is pinned here. Unpin it first, then {name} can be removed.",
                    first.title
                ),
                n => format!(
                    "{n} releases from {name} are pinned here. Unpin them first, then {name} can be removed."
                ),
            };
            return self.tell(Notice { text, bad: true }, window, cx);
        }
        let sizes = releases.iter().map(|r| self.data.bytes_here(&r.id));
        let size: u64 = sizes.sum();
        // A build server goes before a repository whose name it has taken.
        let repository = match self.data.server(&name) {
            Some(_) => None,
            None => self.data.repository(&name),
        };
        let has_token = repository.is_some_and(|r| r.token.is_some());
        let key = match has_token {
            true => "its key, its token",
            false => "its key",
        };
        let goes = match (releases.len(), size) {
            (0, _) if has_token => "its key and its token".to_owned(),
            (0, _) => key.to_owned(),
            (n, 0) => format!("{key} and its {}", model::count(n, "release")),
            (n, size) => format!(
                "{key} and its {}, with files of up to {}",
                model::count(n, "release"),
                model::bytes(size)
            ),
        };
        let runs = self.data.all_runs().iter();
        let stays = match runs.filter(|r| r.release.source == name).count() {
            0 => String::new(),
            1 => " Your run stays, with its log and note.".into(),
            n => format!(" Your {n} runs stay, with logs and notes."),
        };
        let (what, there, done) = match repository {
            Some(_) => (
                "repository",
                "on GitHub",
                Intent::ForgetRepository(name.clone()),
            ),
            None => (
                "build server",
                "on the server",
                Intent::ForgetServer(name.clone()),
            ),
        };
        let there = match has_token {
            true => {
                "on GitHub, and the token goes on working there until it expires or you delete it"
            }
            false => there,
        };
        let send = self.send.clone();
        parts::confirm(
            format!("Remove the {what} {name}?"),
            format!(
                "This removes {goes} from this computer, and nothing from {name} is trusted any more.{stays} Nothing changes {there}. To add the {what} again you need its link."
            ),
            "Remove",
            move |_, _| send(done.clone()),
            window,
            cx,
        );
    }
}

fn new_field(
    text: String,
    key: (Where, Number),
    window: &mut Window,
    cx: &mut Context<Launcher>,
) -> Field {
    let input = cx.new(|cx| {
        let mut input = InputState::new(window, cx);
        input.set_value(text, window, cx);
        input
    });
    let events = cx.subscribe(&input, move |this, input, event, cx| match event {
        InputEvent::Change => {
            let Some(field) = this.form.fields.get_mut(&key) else {
                return;
            };
            field.typed = Some(input.read(cx).value().to_string());
            field.problem = None;
            field.failed = None;
            this.form.save_later = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(REST).await;
                let _ = this.update(cx, |this, cx| this.settle(cx));
            });
            cx.notify();
        }
        InputEvent::PressEnter { .. } | InputEvent::Blur => this.settle(cx),
        InputEvent::Focus => {}
    });
    Field {
        input,
        typed: None,
        asked: None,
        failed: None,
        problem: None,
        _events: events,
    }
}

// The page
impl Launcher {
    pub(super) fn settings_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut groups = vec![part("Build servers", self.servers(cx))];
        let repositories = self.data.repositories.iter();
        let mut others: Vec<_> = repositories.map(|r| self.repository(r, cx)).collect();
        let here = self
            .data
            .sources
            .iter()
            .find(|s| s.kind == SourceKind::Here);
        others.extend(here.map(|source| self.published_here(source, cx)));
        if !others.is_empty() {
            let others = others.into_iter().enumerate();
            let others = others.map(|(at, other)| other.when(at > 0, |this| this.pt_5()));
            groups.push(part("Other sources", v_flex().w_full().children(others)));
        }
        if !self.data.followed().is_empty() {
            groups.push(part("Apps", self.apps(cx)));
        }
        for place in &self.data.storage {
            let heading = match &place.at {
                Where::Here => "Cleanup on this computer".to_owned(),
                Where::Server(name) => format!("Cleanup on {name}"),
            };
            groups.push(part(heading, self.cleanup_settings(place, cx)));
        }
        groups.push(part("This launcher", self.about(cx)));
        parts::centred("settings", v_flex().gap_10().children(groups))
    }

    // Build servers

    fn servers(&self, cx: &mut Context<Self>) -> Div {
        let servers = self.data.servers.iter().enumerate();
        let servers =
            servers.map(|(at, server)| self.server(server, cx).when(at > 0, |this| this.pt_5()));
        let servers: Vec<_> = servers.collect();
        let (heading, about) = match servers.is_empty() {
            true => (
                "There is no build server here yet",
                "A build server is another computer that publishes releases. “rampe server invite” prints a link there. Paste it here to get its releases. A link to releases on GitHub goes here too.",
            ),
            false => (
                "Add another one",
                "“rampe server invite” prints the link on that computer. A link to releases on GitHub goes here too.",
            ),
        };
        let empty = self.form.link.read(cx).value().trim().is_empty();
        let add = v_flex()
            .w_full()
            .when(!servers.is_empty(), |this| this.pt_5())
            .gap_3()
            .child(described(heading, about, cx))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div().id("link").test_support().flex_1().min_w_0().child(
                            Input::new(&self.form.link)
                                .aria_label("Link of a build server or a repository"),
                        ),
                    )
                    .child(
                        Button::new("add")
                            .outline()
                            .label("Add…")
                            .disabled(empty)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.follow_pasted(window, cx);
                            })),
                    ),
            )
            .children(
                self.form
                    .link_problem
                    .clone()
                    .map(|p| wrong("link-problem", p, cx)),
            );
        v_flex().w_full().children(servers).child(add)
    }

    fn server(&self, server: &Server, cx: &mut Context<Self>) -> Div {
        let at = Where::Server(server.name.clone());
        let name = server.name.clone();
        let reach = settings::reach(server, self.now());
        let icon = match &server.answer {
            None => parts::busy(cx),
            Some(Ok(())) => {
                parts::icon(IconName::CircleCheck, cx.theme().primary).into_any_element()
            }
            Some(Err(_)) => {
                parts::icon(IconName::TriangleAlert, cx.theme().warning).into_any_element()
            }
        };
        let changed = name.clone();
        let reports = row(
            format!("Send reports of runs to {name}"),
            format!(
                "After a run of one of its releases {name} gets how it ended, the log, the files that the app left, and your note. Off: all of that stays on this computer."
            ),
            Switch::new(named(&at, "reports"))
                .checked(server.reports)
                .accessibility_label(format!("Send reports of runs to {name}"))
                .on_change(cx.listener(move |this, on: &bool, _, _| {
                    this.ask(Intent::SetReports(changed.clone(), *on));
                })),
            cx,
        );
        v_flex()
            .w_full()
            .gap_2()
            .child(self.head(&name, true, cx))
            .child(standing(named(&at, "reach"), icon, reach, cx))
            .child(
                v_flex()
                    .w_full()
                    .pt_1()
                    .gap_1()
                    .child(copied(&at, "address", "Address", &server.url, cx))
                    .children(keys(&at, &server.keys, cx)),
            )
            .child(reports)
            .children(self.data.source(&server.name).map(|s| self.building(s, cx)))
    }

    /// The name of a source, and what to press for another one or for none.
    fn head(&self, name: &Id, can_rename: bool, cx: &mut Context<Self>) -> Div {
        if self.form.renaming.as_ref() == Some(name) {
            return self.name_field(cx);
        }
        let at = Where::Server(name.clone());
        let (rename, forget) = (name.clone(), name.clone());
        h_flex()
            .w_full()
            .gap_1()
            .child(source_name(name.to_string()))
            .when(can_rename, |this| {
                this.child(
                    Button::new(named(&at, "rename"))
                        .ghost()
                        .small()
                        .label("Rename")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.start_renaming(rename.clone(), window, cx);
                        })),
                )
            })
            .child(
                Button::new(named(&at, "forget"))
                    .ghost()
                    .small()
                    .label("Remove…")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.forget(forget.clone(), window, cx);
                    })),
            )
    }

    // Other sources

    fn repository(&self, repository: &Repository, cx: &mut Context<Self>) -> Div {
        let at = Where::Server(repository.name.clone());
        let theme = cx.theme();
        let icon = match &repository.standing {
            _ if repository.looking => parts::busy(cx),
            Standing::Asking => parts::busy(cx),
            Standing::Answered(_) => {
                parts::icon(IconName::CircleCheck, theme.primary).into_any_element()
            }
            Standing::Rests(_) => {
                parts::icon(Lucide::Clock, theme.muted_foreground).into_any_element()
            }
            _ => parts::icon(IconName::TriangleAlert, theme.warning).into_any_element(),
        };
        let explain = repository.explain(self.now());
        let is_taken = repository.standing == Standing::NameTaken;
        let status = standing(named(&at, "repository"), icon, explain, cx);
        // Before the time that GitHub named nobody gets an answer.
        let looks = repository.looking
            || matches!(repository.standing, Standing::Asking | Standing::Rests(_));
        let wanted = repository.name.clone();
        let status = status.when(repository.counts(), |this| {
            this.child(
                Button::new(named(&at, "look-now"))
                    .ml_2()
                    .outline()
                    .small()
                    .label("Look now")
                    .disabled(looks)
                    .on_click(cx.listener(move |this, _, _, _| {
                        this.ask(Intent::LookNow(wanted.clone()));
                    })),
            )
        });
        let facts = repository.linked.as_ref().map(|linked| {
            let ids: Vec<_> = linked.keys.iter().map(|key| key.id()).collect();
            let place = linked.repository.as_str();
            v_flex()
                .w_full()
                .pt_1()
                .gap_1()
                .child(copied(&at, "repository", "On GitHub", place, cx))
                .children(keys(&at, &ids, cx))
        });
        let head = match is_taken {
            // What is pressed for that name is about the build server.
            true => h_flex()
                .w_full()
                .child(source_name(repository.name.to_string())),
            false => self.head(&repository.name, repository.linked.is_some(), cx),
        };
        let about = v_flex()
            .w_full()
            .gap_2()
            .child(head)
            .child(status)
            .children(facts);
        let linked = repository.linked.as_ref().filter(|_| repository.counts());
        let Some(linked) = linked else {
            return about;
        };
        let building = self.data.source(&repository.name);
        let reports = "How it ended, the log and your note stay on this computer. A repository has no place for them.";
        about
            .child(self.token(repository, linked, cx))
            .child(row("Reports of runs", reports, div(), cx))
            .children(building.map(|source| self.building(source, cx)))
    }

    /// Whether there is a token, and the field for one while somebody gives it.
    fn token(
        &self,
        repository: &Repository,
        linked: &LinkedRepository,
        cx: &mut Context<Self>,
    ) -> Div {
        let at = Where::Server(repository.name.clone());
        let title = "Token for a private repository";
        let state = repository.about_token(self.now());
        let field = self.form.token.as_ref();
        if let Some(field) = field.filter(|field| field.linked.is_same_repository(linked)) {
            let advice = repository.advice.as_ref();
            return self.token_field(field, title, advice, cx);
        }
        let has_one = repository.token.is_some();
        let (linked, name) = (linked.clone(), repository.name.clone());
        let buttons = h_flex()
            .gap_1()
            .child(
                Button::new(named(&at, "set-token"))
                    .outline()
                    .small()
                    .label(match has_one {
                        true => "Replace…",
                        false => "Set…",
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_token(linked.clone(), window, cx);
                    })),
            )
            .when(has_one, |this| {
                this.child(
                    Button::new(named(&at, "remove-token"))
                        .ghost()
                        .small()
                        .label("Remove…")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.remove_token(name.clone(), window, cx);
                        })),
                )
            });
        setting(cx)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(title)
                    .child(said(named(&at, "token-state"), state, cx)),
            )
            .child(div().flex_none().pt(px(1.)).child(buttons))
    }

    fn token_field(
        &self,
        field: &TokenField,
        title: &'static str,
        advice: Option<&Advice>,
        cx: &mut Context<Self>,
    ) -> Div {
        let this = cx.weak_entity();
        let empty = field.input.read(cx).text().len() == 0;
        let paste = Input::new(&field.input)
            .aria_label(title)
            // A field of one line makes spaces of several, and leaves out tabs without a word. So
            // what isn't a token is refused before it gets there.
            .on_paste(move |clipboard, _, cx| {
                let text = clipboard.text().unwrap_or_default();
                let problem = Secret::read(&text).err();
                let is_bad = problem.is_some();
                let _ = this.update(cx, |this, cx| {
                    if let Some(field) = &mut this.form.token {
                        field.problem = problem;
                    }
                    cx.notify();
                });
                is_bad
            });
        let about = |text: &str, cx: &App| muted(text.to_owned(), cx).text_size(px(13.));
        let page = advice.and_then(|advice| advice.page.clone());
        let note = match (&field.problem, &field.warning) {
            (Some(problem), _) => Some(wrong("token-problem", problem.clone(), cx)),
            (None, Some(warning)) => Some(said("token-warning", warning.clone(), cx)),
            (None, None) => None,
        };
        let page = page.map(|page| {
            div().text_size(px(13.)).child(
                WebLink::new("token-page")
                    .href(page)
                    .child("Make one on GitHub"),
            )
        });
        v_flex()
            .w_full()
            .gap_3()
            .py_4()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(title)
                    .children(advice.map(|advice| about(advice.which, cx)))
                    .children(page),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .id("token")
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .child(paste),
                    )
                    .child(
                        Button::new("save-token")
                            .outline()
                            .label("Set")
                            .disabled(empty)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_token(window, cx);
                            })),
                    )
                    .child(
                        Button::new("cancel-token")
                            .ghost()
                            .label("Cancel")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_token(window, cx)),
                            ),
                    ),
            )
            .children(note)
            .children(advice.map(|advice| about(&advice.kept, cx)))
    }

    /// What was published on this computer. There is only one thing to decide about it.
    fn published_here(&self, source: &Source, cx: &mut Context<Self>) -> Div {
        v_flex()
            .w_full()
            .gap_1()
            .child(source_name("Published on this computer"))
            .child(self.building(source, cx))
    }

    /// Whether releases of a source may be built here. Switching it on asks first.
    fn building(&self, source: &Source, cx: &mut Context<Self>) -> Div {
        let name = source.name.clone();
        let title = "Build from source on this computer";
        let label = format!(
            "Build releases {} from source on this computer",
            source.whose()
        );
        row(
            title,
            source.about_building(),
            Switch::new(SharedString::from(format!("building-{name}")))
                .checked(source.building)
                .disabled(!source.building && source.question.is_none())
                .accessibility_label(label)
                .on_change(cx.listener(move |this, on: &bool, window, cx| match on {
                    true => this.allow_building(&name, window, cx),
                    false => this.ask(Intent::ForbidBuilding(name.clone())),
                })),
            cx,
        )
    }

    fn name_field(&self, cx: &mut Context<Self>) -> Div {
        v_flex()
            .w_full()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .id("name")
                            .test_support()
                            .flex_1()
                            .child(Input::new(&self.form.name).aria_label("Name on this computer")),
                    )
                    .child(
                        Button::new("save-name")
                            .outline()
                            .label("Rename")
                            .on_click(cx.listener(|this, _, window, cx| this.rename(window, cx))),
                    )
                    .child(Button::new("cancel-name").ghost().label("Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.stop_renaming(window, cx)),
                    )),
            )
            .child(match &self.form.name_problem {
                Some(problem) => wrong("name-problem", problem.clone(), cx),
                None => muted(
                    "Only this computer calls it so. Releases and runs stay with it.",
                    cx,
                )
                .text_size(px(13.))
                .into_any_element(),
            })
    }

    // Apps

    fn apps(&self, cx: &mut Context<Self>) -> Div {
        let sources = self.data.followed();
        let several = sources.len() > 1;
        let about = "Rampe can download releases before you ask for them, so that you can play without waiting. It does that only while this window is open and nothing is running, and never starts one by itself.\n“rampe sync --prepare” does it once without the window.";
        let mut page = v_flex().w_full().child(muted(about, cx));
        for (source, preparing) in sources {
            let at = Where::Server(source.clone());
            let apps = settings::apps(source, preparing, self.data.releases());
            let later = match several {
                true => format!("Apps that {source} gets later"),
                false => "Apps that appear later".into(),
            };
            let about = match apps.is_empty() {
                true => "There are none yet. This is what they start with.",
                false => "What they start with. It changes nothing for those above.",
            };
            for app in apps {
                page = page.child(self.app(source, &at, app, several, cx));
            }
            let name = source.clone();
            let id = named(&at, "prepare-new");
            page = page.child(row(
                later.clone(),
                about,
                choice(id, later, preparing.new_apps, cx, move |this, what| {
                    this.ask(Intent::PrepareNewApps(name.clone(), what));
                }),
                cx,
            ));
        }
        page
    }

    fn app(
        &self,
        source: &Id,
        at: &Where,
        app: KnownApp,
        several: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let title = match several {
            true => format!("{} from {source}", app.name),
            false => app.name.clone(),
        };
        let (name, id) = (source.clone(), app.id.clone());
        let control = choice(
            named(at, &format!("prepare-{}", app.id)),
            title.clone(),
            app.prepare,
            cx,
            move |this, what| this.ask(Intent::Prepare(name.clone(), id.clone(), what)),
        );
        row(title, app.explain(), control, cx)
    }

    // Cleanup

    fn cleanup_settings(&self, place: &Place, cx: &mut Context<Self>) -> Div {
        let kept = match &place.kept {
            None => {
                return v_flex().child(muted(format!("Asking {}.", place.name), cx));
            }
            Some(Err(reason)) => {
                return v_flex().child(muted(reason.clone(), cx));
            }
            Some(Ok(kept)) => kept,
        };
        let not_here = match kept.changing {
            Changing::Allowed => return self.changeable(place, kept, cx),
            Changing::NotAllowed => format!(
                "{} doesn't let launchers change its cleanup. That is “remote_policy” in its server.toml.",
                place.name
            ),
            Changing::TooOld => format!(
                "The Rampe on {} is too old to be set from here. Update it there first.",
                place.name
            ),
        };
        let when = match kept.settings.automatic {
            true => "It cleans up by itself.",
            false => "It cleans up only when somebody asks for it.",
        };
        let text = format!("{} {when}", settings::policy(&kept.settings));
        // It was allowed when somebody changed it here.
        let failed = match &place.saving {
            Some(Saving::Failed(reason)) if self.form.changed.contains(&place.at) => {
                let text = format!("That wasn't saved. {reason}");
                Some(wrong(named(&place.at, "saving"), text, cx))
            }
            _ => None,
        };
        v_flex()
            .w_full()
            .gap_2()
            .child(text)
            .children(failed)
            .child(
                muted(not_here.clone(), cx)
                    .id(named(&place.at, "read-only"))
                    .role(Role::Status)
                    .aria_label(not_here)
                    .test_support()
                    .text_size(px(13.)),
            )
            .child(self.dry_run(place, kept, cx))
    }

    fn changeable(&self, place: &Place, kept: &Kept, cx: &mut Context<Self>) -> Div {
        let at = &place.at;
        let mut words = h_flex().w_full().flex_wrap().gap_x_1().gap_y_2();
        let mut problem = None;
        for number in Number::ALL {
            let Some(field) = self.form.fields.get(&(at.clone(), number)) else {
                continue;
            };
            let (before, after) = number.words();
            let wrong = field.problem.is_some();
            problem = problem.or(field.problem);
            words = words
                .children(before.split(' '))
                .child(
                    div()
                        .id(named(at, number.id()))
                        .test_support()
                        .w(px(64.))
                        .mx_1()
                        .child(
                            Input::new(&field.input)
                                .small()
                                .aria_label(format!("{before} … {after}"))
                                .when(wrong, |this| this.border_color(cx.theme().danger)),
                        ),
                )
                .children(after.split(' '));
        }
        let changed = self.form.changed.contains(at);
        let failed = self.form.has_failed(at);
        let state = match (problem, &place.saving, &place.outdated) {
            (Some(problem), ..) => Err(problem.to_owned()),
            (None, Some(Saving::Failed(reason)), _) if failed => {
                Err(format!("That wasn't saved. {reason}"))
            }
            (None, Some(Saving::Now), _) => Ok("Saving.".to_owned()),
            (None, _, Some(reason)) => Ok(format!("{reason} This is how it was before.")),
            (None, Some(Saving::Saved), _) if changed => Ok("Saved.".into()),
            _ => Ok("Pinned releases always stay. Runs don't count towards the size.".into()),
        };
        let state = match state {
            Ok(text) => said(named(at, "saving"), text, cx),
            Err(text) => wrong(named(at, "saving"), text, cx),
        };
        let again = at.clone();
        let can_retry = failed && problem.is_none() && place.saving != Some(Saving::Now);
        let again = can_retry.then(|| {
            Button::new(named(at, "save-again"))
                .outline()
                .small()
                .label("Try again")
                .on_click(cx.listener(move |this, _, _, cx| this.save_again(&again, cx)))
        });
        let state = h_flex()
            .w_full()
            .items_start()
            .gap_4()
            .child(div().flex_1().min_w_0().child(state))
            .children(again);
        let automatic = self.form.automatic.get(at).copied();
        let automatic = automatic.unwrap_or(kept.settings.automatic);
        let pressed = at.clone();
        v_flex()
            .w_full()
            .child(v_flex().w_full().gap_2().child(words).child(state))
            .child(row(
                "Clean up automatically",
                settings::when_automatic(at),
                Switch::new(named(at, "automatic"))
                    .checked(automatic)
                    .accessibility_label("Clean up automatically")
                    .on_change(cx.listener(move |this, on: &bool, _, cx| {
                        this.form.automatic.insert(pressed.clone(), *on);
                        this.form.automatic_failed.remove(&pressed);
                        this.change_policy(pressed.clone(), PolicyChange::Automatic(*on));
                        cx.notify();
                    })),
                cx,
            ))
            .child(self.dry_run(place, kept, cx))
    }

    /// What these numbers mean right now.
    fn dry_run(&self, place: &Place, kept: &Kept, cx: &mut Context<Self>) -> Div {
        let text = kept.cleanup.explain();
        h_flex()
            .w_full()
            .pt_4()
            .gap_4()
            .items_start()
            .child(
                div()
                    .id(named(&place.at, "dry-run"))
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .child(text),
            )
            .child(
                Button::new(named(&place.at, "to-storage"))
                    .outline()
                    .small()
                    .label("Show in Storage")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.go(Section::Storage, window, cx);
                    })),
            )
    }

    // This launcher

    fn about(&self, cx: &mut Context<Self>) -> Div {
        let here = self.data.storage.iter().find(|p| p.at == Where::Here);
        let store = match (&self.data.library, here) {
            (Library::Missing(path), _) => path.display().to_string(),
            (_, Some(place)) => place.location.clone(),
            _ => String::new(),
        };
        let there = here.is_some();
        let folder = std::path::PathBuf::from(&store);
        let version = match self.version.is_empty() {
            true => "Unknown".into(),
            false => self.version.clone(),
        };
        let links = match cfg!(target_os = "macos") {
            true => "Links that start with it open in this window.",
            false => "“rampe 'rampe://…'” opens such a link in this window.",
        };
        v_flex()
            .w_full()
            .gap_2()
            .child(fact(
                "Version",
                div()
                    .id("this-version")
                    .role(Role::Label)
                    .aria_label(version.clone())
                    .test_support()
                    .child(version),
                cx,
            ))
            .child(fact(
                "Store",
                h_flex()
                    .gap_1()
                    .child(mono(store.clone(), cx).min_w_0())
                    .child(
                        Clipboard::new("copy-store")
                            .xsmall()
                            .tooltip("Copy")
                            .value(store),
                    )
                    .when(there, |this| {
                        this.child(
                            Button::new("show-store")
                                .ghost()
                                .xsmall()
                                .label("Show in folder")
                                .on_click(move |_, _, cx| cx.reveal_path(&folder)),
                        )
                    }),
                cx,
            ))
            .child(fact(
                "Links",
                h_flex()
                    .flex_wrap()
                    .gap_x_2()
                    .child(mono("rampe://", cx))
                    .child(muted(links, cx)),
                cx,
            ))
    }
}

/// What something is, and below it what it does.
pub(super) fn described(title: impl Into<SharedString>, about: impl AsRef<str>, cx: &App) -> Div {
    v_flex()
        .w_full()
        .gap_0p5()
        .child(div().child(title.into()))
        .child(muted(settings::unbroken(about.as_ref()), cx).text_size(px(13.)))
}

/// How a source calls itself here, above what is known of it.
fn source_name(name: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .font_weight(FontWeight::MEDIUM)
        .child(name.into())
}

/// Whether a source answers, in words that say what is wrong if it doesn't.
pub(super) fn standing(id: SharedString, icon: AnyElement, text: String, cx: &App) -> Div {
    h_flex()
        .w_full()
        .items_start()
        .gap_2()
        .child(div().flex_none().pt(px(3.)).child(icon))
        .child(
            muted(settings::unbroken(&text), cx)
                .id(id)
                .role(Role::Status)
                .aria_label(text)
                .test_support()
                .flex_1()
                .min_w_0(),
        )
}

/// A fact about a source that somebody may want to have elsewhere.
fn copied(at: &Where, id: &str, what: &'static str, text: &str, cx: &App) -> Div {
    let value = h_flex()
        .gap_1()
        .child(mono(text.to_owned(), cx).min_w_0())
        .child(
            Clipboard::new(named(at, &format!("copy-{id}")))
                .xsmall()
                .tooltip("Copy")
                .value(text.to_owned()),
        );
    fact(what, value, cx)
}

/// The fingerprints of its keys.
fn keys(at: &Where, keys: &[String], cx: &App) -> Vec<Div> {
    let keys = keys.iter().enumerate();
    keys.map(|(n, key)| copied(at, &format!("key-{n}"), "Key", key, cx))
        .collect()
}

/// The frame of a setting.
fn setting(cx: &App) -> Div {
    h_flex()
        .w_full()
        .items_start()
        .gap_8()
        .py_4()
        .border_b_1()
        .border_color(cx.theme().border)
}

/// A setting: what it is, what it does, and what to press for it.
pub(super) fn row(
    title: impl Into<SharedString>,
    about: impl AsRef<str>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    setting(cx)
        .child(described(title, about, cx).flex_1().min_w_0())
        .child(div().flex_none().pt(px(1.)).child(control))
}

/// One of the three ways to prepare something.
fn choice(
    id: SharedString,
    label: String,
    now: Preparation,
    cx: &mut Context<Launcher>,
    pick: impl Fn(&mut Launcher, Preparation) + 'static,
) -> RadioGroup {
    let radios = PREPARATIONS.iter().enumerate().map(|(at, (_, name))| {
        Radio::new((id.clone(), at))
            .label(*name)
            .accessibility_label(format!("{label}: {name}"))
    });
    let radios: Vec<_> = radios.collect();
    RadioGroup::horizontal(SharedString::from(format!("{id}-choice")))
        .gap_x_4()
        .children(radios)
        .selected_index(PREPARATIONS.iter().position(|(what, _)| *what == now))
        .on_change(cx.listener(move |this, at: &usize, _, _| pick(this, PREPARATIONS[*at].0)))
}

fn said(id: impl Into<SharedString>, text: String, cx: &App) -> AnyElement {
    muted(text.clone(), cx)
        .id(id.into())
        .role(Role::Status)
        .aria_label(text)
        .test_support()
        .text_size(px(13.))
        .into_any_element()
}

/// What is wrong with something that was typed, right below it.
fn wrong(id: impl Into<SharedString>, text: String, cx: &App) -> AnyElement {
    div()
        .id(id.into())
        .role(Role::Status)
        .aria_label(text.clone())
        .test_support()
        .text_size(px(13.))
        .text_color(cx.theme().danger)
        .child(text)
        .into_any_element()
}
