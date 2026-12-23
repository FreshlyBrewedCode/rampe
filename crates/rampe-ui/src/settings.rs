//! What Settings says and which numbers it accepts, as plain data and words like `model`. Knows
//! neither GPUI nor files.

use std::ops::RangeInclusive;

use jiff::Timestamp;
use rampe_core::cleanup::Settings;
use rampe_core::linked::{Preparation, Preparing};
use rampe_core::model::Id;
use rampe_core::server::PolicyRequest;

use crate::model::{self, Ahead, Release, Server, Snapshot, State, Where, bytes, count};

/// One thing that somebody changed about a cleanup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyChange {
    KeepNewest(usize),
    KeepDays(u32),
    MaxTotalMb(u64),
    Automatic(bool),
}

impl PolicyChange {
    /// `settings` with only this changed, so that nothing else is put back that somebody changed
    /// elsewhere.
    pub fn applied_to(self, settings: &Settings) -> Settings {
        let mut new = *settings;
        match self {
            PolicyChange::KeepNewest(number) => new.policy.keep_newest = number,
            PolicyChange::KeepDays(days) => new.policy.keep_days = days,
            PolicyChange::MaxTotalMb(size) => new.policy.max_total_mb = size,
            PolicyChange::Automatic(automatic) => new.automatic = automatic,
        }
        new
    }
}

/// A field for a number of the cleanup policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Number {
    Newest,
    Days,
    Size,
}

impl Number {
    pub const ALL: [Number; 3] = [Number::Newest, Number::Days, Number::Size];

    pub fn id(self) -> &'static str {
        match self {
            Number::Newest => "keep-newest",
            Number::Days => "keep-days",
            Number::Size => "max-total",
        }
    }

    /// The words before and after the field. All of them are one sentence.
    pub fn words(self) -> (&'static str, &'static str) {
        match self {
            Number::Newest => ("Keep the newest", "releases of each app"),
            Number::Days => ("and everything younger than", "days,"),
            Number::Size => ("but at most", "GB in total."),
        }
    }

    /// What the field shows. A size is in GB, as disks are.
    pub fn text(self, settings: &Settings) -> String {
        let policy = &settings.policy;
        match self {
            Number::Newest => policy.keep_newest.to_string(),
            Number::Days => policy.keep_days.to_string(),
            Number::Size => {
                let (whole, rest) = (policy.max_total_mb / 1000, policy.max_total_mb % 1000);
                let text = format!("{whole}.{rest:03}");
                text.trim_end_matches('0').trim_end_matches('.').to_owned()
            }
        }
    }

    /// What somebody typed, or what is allowed. The limits are those of a build server also on
    /// this computer: they catch a digit too few or too many before it deletes work.
    pub fn parse(self, text: &str) -> Result<PolicyChange, &'static str> {
        fn within<T: std::str::FromStr + PartialOrd>(
            text: &str,
            allowed: &RangeInclusive<T>,
        ) -> Option<T> {
            text.parse().ok().filter(|number| allowed.contains(number))
        }
        let text = text.trim();
        let parsed = match self {
            Number::Newest => {
                within(text, &PolicyRequest::KEEP_NEWEST).map(PolicyChange::KeepNewest)
            }
            Number::Days => within(text, &PolicyRequest::KEEP_DAYS).map(PolicyChange::KeepDays),
            Number::Size => megabytes(text)
                .filter(|size| PolicyRequest::MAX_TOTAL_MB.contains(size))
                .map(PolicyChange::MaxTotalMb),
        };
        parsed.ok_or(match self {
            Number::Newest => "A whole number from 1 to 1000. Nothing was changed.",
            Number::Days => "A whole number of days from 1 to 3650. Nothing was changed.",
            Number::Size => "From 1 to 10000 GB, such as 20 or 1.5. Nothing was changed.",
        })
    }
}

/// `1.5` GB in MB. A comma does too, but not one that may stand between thousands.
fn megabytes(text: &str) -> Option<u64> {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let at = text.find(['.', ',']);
    let (whole, part) = at.map_or((text, "0"), |at| (&text[..at], &text[at + 1..]));
    let most = if text.contains(',') { 2 } else { 3 };
    if !digits(whole) || !digits(part) || part.len() > most {
        return None;
    }
    let whole = whole.parse::<u64>().ok()?.checked_mul(1000)?;
    whole.checked_add(format!("{part:0<3}").parse().ok()?)
}

/// Whether the cleanup of a place can be changed from this window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Changing {
    Allowed,
    /// The build server says no.
    NotAllowed,
    /// The Rampe there doesn't know this yet.
    TooOld,
}

/// What became of a change of a cleanup policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Saving {
    Now,
    Saved,
    Failed(String),
}

/// The policy in words, where nothing can be typed.
pub fn policy(settings: &Settings) -> String {
    let policy = &settings.policy;
    format!(
        "Keeps the newest {} of each app and everything younger than {}, up to {} without runs. Pinned releases always stay.",
        policy.keep_newest,
        count(policy.keep_days as usize, "day"),
        bytes(policy.max_total_mb.saturating_mul(1_000_000)),
    )
}

/// Below the switch for automatic cleanup.
pub fn when_automatic(at: &Where) -> String {
    let when = match at {
        Where::Here => {
            "While this window is open: when something new has arrived, and every hour.".to_owned()
        }
        Where::Server(name) => {
            format!("{name} does it when something was published, and every hour.")
        }
    };
    format!(
        "{when} Never in the first ten minutes after a change here. Off: only when somebody presses Clean now."
    )
}

/// An app that a source offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub id: Id,
    pub name: String,
    pub prepare: Preparation,
    /// The downloads for this computer that the source still has or that are here, newest first.
    pub sizes: Vec<u64>,
    /// The size limit of this computer keeps the next one from being downloaded.
    pub no_room: bool,
    /// The disk of this computer does.
    pub disk_full: bool,
}

/// The apps of a source by name, with what is prepared of them.
pub fn apps(source: &Id, preparing: &Preparing, releases: &[Release]) -> Vec<App> {
    let mut apps: Vec<App> = Vec::new();
    // Newest first, so an app has the name that it has now.
    for release in releases.iter().filter(|r| r.id.source == *source) {
        let at = match apps.iter().position(|app| app.id == release.id.app) {
            Some(at) => at,
            // Of a refused one nothing is known, not even that there is such an app.
            None if release.details.is_none() => continue,
            None => {
                apps.push(App {
                    id: release.id.app.clone(),
                    name: release.app.clone(),
                    prepare: preparing.of(&release.id.app),
                    sizes: Vec::new(),
                    no_room: false,
                    disk_full: false,
                });
                apps.len() - 1
            }
        };
        apps[at].no_room |= release.ahead == Some(Ahead::NoRoom);
        apps[at].disk_full |= release.ahead == Some(Ahead::DiskFull);
        let there = matches!(
            release.state,
            State::Ready | State::Available | State::Downloading { .. }
        );
        if let (true, Some(details)) = (there, &release.details) {
            apps[at].sizes.push(details.size);
        }
    }
    apps.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    apps
}

impl App {
    /// What the choice means, with what it costs.
    pub fn explain(&self) -> String {
        let Some(newest) = self.sizes.first() else {
            return "It has nothing for this computer at the moment.".into();
        };
        let newest = bytes(*newest);
        let all = bytes(self.sizes.iter().sum());
        let text = match (self.prepare, self.sizes.len()) {
            (Preparation::Nothing, 1) => {
                format!("A release is downloaded when you ask for it. The newest is {newest}.")
            }
            (Preparation::Nothing, n) => format!(
                "A release is downloaded when you ask for it. The newest is {newest}, all {n} are {all}."
            ),
            (Preparation::Newest, _) => format!(
                "Each new release is downloaded when it appears. The newest is {newest}. Older ones stay until a cleanup."
            ),
            (Preparation::All, 1) => {
                format!("Every release is downloaded. There is 1 now, with {newest}.")
            }
            (Preparation::All, n) => {
                format!("Every release is downloaded. There are {n} now, with {all} together.")
            }
        };
        match (self.disk_full, self.no_room) {
            (true, _) => {
                format!("{text} The next one waits until this computer has more free space.")
            }
            (_, true) => {
                format!("{text} The next one doesn't fit below the size limit of this computer.")
            }
            _ => text,
        }
    }
}

/// Whether a build server answers, and when it last did.
pub fn reach(server: &Server, now: Timestamp) -> String {
    match (&server.answer, server.answered) {
        (None, _) => "Connecting.".into(),
        (Some(Ok(())), Some(at)) => format!("Connected. It last answered {}.", heard(at, now)),
        (Some(Ok(())), None) => "Connected.".into(),
        (Some(Err(reason)), Some(at)) => {
            format!("{reason} It last answered {}.", heard(at, now))
        }
        (Some(Err(reason)), None) => {
            format!("{reason} It hasn't answered since this window was opened.")
        }
    }
}

/// Keeps a number and what it counts on one line.
pub fn unbroken(text: &str) -> String {
    let mut whole = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let counts = chars.peek().is_some_and(|next| next.is_alphabetic());
        whole.push(
            match c == ' ' && counts && whole.ends_with(|c: char| c.is_ascii_digit()) {
                true => '\u{a0}',
                false => c,
            },
        );
    }
    whole
}

pub(crate) fn heard(at: Timestamp, now: Timestamp) -> String {
    match model::ago(at, now) {
        ago if ago == "just now" => "less than a minute ago".into(),
        ago => ago,
    }
}

/// Why `text` can't be the new name of a build server or a repository, or that name.
pub fn new_name(text: &str, old: &Id, data: &Snapshot) -> Result<Id, String> {
    let name: Id = text.trim().parse().map_err(|_| {
        "Small letters, digits and “-”, at most 64 of them, and no “-” at the start.".to_owned()
    })?;
    if name.as_str() == rampe_core::store::Store::LOCAL {
        return Err("“local” is what was published on this computer.".into());
    }
    match (data.server(&name), data.repository(&name)) {
        _ if name == *old => Ok(name),
        (Some(_), _) => Err(format!("There is a build server {name} already.")),
        (_, Some(_)) => Err(format!("There is a repository {name} already.")),
        (None, None) => Ok(name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_says_what_its_next_release_waits_for() {
        let mut app = App {
            id: "court".parse().unwrap(),
            name: "Sunward Court".into(),
            prepare: Preparation::Newest,
            sizes: vec![14_800_000],
            no_room: false,
            disk_full: false,
        };
        assert!(app.explain().ends_with("stay until a cleanup."));
        app.no_room = true;
        assert!(app.explain().contains("below the size limit"));
        // More room below the limit wouldn't help then.
        app.disk_full = true;
        let text = app.explain();
        assert!(text.contains("more free space") && !text.contains("size limit"));
    }

    #[test]
    fn numbers_have_limits() {
        for (number, good, change) in [
            (Number::Newest, " 7 ", PolicyChange::KeepNewest(7)),
            (Number::Newest, "1000", PolicyChange::KeepNewest(1000)),
            (Number::Days, "1", PolicyChange::KeepDays(1)),
            (Number::Size, "20", PolicyChange::MaxTotalMb(20_000)),
            (Number::Size, "1.5", PolicyChange::MaxTotalMb(1500)),
            (Number::Size, "1,5", PolicyChange::MaxTotalMb(1500)),
            (Number::Size, "1.055", PolicyChange::MaxTotalMb(1055)),
            (Number::Size, "10000", PolicyChange::MaxTotalMb(10_000_000)),
        ] {
            assert_eq!(number.parse(good), Ok(change), "{good}");
        }
        for (number, bad) in [
            (Number::Newest, "0"),
            (Number::Newest, "1001"),
            (Number::Newest, ""),
            (Number::Newest, "-3"),
            (Number::Newest, "2.5"),
            (Number::Days, "0"),
            (Number::Days, "3651"),
            (Number::Days, "two"),
            (Number::Days, "99999999999999999999"),
            (Number::Size, "0"),
            (Number::Size, "0.5"),
            (Number::Size, "10001"),
            (Number::Size, "10,000"),
            (Number::Size, "1.0555"),
            (Number::Size, "1.5.2"),
            (Number::Size, ".5"),
            (Number::Size, "5."),
            (Number::Size, "20 GB"),
            (Number::Size, "1e3"),
            (Number::Size, "+5"),
            (Number::Size, "99999999999999999999"),
        ] {
            assert!(number.parse(bad).is_err(), "{number:?} {bad:?}");
        }
    }

    #[test]
    fn a_number_reads_as_it_is_typed() {
        let mut settings = Settings::default();
        for (mb, text) in [(20_000, "20"), (1500, "1.5"), (500, "0.5"), (0, "0")] {
            settings.policy.max_total_mb = mb;
            assert_eq!(Number::Size.text(&settings), text);
        }
        for number in Number::ALL {
            settings.policy.max_total_mb = 1055;
            let change = number.parse(&number.text(&settings)).unwrap();
            assert_eq!(change.applied_to(&settings), settings);
        }
    }

    #[test]
    fn numbers_stay_with_their_units() {
        let text = "The newest is 15 MB. It answered 3 h ago, all 2 of them.";
        let whole = "The newest is 15\u{a0}MB. It answered 3\u{a0}h ago, all 2\u{a0}of them.";
        assert_eq!(unbroken(text), whole);
    }

    #[test]
    fn a_change_leaves_the_rest() {
        let old = Settings::default();
        let new = PolicyChange::KeepDays(3).applied_to(&old);
        assert_eq!(new.policy.keep_days, 3);
        assert_eq!(PolicyChange::KeepDays(14).applied_to(&new), old);
        assert!(PolicyChange::Automatic(true).applied_to(&old).automatic);
    }
}
