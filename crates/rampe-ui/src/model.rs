//! What the window shows, as plain data and words. `load` makes it from the store. Nothing in
//! here knows GPUI or reads files.

use std::path::PathBuf;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rampe_core::cleanup::{Policy, Reason};
use rampe_core::model::{Commit, Id};
use rampe_core::run::{Outcome, RunFile};
use rampe_core::store::ReleaseRef;

/// Everything there is to show at one moment. A part that can't be read says why, and the other
/// parts still work.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub library: Library,
    /// Newest first.
    pub runs: Result<Vec<Run>, String>,
    /// This computer, and later every linked server. `None` until it was measured.
    pub storage: Option<Result<Vec<Place>, String>>,
    /// The log of the run somebody is looking at.
    pub log: Option<(Id, String)>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Snapshot {
            library: Library::Opening,
            runs: Ok(Vec::new()),
            storage: None,
            log: None,
        }
    }
}

impl Snapshot {
    pub fn releases(&self) -> &[Release] {
        match &self.library {
            Library::Open(releases) => releases,
            _ => &[],
        }
    }

    pub fn release(&self, id: &ReleaseRef) -> Option<&Release> {
        self.releases().iter().find(|r| r.id == *id)
    }

    pub fn all_runs(&self) -> &[Run] {
        self.runs.as_deref().unwrap_or_default()
    }

    pub fn run(&self, id: &Id) -> Option<&Run> {
        self.all_runs().iter().find(|r| r.id == *id)
    }
}

#[derive(Clone, Debug)]
pub enum Library {
    /// Not read yet.
    Opening,
    /// There is no store at this place.
    Missing(PathBuf),
    /// It is there and can't be read.
    Broken { store: PathBuf, reason: String },
    /// Newest first, also over several apps.
    Open(Vec<Release>),
}

/// Something to choose in a release: an action or a variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub id: Id,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct Release {
    pub id: ReleaseRef,
    pub app: String,
    pub title: String,
    pub state: State,
    pub pinned: bool,
    /// Absent for a refused release: nothing it says about itself can be believed.
    pub details: Option<Details>,
    pub activity: Option<Activity>,
    /// Why the last start from this window didn't work.
    pub problem: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Details {
    pub version: String,
    pub notes: String,
    pub created: Timestamp,
    pub commit: Option<Commit>,
    /// The fingerprint of the key that signed it.
    pub key: String,
    /// Bytes to download for this computer, or for all others if there is nothing for this one.
    pub size: u64,
    /// The actions that run on this computer. The first is the main one.
    pub actions: Vec<Choice>,
    pub variants: Vec<Choice>,
    pub targets: Vec<String>,
}

/// What this computer can do with a release.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Ready,
    /// A build server has the files. Comes with the server client.
    Available,
    /// In percent. Comes with the server client.
    Downloading(f32),
    /// There is only source for this platform. Comes with local builds.
    NeedsBuilding,
    Expired,
    OtherPlatform,
    Refused {
        reason: String,
    },
}

impl State {
    pub fn word(&self) -> &'static str {
        match self {
            State::Ready => "Ready",
            State::Available => "Not downloaded",
            State::Downloading(_) => "Downloading",
            State::NeedsBuilding => "Needs building",
            State::Expired => "Expired",
            State::OtherPlatform => "Not for this computer",
            State::Refused { .. } => "Refused",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    /// Being checked and unpacked.
    Preparing,
    Running,
}

impl Release {
    pub fn can_start(&self) -> bool {
        self.state == State::Ready && self.activity.is_none()
    }

    /// The state in a sentence.
    pub fn explain(&self) -> String {
        match (&self.state, self.activity) {
            (_, Some(Activity::Preparing)) => "Checking and unpacking the files.".into(),
            (_, Some(Activity::Running)) => "It is running.".into(),
            (State::Ready, _) => "Ready. Starts in a few seconds.".into(),
            (State::Available, _) => {
                let size = self.details.as_ref().map_or(0, |d| d.size);
                format!("Not on this computer yet. The download is {}.", bytes(size))
            }
            (State::Downloading(percent), _) => format!("Downloading, {percent:.0} %."),
            (State::NeedsBuilding, _) => "There is only source for this computer.".into(),
            (State::Expired, _) => {
                "Its files were cleaned up. To get them back, publish it again.".into()
            }
            (State::OtherPlatform, _) => {
                let targets = self.details.iter().flat_map(|d| &d.targets);
                let names: Vec<_> = targets.map(|t| platform(t)).collect();
                format!("Made for {} only.", names.join(" and "))
            }
            (State::Refused { reason }, _) => sentence(reason),
        }
    }

    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        self.title.to_lowercase().contains(&query) || self.id.release.as_str().contains(&query)
    }
}

/// The version and the commit, which are often the same.
pub fn origin(details: &Details) -> String {
    let Some(commit) = &details.commit else {
        return details.version.clone();
    };
    let short = &commit.id[..commit.id.len().min(10)];
    // Without a version of its own an app is named by its commit, and `+changes` has its own mark.
    let version = details.version.split('+').next().unwrap_or_default();
    match commit.id.starts_with(version) {
        true => short.to_owned(),
        false => format!("{} ({short})", details.version),
    }
}

#[derive(Clone, Debug)]
pub struct Run {
    pub id: Id,
    pub release: ReleaseRef,
    pub app: String,
    /// The title of its release, or its id once that was removed.
    pub title: String,
    pub action: String,
    pub variant: Option<String>,
    pub note: String,
    pub started: Timestamp,
    pub ended: Option<Timestamp>,
    pub outcome: Outcome,
    pub files: Vec<RunFile>,
    pub files_dropped: usize,
    /// Its folder, with the log and the files.
    pub folder: PathBuf,
    /// This window started it, so it can also stop it.
    pub here: bool,
    pub stopping: bool,
    /// `None` if its release is from this computer, so there is nowhere to send it.
    pub sending: Option<Sending>,
}

/// Where the report of a run is. Comes with the server client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sending {
    Unsent,
    Sent,
    Failed { reason: String },
}

/// How something went, for its colour and icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood {
    Busy,
    Good,
    Quiet,
    Bad,
}

impl Run {
    pub fn is_running(&self) -> bool {
        self.outcome == Outcome::Running
    }

    pub fn mood(&self) -> Mood {
        match &self.outcome {
            Outcome::Running => Mood::Busy,
            Outcome::Exited { code: 0 } => Mood::Good,
            Outcome::Killed { signal } if stopped(*signal) => Mood::Quiet,
            Outcome::Lost => Mood::Quiet,
            Outcome::Exited { .. } | Outcome::Killed { .. } | Outcome::Failed { .. } => Mood::Bad,
        }
    }

    pub fn outcome(&self) -> String {
        match &self.outcome {
            Outcome::Running if self.stopping => "Stopping".into(),
            Outcome::Running => "Running".into(),
            Outcome::Exited { code: 0 } => "Finished".into(),
            Outcome::Exited { code } => format!("Ended with error {code}"),
            Outcome::Killed { signal } if stopped(*signal) => "Stopped".into(),
            // Illegal instruction, trap, abort, bus error, arithmetic, bad memory access.
            Outcome::Killed {
                signal: signal @ (4..=8 | 10 | 11),
            } => format!("Crashed with signal {signal}"),
            Outcome::Killed { signal } => format!("Ended by signal {signal}"),
            Outcome::Failed { .. } => "Did not start".into(),
            Outcome::Lost => "Ended unseen".into(),
        }
    }

    /// What there is to add to the outcome.
    pub fn explain(&self) -> Option<String> {
        match &self.outcome {
            Outcome::Failed { error } => Some(sentence(error)),
            Outcome::Lost => Some("Rampe was closed first, so nobody saw how it ended.".to_owned()),
            _ => None,
        }
    }

    pub fn lasted(&self, now: Timestamp) -> Option<String> {
        let end = match self.is_running() {
            true => now,
            false => self.ended?,
        };
        Some(duration(end.duration_since(self.started).as_secs()))
    }
}

/// Interrupt, kill and terminate are how a person or Rampe stops something.
fn stopped(signal: i32) -> bool {
    matches!(signal, 2 | 9 | 15)
}

/// One store and what is in it: this computer, or a server.
#[derive(Clone, Debug)]
pub struct Place {
    pub name: String,
    pub location: String,
    pub total: u64,
    pub parts: Vec<(&'static str, u64)>,
    pub policy: Policy,
    /// Releases that have files, the largest first.
    pub items: Vec<Item>,
    /// Releases that keep only their record.
    pub expired: usize,
    pub cleanup: Cleanup,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub release: ReleaseRef,
    pub app: String,
    pub title: String,
    pub refused: bool,
    pub bytes: u64,
    pub pinned: bool,
    pub in_use: bool,
    /// Whether the next cleanup leaves its files.
    pub keep: bool,
    pub why: String,
}

/// What cleaning now would do.
#[derive(Clone, Debug, Default)]
pub struct Cleanup {
    pub releases: usize,
    pub frees: u64,
    /// Part of `frees` that belongs to no release.
    pub leftovers: u64,
    /// Whether what stays is more than the policy allows.
    pub over_limit: bool,
}

impl Cleanup {
    pub fn is_empty(&self) -> bool {
        self.releases == 0 && self.frees == 0
    }

    pub fn explain(&self) -> String {
        let limit = match self.over_limit {
            true => {
                " Even then the store is over its limit: the rest is pinned, in use, the newest of its app, or runs."
            }
            false => "",
        };
        let what = match (self.releases, self.leftovers) {
            _ if self.is_empty() => return format!("There is nothing to clean up.{limit}"),
            (0, _) => "leftovers that belong to no release".to_owned(),
            (n, 0) => format!("the files of {}", count(n, "release")),
            (n, _) => format!("the files of {} and some leftovers", count(n, "release")),
        };
        let bytes = bytes(self.frees);
        format!("Cleaning up now removes {what} and frees {bytes}. Notes and runs stay.{limit}")
    }
}

pub fn policy(policy: &Policy) -> String {
    format!(
        "Keeps the newest {} of each app and everything younger than {}, up to {}. Pinned releases always stay. Cleanup runs only when you ask for it.",
        policy.keep_newest,
        count(policy.keep_days as usize, "day"),
        bytes(policy.max_total_mb.saturating_mul(1_000_000)),
    )
}

/// Why a release stays or goes.
pub fn why(reason: Reason, policy: &Policy) -> String {
    match reason {
        Reason::Pinned => "Stays, pinned".into(),
        Reason::InUse => "Stays, in use".into(),
        Reason::Newest if policy.keep_newest == 1 => "Stays, the newest of its app".into(),
        Reason::Newest => format!("Stays, among the newest {}", policy.keep_newest),
        Reason::Recent => {
            let days = count(policy.keep_days as usize, "day");
            format!("Stays, younger than {days}")
        }
        Reason::Unreadable => "Stays until you remove it, its record can't be read".into(),
        Reason::Old => "Goes with the next cleanup, too old".into(),
        Reason::OverSize => "Goes with the next cleanup, too much is kept".into(),
    }
}

/// What a person asked for. The window sends these and shows whatever comes of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    Play {
        release: ReleaseRef,
        action: Id,
        variant: Option<Id>,
    },
    /// Comes with the server client.
    Download(ReleaseRef),
    Stop(Id),
    Pin(ReleaseRef, bool),
    Remove(ReleaseRef),
    Clean,
    SaveNote(Id, String),
    /// Send a run's report again. Comes with the server client.
    Send(Id),
    /// Which run's log to keep reading.
    ShowLog(Option<Id>),
}

/// Something that was done or didn't work, to be told once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub bad: bool,
}

pub fn bytes(bytes: u64) -> String {
    match bytes {
        0 => "nothing".into(),
        1..1000 => format!("{bytes} B"),
        1000..1_000_000 => format!("{:.0} kB", bytes as f64 / 1e3),
        1_000_000..10_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        10_000_000..1_000_000_000 => format!("{:.0} MB", bytes as f64 / 1e6),
        1_000_000_000..10_000_000_000 => format!("{:.1} GB", bytes as f64 / 1e9),
        _ => format!("{:.0} GB", bytes as f64 / 1e9),
    }
}

pub fn count(number: usize, what: &str) -> String {
    match number {
        1 => format!("1 {what}"),
        _ => format!("{number} {what}s"),
    }
}

pub fn duration(seconds: i64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match (hours, minutes) {
        (0, 0) => format!("{} s", seconds.max(0)),
        (0, _) => format!("{minutes} min {seconds} s"),
        _ => format!("{hours} h {minutes} min"),
    }
}

/// How long ago, as people say it.
pub fn ago(then: Timestamp, now: Timestamp) -> String {
    let minutes = now.duration_since(then).as_secs() / 60;
    let (hours, days) = (minutes / 60, minutes / 60 / 24);
    match (days, hours, minutes) {
        // A clock that is behind the one that published.
        (_, _, ..1) => "just now".into(),
        (0, 0, _) => format!("{minutes} min ago"),
        (0, _, _) => format!("{hours} h ago"),
        (1, _, _) => "yesterday".into(),
        (2..30, _, _) => format!("{days} days ago"),
        _ => then.strftime("%-d %b %Y").to_string(),
    }
}

/// The time on the clock of this computer.
pub fn date(at: Timestamp) -> String {
    let local = at.to_zoned_datetime(TimeZone::system());
    local.strftime("%-d %b %Y, %H:%M").to_string()
}

/// `macos-arm64` in words.
pub fn platform(target: &str) -> &str {
    match target {
        "macos-arm64" => "Macs with Apple silicon",
        "macos-x86_64" => "Macs with Intel",
        "linux-arm64" => "Linux on ARM",
        "linux-x86_64" => "Linux on x86",
        other => other,
    }
}

/// Messages from core start small and have no full stop, because they follow an `error:`.
pub fn sentence(text: &str) -> String {
    let mut chars = text.trim().chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    let text = first.unwrap_or_default() + chars.as_str();
    match text.ends_with(['.', '!', '?']) || text.is_empty() {
        true => text,
        false => text + ".",
    }
}

/// Output without the escape codes that colour it in a terminal.
pub fn plain(log: &str) -> String {
    let mut text = String::with_capacity(log.len());
    let mut chars = log.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' if chars.next_if_eq(&'[').is_some() => {
                while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
            }
            '\n' | '\t' => text.push(c),
            c if c.is_control() => {}
            c => text.push(c),
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn times_read_well() {
        let now = at("2026-12-22T12:00:00Z");
        for (then, expected) in [
            ("2026-12-22T12:05:00Z", "just now"),
            ("2026-12-22T11:59:30Z", "just now"),
            ("2026-12-22T11:48:00Z", "12 min ago"),
            ("2026-12-22T09:59:00Z", "2 h ago"),
            ("2026-12-21T11:00:00Z", "yesterday"),
            ("2026-12-17T11:00:00Z", "5 days ago"),
            ("2026-10-01T11:00:00Z", "1 Oct 2026"),
        ] {
            assert_eq!(ago(at(then), now), expected);
        }
        assert_eq!(duration(-3), "0 s");
        assert_eq!(duration(124), "2 min 4 s");
        assert_eq!(duration(3900), "1 h 5 min");
    }

    #[test]
    fn sizes_read_well() {
        for (size, expected) in [
            (0, "nothing"),
            (12, "12 B"),
            (4_200, "4 kB"),
            (4_200_000, "4.2 MB"),
            (375_400_000, "375 MB"),
            (1_840_000_000, "1.8 GB"),
            (20_000_000_000, "20 GB"),
        ] {
            assert_eq!(bytes(size), expected);
        }
    }

    #[test]
    fn messages_become_sentences() {
        assert_eq!(sentence("it is pinned"), "It is pinned.");
        assert_eq!(sentence("Already fine."), "Already fine.");
        assert_eq!(sentence(""), "");
    }

    #[test]
    fn logs_lose_their_colours() {
        assert_eq!(plain("\u{1b}[1;31mred\u{1b}[0m\r\n\tok\u{7}"), "red\n\tok");
        assert_eq!(plain("cut \u{1b}[3"), "cut ");
    }

    #[test]
    fn cleaning_is_explained() {
        let mut cleanup = Cleanup::default();
        assert_eq!(cleanup.explain(), "There is nothing to clean up.");
        cleanup.leftovers = 5_000_000;
        cleanup.frees = 5_000_000;
        assert!(cleanup.explain().contains("removes leftovers"));
        cleanup.releases = 1;
        cleanup.over_limit = true;
        let text = cleanup.explain();
        assert!(text.contains("the files of 1 release and some leftovers and frees 5.0 MB"));
        assert!(text.contains("over its limit"));
    }
}
