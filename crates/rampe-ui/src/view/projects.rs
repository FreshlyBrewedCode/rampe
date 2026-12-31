//! Projects: the list of their branches, the page of a project, and the one for adding one.

mod branch;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::{
    AnyElement, App, Context, Div, ElementId, Entity, Focusable, FontWeight, Role, ScrollHandle,
    ScrollStrategy, SharedString, Subscription, Task, TestSupportExt, Window,
    assets::IconName as Lucide,
    component::{
        ActiveTheme, Disableable, Icon, IconName, Sizable, VirtualListScrollHandle, WindowExt,
        button::{Button, ButtonVariants},
        clipboard::Clipboard,
        h_flex,
        input::{Input, InputEvent, InputState, TextareaState},
        scroll::ScrollableElement,
        switch::Switch,
        tooltip::Tooltip,
        v_flex, v_virtual_list,
    },
    div,
    prelude::*,
    px, size,
};
use rampe_core::model::Id;
use rampe_core::project::Address;

pub(super) use self::branch::{SHOW_FOLDER, remarks};
use super::parts::{self, Question, fact, mono, muted, part, status};
use super::{AT_IT, Launcher, Section, settings};
use crate::model::{self, Intent, Notice};
use crate::project::{self, Advice, At, Branch, Do, Leaving, Problem, Project, Removable};

/// Typed words that nobody goes on with for this long are kept for the next window.
const WORDS_REST: Duration = Duration::from_secs(1);

const PROJECT_HEIGHT: f32 = 36.;
const BRANCH_HEIGHT: f32 = 50.;

/// What the page on the right is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    Branch(At),
    Project(Id),
    Add,
}

/// A line of the list.
enum Line {
    Project(Id),
    Branch(At),
    /// The way to the branches of a project that have no folder here, and how many those are.
    Others(Id, usize),
}

/// What belongs to looking at projects.
pub(super) struct Board {
    pick: Option<Pick>,
    pub search: Entity<InputState>,
    address: Entity<InputState>,
    address_problem: Option<String>,
    /// What the changes of a branch are about, before they are sent.
    words: Entity<TextareaState>,
    /// The branch that the words in the editor are about.
    words_of: Option<At>,
    /// What was typed and isn't sent.
    drafts: BTreeMap<At, String>,
    /// The same as it is on the disk, for each branch with a folder.
    kept: BTreeMap<At, String>,
    /// Keeps the drafts when nobody types any more.
    keep_later: Task<()>,
    /// The words that somebody has sent, and how many had gone into a commit before.
    sending: BTreeMap<At, (String, u64)>,
    lines: Vec<Line>,
    scroll: VirtualListScrollHandle,
    /// Projects whose other branches are listed too.
    others: BTreeSet<Id>,
    /// The branch whose changed files are all listed.
    all_files: Option<At>,
    /// The branch where somebody wants to see what was discarded.
    discarded: Option<At>,
    /// What somebody brings back that has words, until it is in the folder again.
    returning: BTreeMap<At, (Id, String)>,
    /// The branch whose log somebody wants to see, or doesn't: it shows by itself after an error.
    log: Option<(At, bool)>,
    log_scroll: ScrollHandle,
    /// The branch whose log the engine was asked for last.
    log_of: Option<At>,
    /// How often each program has ended, as far as this page has dealt with it.
    ended: BTreeMap<At, u64>,
    /// Branches that somebody may want to send from, and that were left for later.
    later: BTreeSet<At>,
    /// Switches that were pressed, until the data has it.
    pressed: BTreeMap<Id, bool>,
    _subscriptions: Vec<Subscription>,
}

impl Board {
    pub fn new(window: &mut Window, cx: &mut Context<Launcher>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a branch"));
        let address = cx.new(|cx| {
            InputState::new(window, cx).placeholder("https://github.com/somebody/game.git")
        });
        let words = cx.new(|cx| TextareaState::new(window, cx).placeholder("What is this about?"));
        let subscriptions = vec![
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.arrange_projects(cx);
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &address,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        this.board.address_problem = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.offer_project(window, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &words,
                window,
                |this, words, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        let text = words.read(cx).value().to_string();
                        if let Some(at) = this.board.words_of.clone() {
                            match text.trim().is_empty() {
                                true => drop(this.board.drafts.remove(&at)),
                                false => drop(this.board.drafts.insert(at, text)),
                            }
                            this.keep_words_later(cx);
                        }
                    }
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => {
                        if let Some(at) = this.board.words_of.clone() {
                            this.send_changes(&at, false, window, cx);
                        }
                    }
                    _ => {}
                },
            ),
        ];
        Board {
            pick: None,
            search,
            address,
            address_problem: None,
            words,
            words_of: None,
            drafts: BTreeMap::new(),
            kept: BTreeMap::new(),
            keep_later: Task::ready(()),
            sending: BTreeMap::new(),
            lines: Vec::new(),
            scroll: VirtualListScrollHandle::new(),
            others: BTreeSet::new(),
            all_files: None,
            discarded: None,
            returning: BTreeMap::new(),
            log: None,
            log_scroll: ScrollHandle::new(),
            log_of: None,
            ended: BTreeMap::new(),
            later: BTreeSet::new(),
            pressed: BTreeMap::new(),
            _subscriptions: subscriptions,
        }
    }

    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.search.focus_handle(cx).is_focused(window)
            || self.address.focus_handle(cx).is_focused(window)
            || self.words.focus_handle(cx).is_focused(window)
    }
}

impl Launcher {
    pub fn selected_branch(&self) -> Option<&Pick> {
        self.board.pick.as_ref()
    }

    /// The branch whose folder the page on the screen is about: its own page, or that of one of
    /// its releases.
    fn branch_on_page(&self) -> Option<&Branch> {
        match (self.section, &self.board.pick) {
            (Section::Projects, Some(Pick::Branch(at))) => self.data.projects.branch(at),
            (Section::Releases, _) => {
                let release = self.data.release(self.release.as_ref()?)?;
                self.data.folder_of(release)
            }
            _ => None,
        }
    }

    pub(super) fn do_project(&self, what: Do) {
        self.ask(Intent::Project(what));
    }

    // What comes from outside

    /// Before new data takes the place of the old.
    pub(super) fn compare_projects(
        &mut self,
        data: &model::Snapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (old, new) = (&self.data.projects, &data.projects);
        let log = |data: &project::Projects| data.log.as_ref().map(|(at, _)| at.clone());
        let scroll = &self.board.log_scroll;
        let is_at_end = scroll.offset().y + scroll.max_offset().y <= px(8.);
        if old.log != new.log && (is_at_end || log(old) != log(new)) {
            scroll.scroll_to_bottom();
        }
        let mut notices = Vec::new();
        for branch in new.branches() {
            let before = old.branch(&branch.at);
            let problem = branch.problem.as_ref();
            let is_new = problem.is_some() && before.is_none_or(|b| b.problem != branch.problem);
            let is_shown = match self.section {
                Section::Projects => self.board.pick == Some(Pick::Branch(branch.at.clone())),
                Section::Releases => {
                    let release = self.release.as_ref().and_then(|id| data.release(id));
                    release.is_some_and(|release| {
                        data.branch_of(release).is_some_and(|b| b.at == branch.at)
                            && data.shows_problem(release, branch)
                    })
                }
                _ => false,
            };
            if is_new && !is_shown {
                let title = branch.title();
                notices.push(match problem {
                    Some(Problem::Failed { heading, .. }) => {
                        format!("“{title}”: {heading}. Its page says why.")
                    }
                    Some(Problem::Ended { heading }) => {
                        format!("“{title}”: {heading}.")
                    }
                    Some(Problem::Unfit { .. }) => format!(
                        "“{title}”: what was set aside doesn't fit any more, and nothing was touched. Its page says what now."
                    ),
                    _ => format!(
                        "“{title}”: the new commits don't fit your changes. Its page says what now."
                    ),
                });
            }
        }
        let on_add =
            self.section == Section::Projects && matches!(self.board.pick, Some(Pick::Add) | None);
        if let Some(not_added) = &new.not_added
            && old.not_added.is_none()
            && !on_add
            && !self.is_waiting_for(&not_added.url, data)
        {
            notices.push(format!(
                "{} wasn't added. {}",
                not_added.url, not_added.reason
            ));
        }
        // Whoever added one wants to see it.
        if let Some(adding) = &old.adding
            && new.adding.is_none()
            && new.project(&adding.name).is_some()
        {
            self.board
                .address
                .update(cx, |input, cx| input.set_value("", window, cx));
            match on_add {
                true => self.board.pick = Some(Pick::Project(adding.name.clone())),
                // Its button is there now.
                false if self.is_waiting_for(&adding.url, data) => {}
                false => {
                    let text = format!("{} is added.", adding.name);
                    self.tell(Notice { text, bad: false }, window, cx);
                }
            }
        }
        if !self.closing {
            for text in notices {
                self.tell(Notice { text, bad: true }, window, cx);
            }
        }
    }

    /// After new data has come.
    pub(super) fn sync_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let projects = &self.data.projects;
        let board = &mut self.board;
        // They go with the folder. One that can't be read right now is still there.
        let is_there = |at: &At| projects.branch(at).is_none_or(|b| b.here.is_some());
        board.drafts.retain(|at, _| is_there(at));
        board.kept.retain(|at, _| is_there(at));
        for branch in projects.branches() {
            // From the window before this one. After that, this one knows better.
            if let Some(here) = &branch.here
                && !board.kept.contains_key(&branch.at)
            {
                let draft = here.draft.clone().unwrap_or_default();
                if !draft.is_empty() {
                    board.drafts.insert(branch.at.clone(), draft.clone());
                }
                board.kept.insert(branch.at.clone(), draft);
            }
        }
        // What was committed has its words. If it wasn't, they stay for another attempt.
        let (drafts, kept) = (&mut board.drafts, &mut board.kept);
        board.sending.retain(|at, (words, said)| {
            let went = projects
                .branch(at)
                .is_some_and(|branch| branch.said > *said);
            if went && drafts.get(at) == Some(words) {
                drafts.remove(at);
                kept.insert(at.clone(), String::new());
            }
            !went && is_there(at)
        });
        // Its words come back with it, if nobody has typed others.
        let mut is_back = false;
        board.returning.retain(|at, (id, words)| {
            let here = projects.branch(at).and_then(|b| b.here.as_ref());
            let Some(here) = here else {
                return is_there(at);
            };
            if here.tree.aside.iter().any(|aside| aside.id == *id) {
                return true;
            }
            if !here.tree.changed.is_empty() && !board.drafts.contains_key(at) {
                board.drafts.insert(at.clone(), std::mem::take(words));
                is_back = true;
            }
            false
        });
        board
            .pressed
            .retain(|name, _| projects.project(name).is_some_and(|p| p.busy));
        let is_unsent = |at: &At| projects.branch(at).is_some_and(Branch::is_unsent);
        board.later.retain(is_unsent);

        let mut ended = Vec::new();
        for branch in projects.branches() {
            let known = board.ended.insert(branch.at.clone(), branch.ended);
            let auto = projects.project(&branch.at.project).is_some_and(|p| p.auto);
            if branch.ended > known.unwrap_or_default() && branch.is_unsent() && !auto {
                ended.push(branch.at.clone());
            }
        }
        if is_back {
            self.keep_words_later(cx);
        }
        self.follow_program();
        self.sync_words(window, cx);
        for at in ended {
            self.ask_for_words(at, window, cx);
        }
    }

    /// Works out the lines of the list, and picks something if nothing is.
    pub(super) fn arrange_projects(&mut self, cx: &Context<Self>) {
        let query = self.board.search.read(cx).value().to_string();
        let projects = &self.data.projects;
        let mut lines = Vec::new();
        for project in &projects.all {
            let with_others = self.board.others.contains(&project.name);
            let picked = match &self.board.pick {
                Some(Pick::Branch(at)) if at.project == project.name => Some(&*at.branch),
                _ => None,
            };
            let (branches, others) = project.listed(&query, with_others, picked);
            if branches.is_empty() && !query.trim().is_empty() {
                continue;
            }
            lines.push(Line::Project(project.name.clone()));
            lines.extend(branches.into_iter().map(|b| Line::Branch(b.at.clone())));
            if others > 0 {
                lines.push(Line::Others(project.name.clone(), others));
            }
        }
        self.board.lines = lines;
        let is_there = match &self.board.pick {
            Some(Pick::Branch(at)) => projects.branch(at).is_some(),
            Some(Pick::Project(name)) => projects.project(name).is_some(),
            Some(Pick::Add) => true,
            None => false,
        };
        if !is_there {
            let same = |project: &&Project| match &self.board.pick {
                Some(Pick::Branch(at)) => at.project == project.name,
                _ => false,
            };
            // Those with a folder are first.
            let first = |project: &Project| {
                let first = project.branches.first().filter(|b| b.here.is_some())?;
                Some(Pick::Branch(first.at.clone()))
            };
            let page = |project: &Project| Pick::Project(project.name.clone());
            let same = projects.all.iter().find(same);
            let same = same.map(|project| first(project).unwrap_or_else(|| page(project)));
            let same = same.or_else(|| projects.all.iter().find_map(first));
            self.board.pick = same.or_else(|| projects.all.first().map(page));
        }
    }

    // Moving around

    pub fn show_pick(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let line = self
            .board
            .lines
            .iter()
            .position(|line| match (line, &pick) {
                (Line::Branch(at), Pick::Branch(picked)) => at == picked,
                (Line::Project(name), Pick::Project(picked)) => name == picked,
                _ => false,
            });
        if let Some(line) = line {
            self.board
                .scroll
                .scroll_to_item(line, ScrollStrategy::Nearest);
        }
        self.board.pick = Some(pick);
        self.go(Section::Projects, window, cx);
    }

    pub(super) fn step_branch(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let lines = self.board.lines.iter();
        let all: Vec<_> = lines
            .filter_map(|line| match line {
                Line::Branch(at) => Some(Pick::Branch(at.clone())),
                _ => None,
            })
            .collect();
        if let Some(pick) = super::next(&all, self.board.pick.as_ref(), by) {
            self.show_pick(pick, window, cx);
        }
    }

    /// Only what is on the screen is worth reading again and again.
    pub(super) fn follow_program(&mut self) {
        let shown = self
            .branch_on_page()
            .filter(|branch| self.shows_log(branch));
        let shown = shown.map(|branch| branch.at.clone());
        if self.board.log_of != shown {
            self.board.log_of.clone_from(&shown);
            self.do_project(Do::ShowLog(shown));
        }
    }

    pub(super) fn show_log_of(&mut self, at: At, wanted: bool, cx: &mut Context<Self>) {
        self.board.log = Some((at, wanted));
        self.follow_program();
        cx.notify();
    }

    /// Whoever opens something again is done with what the last one printed.
    pub(super) fn forget_log(&mut self) {
        self.board.log = None;
    }

    pub(super) fn shows_log(&self, branch: &Branch) -> bool {
        let has_one = branch.here.as_ref().is_some_and(|h| h.tree.log.is_some());
        let wanted = match &self.board.log {
            Some((at, wanted)) if *at == branch.at => *wanted,
            _ => matches!(branch.problem, Some(Problem::Ended { .. })),
        };
        has_one && wanted
    }

    // The words

    /// A crash loses what was typed since the last pause.
    fn keep_words_later(&mut self, cx: &mut Context<Self>) {
        self.board.keep_later = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(WORDS_REST).await;
            let _ = this.update(cx, |this, _| this.keep_words());
        });
    }

    fn keep_words(&mut self) {
        for what in self.unkept_words() {
            if let Do::KeepWords(at, words) = &what {
                self.board.kept.insert(at.clone(), words.clone());
            }
            self.do_project(what);
        }
    }

    /// What isn't on the disk as it was typed.
    pub(super) fn unkept_words(&self) -> Vec<Do> {
        let board = &self.board;
        let words = board.kept.iter().map(|(at, kept)| {
            let typed = board.drafts.get(at).map_or("", String::as_str);
            (at, kept, typed)
        });
        words
            .filter(|(_, kept, typed)| kept != typed)
            .map(|(at, _, typed)| Do::KeepWords(at.clone(), typed.to_owned()))
            .collect()
    }

    /// The branch whose page has a field for words now.
    fn branch_for_words(&self) -> Option<&At> {
        let branch = self.branch_on_page()?;
        let project = self.data.projects.project(&branch.at.project)?;
        (has_field(branch) && !project.auto).then_some(&branch.at)
    }

    /// Puts the right words into the editor, without losing what is being typed.
    pub(super) fn sync_words(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.branch_for_words().cloned();
        let focused = self.board.words.focus_handle(cx).is_focused(window);
        if at != self.board.words_of && focused {
            // Whoever goes on typing doesn't mean this one.
            self.rows_focus.focus(window, cx);
        }
        let draft = at.as_ref().and_then(|at| self.board.drafts.get(at));
        let text = draft.cloned().unwrap_or_default();
        self.board.words_of = at;
        let words = self.board.words.clone();
        if words.read(cx).value() != text.as_str() {
            words.update(cx, |words, cx| words.set_value(text, window, cx));
        }
    }

    /// Shows a branch whose program has just ended, if there is something to send. By the same rules
    /// as for the note of a run: nobody loses the page or the keyboard.
    fn ask_for_words(&mut self, at: At, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        match self.is_busy(window, cx) {
            false => self.show_words(at, window, cx),
            true if self.branch_on_page().is_some_and(|b| b.at == at) => {}
            true => {
                self.board.later.insert(at);
            }
        }
    }

    pub(super) fn show_words(&mut self, at: At, window: &mut Window, cx: &mut Context<Self>) {
        self.board.later.remove(&at);
        self.show_folder(&at, window, cx);
        if self.board.words_of.as_ref() == Some(&at) {
            self.board.words.focus_handle(cx).focus(window, cx);
        }
    }

    /// Shows what somebody changed in a folder: on the page of the release that they have opened,
    /// or of the one that it is at, and otherwise on that of the branch. Whoever sees it already
    /// stays where they are.
    fn show_folder(&mut self, at: &At, window: &mut Window, cx: &mut Context<Self>) {
        if self.branch_on_page().is_some_and(|branch| branch.at == *at) {
            return;
        }
        // A filter that somebody typed stays, as for a run.
        let release = self.data.release_for(at).map(|r| r.id.clone());
        let release = release.filter(|id| {
            let filtered = !self.search.read(cx).value().trim().is_empty();
            !filtered || self.rows.iter().any(|row| self.is_row(row, id))
        });
        match release {
            Some(id) => self.show_release(id, window, cx),
            None => self.show_pick(Pick::Branch(at.clone()), window, cx),
        }
    }

    /// The way to a branch whose program ended while somebody was doing something else.
    pub(super) fn later_branch(&self) -> Option<(String, At)> {
        let at = self.board.later.first()?;
        let more = match self.board.later.len() - 1 {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        let branch = self.data.projects.branch(at);
        let title = branch.map_or(&*at.branch, Branch::title);
        Some((format!("{title}{more} changed, not sent"), at.clone()))
    }

    // Doing

    /// Somebody turns to a program that they open. What it leaves is asked for when it ends.
    pub(super) fn open_branch(
        &mut self,
        at: At,
        anyway: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The button may be older than the data.
        let branch = self.data.projects.branch(&at);
        if branch.is_some_and(|b| b.work.is_none() && !b.is_running()) {
            self.forget_log();
            self.turn_to_app(window, cx);
            self.do_project(Do::Open { at, anyway });
        }
    }

    /// What was typed about the changes of a branch, for whatever they go into now.
    fn words_for(&self, at: &At) -> String {
        // Where changes go by themselves there is no field, and nobody would see what goes along.
        let project = self.data.projects.project(&at.project);
        match project.is_some_and(|p| p.auto) {
            true => String::new(),
            false => self.board.drafts.get(at).cloned().unwrap_or_default(),
        }
    }

    /// The same, and they are gone from the field once they are in a commit.
    fn hand_over_words(&mut self, at: &At) -> String {
        let words = self.words_for(at);
        let said = self.data.projects.branch(at).map_or(0, |b| b.said);
        self.keep_words();
        self.board.sending.insert(at.clone(), (words.clone(), said));
        words.trim().to_owned()
    }

    /// The same if something is in the way that is set aside for it.
    pub(super) fn words_to_set_aside(&mut self, at: &At) -> String {
        let here = self.data.projects.branch(at).and_then(|b| b.here.as_ref());
        match here.is_some_and(|here| !here.tree.changed.is_empty()) {
            true => self.hand_over_words(at),
            false => String::new(),
        }
    }

    /// Whether the files in the folder of a branch can be changed. The button may be older than
    /// the data.
    fn can_change(&self, at: &At) -> bool {
        let branch = self.data.projects.branch(at);
        branch.is_some_and(|b| b.here.is_some() && b.why_not_change().is_none())
    }

    fn get_new(&mut self, at: &At) {
        if self.can_change(at) {
            let words = self.words_to_set_aside(at);
            let at = at.clone();
            self.do_project(Do::Get { at, words });
        }
    }

    pub(super) fn set_aside(&mut self, at: &At) {
        if self.can_change(at) {
            let words = self.words_to_set_aside(at);
            let at = at.clone();
            self.do_project(Do::SetAside { at, words });
        }
    }

    /// Discards one file, or all. Only with all of them go the words that are about them.
    fn discard(&mut self, at: &At, file: Option<String>) {
        if self.can_change(at) {
            let words = match file {
                Some(_) => String::new(),
                None => self.words_to_set_aside(at),
            };
            self.do_project(Do::Discard {
                at: at.clone(),
                files: file.map(|file| vec![file]),
                words,
            });
        }
    }

    fn bring_back(&mut self, at: &At, id: &Id) {
        if !self.can_change(at) {
            return;
        }
        let here = self.data.projects.branch(at).and_then(|b| b.here.as_ref());
        let mut asides = here.iter().flat_map(|here| &here.tree.aside);
        let aside = asides.find(|aside| aside.id == *id);
        match aside.and_then(|aside| aside.words.clone()) {
            Some(words) => drop(self.board.returning.insert(at.clone(), (id.clone(), words))),
            None => drop(self.board.returning.remove(at)),
        }
        self.do_project(Do::BringBack(at.clone(), id.clone()));
    }

    fn discard_aside(&mut self, at: &At, id: &Id) {
        if self.can_change(at) {
            self.board.returning.remove(at);
            self.do_project(Do::DiscardAside(at.clone(), id.clone()));
        }
    }

    fn send_aside(&mut self, at: &At, id: &Id, large: bool) {
        if self.can_change(at) {
            self.board.returning.remove(at);
            self.do_project(Do::SendAside {
                at: at.clone(),
                id: id.clone(),
                large,
            });
        }
    }

    pub fn show_discarded(&mut self, at: At, wanted: bool, cx: &mut Context<Self>) {
        self.board.discarded = wanted.then_some(at);
        cx.notify();
    }

    fn send_changes(&mut self, at: &At, large: bool, window: &mut Window, cx: &mut Context<Self>) {
        let branch = self.data.projects.branch(at);
        let branch = branch.filter(|b| b.work.is_none() && b.is_unsent());
        if branch.is_none() {
            return;
        }
        let words = self.hand_over_words(at);
        if self.board.words.focus_handle(cx).is_focused(window) {
            self.rows_focus.focus(window, cx);
        }
        self.do_project(Do::Send {
            at: at.clone(),
            words,
            large,
        });
    }

    /// Offers to add the address that somebody typed.
    fn offer_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.board.address.read(cx).value().trim().to_owned();
        if typed.is_empty() || self.data.projects.adding.is_some() {
            return;
        }
        cx.notify();
        match Address::typed(&typed) {
            Ok(url) => self.offer_address(url, window, cx),
            Err(e) => {
                self.board.address_problem = Some(model::plain(&model::sentence(&e.message)));
            }
        }
    }

    /// Shows what adding this address means, and adds it only if that is agreed.
    pub(super) fn offer_address(
        &mut self,
        url: Address,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.data.projects.adding.is_some() {
            return;
        }
        let mut known = self.data.projects.all.iter();
        if let Some(known) = known.find(|project| project.url == url.as_str()) {
            let name = known.name.clone();
            let text = format!("{name} is this repository already.");
            self.tell(Notice { text, bad: false }, window, cx);
            return self.show_pick(Pick::Project(name), window, cx);
        }
        self.board.address_problem = None;
        let name = self.data.projects.free_name(&url);
        let question = Question {
            heading: format!("Add the project “{name}”?"),
            paragraphs: project::question(&url),
            lists: Vec::new(),
            button: ("add", "Trust and add"),
        };
        let send = self.send.clone();
        let done = move |_: &mut Window, _: &mut App| {
            send(Intent::Project(Do::Add {
                name: name.clone(),
                url: url.clone(),
                dir: None,
            }));
        };
        parts::confirm_question(question, done, window, cx);
    }

    pub(super) fn start_again(&mut self, at: At, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.data.projects.branch(&at).and_then(|b| b.here.as_ref());
        let Some(here) = here else {
            return;
        };
        let (text, sets_aside) = here.starting_again();
        let this = cx.entity();
        parts::confirm(
            format!("Start again with the newest “{}”?", at.branch),
            text,
            "Start again",
            move |_, cx| {
                this.update(cx, |this, _| match sets_aside {
                    true => this.get_new(&at),
                    false => this.do_project(Do::Again(at.clone())),
                });
            },
            window,
            cx,
        );
    }

    /// Asks whether something can go, now that it is known what goes with it. Whoever has gone
    /// somewhere else meanwhile isn't called back.
    pub fn ask_to_remove(&mut self, leaving: Leaving, window: &mut Window, cx: &mut Context<Self>) {
        let pick = match &leaving.target {
            Removable::Folder(at) => Pick::Branch(at.clone()),
            Removable::Project(name) => Pick::Project(name.clone()),
        };
        // The way out on the page of a release asks for it too.
        let shown = self.release.as_ref().and_then(|id| self.data.release(id));
        let shown = shown.and_then(|release| self.data.folder_of(release));
        let is_there = match (self.section, &leaving.target) {
            (Section::Projects, _) => self.board.pick == Some(pick),
            (Section::Releases, Removable::Folder(at)) => shown.is_some_and(|b| b.at == *at),
            _ => false,
        };
        if !is_there || window.has_active_dialog(cx) {
            return;
        }
        let folders = match &leaving.target {
            Removable::Folder(_) => 1,
            Removable::Project(name) => {
                let project = self.data.projects.project(name);
                let here = project.iter().flat_map(|p| &p.branches);
                here.filter(|b| b.here.is_some()).count()
            }
        };
        let question = project::removal(&leaving, folders);
        let Leaving {
            target,
            files,
            changes,
        } = leaving;
        let changes: Vec<_> = changes.into_iter().map(|(file, _)| file.path).collect();
        let send = self.send.clone();
        let done = move |_: &mut Window, _: &mut App| {
            // Exactly what was shown. If there is more by now, core refuses.
            let files = files.clone();
            send(Intent::Project(match &target {
                Removable::Folder(at) => Do::Close(at.clone(), files, changes.clone()),
                Removable::Project(name) => Do::Remove(name.clone(), files),
            }));
        };
        let question = Question {
            heading: question.heading,
            paragraphs: vec![(question.text, false)],
            lists: question.lists,
            button: ("remove", question.button),
        };
        parts::confirm_question(question, done, window, cx);
    }

    // The page

    pub(super) fn projects_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let projects = &self.data.projects;
        if projects.all.is_empty() {
            return self.first_project(cx);
        }
        let list = self.branch_list(cx).into_any_element();
        let problem = projects.problem.clone();
        let problem = problem.map(|text| parts::trouble("Not every project can be read", text, cx));
        let page = |id: String, content: Div| {
            let content = v_flex().children(problem).child(content.gap_7());
            parts::page(SharedString::from(id), parts::COLUMN, content)
        };
        let detail = match &self.board.pick {
            Some(Pick::Branch(at)) => projects.branch(at).map(|branch| {
                let id = format!("branch-{}-{}", at.project, at.branch);
                page(id, self.branch_detail(branch, cx))
            }),
            Some(Pick::Project(name)) => projects
                .project(name)
                .map(|project| page(format!("project-{name}"), self.project_detail(project, cx))),
            Some(Pick::Add) => {
                let heading = v_flex()
                    .gap_2()
                    .child(parts::title("Add a project"))
                    .child(muted(ABOUT_ADDING, cx));
                let content = v_flex().child(heading).child(self.adding(cx));
                Some(page("add-project".into(), content))
            }
            None => None,
        };
        self.two_panes(list, detail.unwrap_or_else(|| div().into_any_element()), cx)
    }

    /// The whole page as long as there is no project.
    fn first_project(&self, cx: &mut Context<Self>) -> AnyElement {
        let problem = self.data.projects.problem.clone();
        let problem = problem.map(|text| parts::trouble("Not every project can be read", text, cx));
        let field = v_flex()
            .w(px(460.))
            .pt_2()
            .gap_4()
            .text_left()
            .child(self.adding(cx))
            .children(problem)
            .into_any_element();
        parts::empty(
            Icon::new(Lucide::FolderPlus),
            "No project yet",
            [muted(ABOUT_ADDING, cx).into_any_element(), field],
            cx,
        )
    }

    /// The field for an address, or how far the copy of the last one is.
    fn adding(&self, cx: &mut Context<Self>) -> Div {
        let projects = &self.data.projects;
        if let Some(adding) = &projects.adding {
            return self.adding_now(adding, cx);
        }
        self.address_field(cx)
    }

    /// How far the copy of a repository is.
    pub(super) fn adding_now(&self, adding: &project::Adding, cx: &mut Context<Self>) -> Div {
        let name = &adding.name;
        let text = match (&adding.how_far, adding.stopping) {
            (_, true) => "Stopping.".to_owned(),
            (Some(how_far), _) => format!("Getting {name} · {how_far}"),
            (None, _) => {
                format!("Getting {name}. A large repository can take some minutes.")
            }
        };
        parts::panel(cx).child(
            h_flex()
                .w_full()
                .gap_3()
                .child(parts::busy(cx))
                .child(
                    div()
                        .id("adding")
                        .role(Role::Status)
                        .aria_label(text.clone())
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .child(text)
                        .child(mono(adding.url.clone(), cx).truncate().opacity(0.7)),
                )
                .child(
                    Button::new("stop-adding")
                        .outline()
                        .icon(Icon::new(Lucide::Square).size_3p5())
                        .label("Stop")
                        .disabled(adding.stopping)
                        .on_click(cx.listener(|this, _, _, _| {
                            this.do_project(Do::StopAdding);
                        })),
                ),
        )
    }

    fn address_field(&self, cx: &mut Context<Self>) -> Div {
        let projects = &self.data.projects;
        // What was refused is about the address that is still in the field.
        let typed = self.board.address.read(cx).value().trim().to_owned();
        let refused = projects.not_added.as_ref().filter(|n| n.url == typed);
        let problem = self.board.address_problem.clone();
        let problem = problem.or_else(|| refused.map(|not_added| not_added.reason.clone()));
        v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .id("address")
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.board.address).aria_label("Address")),
                    )
                    .child(
                        Button::new("add-project")
                            .primary()
                            .label("Add…")
                            .disabled(typed.is_empty())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.offer_project(window, cx);
                            })),
                    ),
            )
            .children(problem.map(|text| self.explained("It wasn't added", &text, cx)))
    }

    /// A refusal, with the lines that core wants in a terminal as such.
    pub(super) fn explained(&self, heading: &'static str, text: &str, cx: &App) -> Div {
        let advice = project::advice(text);
        v_flex()
            .w_full()
            .gap_3()
            .child(parts::trouble(heading, advice.words.clone(), cx))
            .children(in_terminal(&advice, cx))
    }

    // The list

    fn branch_list(&self, cx: &mut Context<Self>) -> Div {
        let sizes = self.board.lines.iter().map(|line| match line {
            Line::Branch(_) => size(px(1.), px(BRANCH_HEIGHT)),
            Line::Project(_) | Line::Others(..) => size(px(1.), px(PROJECT_HEIGHT)),
        });
        let sizes = Rc::new(sizes.collect::<Vec<_>>());
        let list = match self.board.lines.is_empty() {
            true => muted("Nothing matches.", cx)
                .px_5()
                .py_2()
                .into_any_element(),
            false => v_virtual_list(cx.entity(), "branches", sizes, |this, range, _, cx| {
                range.map(|at| this.line(at, cx)).collect::<Vec<_>>()
            })
            .track_scroll(&self.board.scroll)
            .size_full()
            .into_any_element(),
        };
        let theme = cx.theme();
        v_flex()
            .size_full()
            .child(
                div().px_3().pt_3().pb_1().child(
                    Input::new(&self.board.search)
                        .id("search-branches")
                        .aria_label("Find a branch")
                        .small()
                        .cleanable(true)
                        .prefix(parts::icon(IconName::Search, theme.muted_foreground)),
                ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .vertical_scrollbar(&self.board.scroll),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.sidebar_border)
                    .child(
                        Button::new("to-add")
                            .ghost()
                            .small()
                            .icon(IconName::Plus)
                            .label("Add a project")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.show_pick(Pick::Add, window, cx);
                                this.board.address.focus_handle(cx).focus(window, cx);
                            })),
                    ),
            )
    }

    fn line(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let small = |id: SharedString| {
            h_flex()
                .id(id)
                .test_support()
                .w_full()
                .h(px(PROJECT_HEIGHT))
                .px_3()
                .gap_2()
                .text_size(px(12.))
                .text_color(theme.muted_foreground)
                .cursor_pointer()
                .hover(|s| s.text_color(theme.foreground))
        };
        let line = match self.board.lines.get(at) {
            None => return div().into_any_element(),
            Some(Line::Branch(at)) => {
                return match self.data.projects.branch(at) {
                    Some(branch) => self.branch_row(branch, cx),
                    None => div().into_any_element(),
                };
            }
            Some(Line::Project(name)) => {
                let project = self.data.projects.project(name);
                let is_away = project.is_some_and(|p| p.unasked.is_some());
                let picked = self.board.pick == Some(Pick::Project(name.clone()));
                let name = name.clone();
                small(format!("project-{name}").into())
                    .role(Role::Button)
                    .aria_label(format!("{name}, about this project"))
                    .pt_1()
                    .when(picked, |this| this.text_color(theme.foreground))
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(name.to_string()),
                    )
                    .when(is_away, |this| {
                        this.child(div().flex_none().child("not reachable"))
                    })
                    .child(div().flex_1())
                    .child(Icon::new(Lucide::Settings2).size_3p5())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_pick(Pick::Project(name.clone()), window, cx);
                    }))
            }
            Some(Line::Others(name, others)) => {
                let name = name.clone();
                let label = match others {
                    1 => "1 other branch".to_owned(),
                    n => format!("{n} other branches"),
                };
                small(format!("others-{name}").into())
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .child(label)
                    .child(div().flex_1())
                    .child(Icon::new(IconName::ChevronDown).size_3())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.board.others.insert(name.clone());
                        this.arrange_projects(cx);
                        cx.notify();
                    }))
            }
        };
        div().w_full().px_2().child(line).into_any_element()
    }

    fn branch_row(&self, branch: &Branch, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let at = branch.at.clone();
        let mark = |name: &'static str, words: &'static str, icon: AnyElement| {
            div()
                .id(SharedString::from(format!("{name}-{}", at.branch)))
                .flex_none()
                .tooltip(move |window, cx| Tooltip::new(words).build(window, cx))
                .child(icon)
        };
        let quiet = theme.muted_foreground;
        let marks = h_flex()
            .gap_1p5()
            .when(branch.has_new(), |this| {
                let icon = parts::icon(Lucide::ArrowDownToLine, quiet).into_any_element();
                this.child(mark("new", "New commits", icon))
            })
            .when(branch.is_unsent(), |this| {
                let icon = parts::icon(Lucide::Pencil, quiet).into_any_element();
                this.child(mark("unsent", "Changes that aren't sent", icon))
            })
            .when(branch.is_running(), |this| {
                let dot = div().size(px(7.)).rounded_full().bg(theme.primary);
                this.child(mark("open", "Open now", dot.into_any_element()))
            });
        let icon = match branch.work {
            Some(_) => parts::busy(cx),
            None => marks.into_any_element(),
        };
        let mut label = vec![branch.title().to_owned()];
        label.extend(branch.marks().into_iter().map(str::to_owned));
        let selected = self.board.pick == Some(Pick::Branch(branch.at.clone()));
        let pick = Pick::Branch(branch.at.clone());
        self.row(
            SharedString::from(format!("branch-{}/{}", at.project, at.branch)).into(),
            label.join(", ").into(),
            (
                branch.title().to_owned().into(),
                branch.second(self.now()).into(),
            ),
            icon,
            selected,
            false,
            branch.here.is_none(),
            move |this, window, cx| this.show_pick(pick.clone(), window, cx),
            cx,
        )
    }

    // A project

    fn project_detail(&self, project: &Project, cx: &mut Context<Self>) -> Div {
        let name = project.name.clone();
        let auto = match self.board.pressed.get(&name) {
            Some(pressed) => *pressed,
            None => project.auto,
        };
        let pressed = name.clone();
        let switch = settings::row(
            "Send by itself",
            "Changes go out when nothing has changed for a while, also while the editor is open. Then nobody presses Send, and nobody is asked what they are about. They go to a branch of their own here too.",
            Switch::new("auto")
                .checked(auto)
                .disabled(project.busy)
                .accessibility_label("Send by itself")
                .on_change(cx.listener(move |this, on: &bool, _, cx| {
                    this.board.pressed.insert(pressed.clone(), *on);
                    this.do_project(Do::SetAuto(pressed.clone(), *on));
                    cx.notify();
                })),
            cx,
        );
        let why = project.unasked.as_deref().map(project::advice);
        let standing = match (&why, project.asked) {
            (Some(why), _) => format!(
                "The repository can't be reached. It is asked again by itself. {}",
                why.words
            ),
            (None, Some(at)) => format!("Asked for new commits {}.", model::ago(at, self.now())),
            (None, None) => "Not asked for new commits yet.".into(),
        };
        let ask = name.clone();
        let has_folder = project.branches.iter().any(|b| b.here.is_some());
        let text = match (project.branches.is_empty(), has_folder) {
            (true, _) => "It has no branches yet.",
            (_, true) => {
                "What you have opened of it is on the left. New things appear under Releases."
            }
            (_, false) => {
                "New things appear under Releases. What you open there gets a folder here, and is on the left then."
            }
        };
        let unsent = project.branches.iter().any(Branch::is_unsent);
        let open = project.branches.iter().any(Branch::is_running);
        let why_not = match (open, unsent) {
            (true, _) => Some("One of its branches is open. Close the editor first."),
            (_, true) => Some("There are changes that aren't sent. Send or discard them first."),
            _ => None,
        };
        let remove = name.clone();
        let problem = project.problem.clone();
        v_flex()
            .child(
                v_flex()
                    .gap_1()
                    .child(muted("Project", cx))
                    .child(parts::title(name.to_string()))
                    .child(status("about-project", text.into(), cx)),
            )
            .children(problem.map(|text| parts::trouble("Something can't be read", text, cx)))
            .child(
                v_flex()
                    .w_full()
                    .gap_3()
                    .child(switch)
                    .child(
                        h_flex()
                            .w_full()
                            .gap_3()
                            .items_start()
                            .child(
                                Button::new("ask-now")
                                    .outline()
                                    .label("Look for new commits")
                                    .loading(project.busy)
                                    .disabled(project.busy)
                                    .on_click(cx.listener(move |this, _, _, _| {
                                        this.do_project(Do::Ask(ask.clone()));
                                    })),
                            )
                            .child(
                                status("asked", standing, cx)
                                    .flex_1()
                                    .min_w_0()
                                    .pt_1()
                                    .text_size(px(13.)),
                            ),
                    )
                    .children(why.iter().flat_map(|why| in_terminal(why, cx))),
            )
            .child(part(
                "Details",
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(fact("Address", copied("copy-url", &project.url, cx), cx))
                    .child(fact(
                        "Folders",
                        copied_as(
                            "copy-folders",
                            short(&project.dir),
                            &project.dir.display().to_string(),
                            cx,
                        ),
                        cx,
                    )),
            ))
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .child(
                        Button::new("remove-project")
                            .outline()
                            .label("Remove from this computer…")
                            .disabled(why_not.is_some() || project.busy)
                            .on_click(cx.listener(move |this, _, _, _| {
                                this.do_project(Do::AskToRemove(remove.clone()));
                            })),
                    )
                    .children(
                        why_not.map(|why| muted(why, cx).flex_1().min_w_0().text_size(px(13.))),
                    ),
            )
    }

    /// Whether somebody is doing something in the window, so that nothing may come in between.
    pub(super) fn is_busy(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let now = cx.background_executor().now();
        let at_it = |at| now.saturating_duration_since(at) < AT_IT;
        self.touched.is_some_and(at_it)
            || self.is_typing(window, cx)
            || window.has_active_dialog(cx)
    }
}

const ABOUT_ADDING: &str = "Give the address of an app's git repository. Then what somebody puts under Releases from there opens in its editor with one click, and what you change can go back the same way.";

/// Whether its page has a field for words, unless they go by themselves. Also while they are on
/// their way: if that fails, they are still there.
fn has_field(branch: &Branch) -> bool {
    let here = branch.here.as_ref();
    here.is_some_and(|here| !here.tree.changed.is_empty() && here.tree.trouble.is_none())
}

fn copied(id: &'static str, text: &str, cx: &App) -> Div {
    copied_as(id, text.to_owned(), text, cx)
}

/// Something to take elsewhere, shown shorter than it is.
pub(super) fn copied_as(id: impl Into<ElementId>, shown: String, whole: &str, cx: &App) -> Div {
    let id = id.into();
    h_flex()
        .min_w_0()
        .gap_1()
        .child(
            mono(shown.clone(), cx)
                .id(SharedString::from(format!("{id}-text")))
                .role(Role::Label)
                .aria_label(shown)
                .test_support()
                .min_w_0()
                .truncate(),
        )
        .child(Clipboard::new(id).tooltip("Copy").value(whole.to_owned()))
}

/// With `~` for the home of this person, as they know it.
pub(super) fn short(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let below = home
        .filter(|home| home.parent().is_some())
        .and_then(|home| path.strip_prefix(home).ok().map(Path::to_owned));
    match below {
        Some(below) => format!("~/{}", below.display()),
        None => path.display().to_string(),
    }
}

/// What somebody can do about it in a terminal, and what is said after that.
fn in_terminal(advice: &Advice, cx: &App) -> Vec<Div> {
    if advice.commands.is_empty() {
        return Vec::new();
    }
    let lines = advice.commands.iter();
    let lines = lines.map(|line| parts::command(line.clone(), cx));
    let commands = h_flex()
        .w_full()
        .gap_1()
        .items_start()
        .child(v_flex().min_w_0().gap_1().children(lines))
        .child(
            Clipboard::new("copy-commands")
                .tooltip("Copy")
                .value(advice.commands.join("\n")),
        );
    let more = (!advice.more.is_empty()).then(|| muted(advice.more.clone(), cx).text_size(px(13.)));
    std::iter::once(commands).chain(more).collect()
}
