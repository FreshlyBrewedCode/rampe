//! A repository on GitHub that releases come from: what is known of it, and what the window says
//! about that. Plain data and words like `model`.

use std::sync::Arc;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rampe_core::github::Unfinished;
use rampe_core::model::Id;
use rampe_core::repositories::LinkedRepository;
use rampe_core::token::{Advice, Token, TokenState, TokenType};
use rampe_core::{Error, TokenTrouble};

use crate::model::sentence;
use crate::settings::heard;

#[derive(Clone, Debug)]
pub struct Repository {
    pub name: Id,
    /// Nothing if the file about it can't be read.
    pub linked: Option<LinkedRepository>,
    pub standing: Standing,
    /// It is being asked because somebody wants to know now.
    pub looking: bool,
    /// When GitHub last answered, as far as this window has seen it.
    pub answered: Option<Timestamp>,
    /// Whether it has a token, and never which.
    pub token: Option<TokenState>,
    /// What somebody has to know before they give it one.
    pub advice: Option<Advice>,
}

/// What came of asking GitHub last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Nothing yet.
    Asking,
    /// It answered. Why not everything is here, if so.
    Answered(Option<Unfinished>),
    /// It was asked too often and named a time. No error, and nobody has to do anything.
    Rests(Timestamp),
    /// Somebody has to do something about the token.
    Token(TokenTrouble),
    Failed(String),
    /// An older Rampe gave its name to a build server, so it counts for nothing.
    NameTaken,
    Unreadable(String),
}

impl Standing {
    pub fn after(unfinished: Option<Unfinished>) -> Self {
        match unfinished {
            Some(Unfinished::AskedTooOften { until }) => Standing::Rests(until),
            other => Standing::Answered(other),
        }
    }

    pub fn failed(e: &Error, words: String) -> Self {
        match e.token_trouble() {
            Some(trouble) => Standing::Token(trouble),
            None => Standing::Failed(words),
        }
    }
}

/// What is wrong with a token, in sentences that fit everywhere in the window.
pub fn trouble(trouble: TokenTrouble) -> &'static str {
    match trouble {
        TokenTrouble::Missing => {
            "GitHub finds no such repository, or it is private. A private one needs a token."
        }
        TokenTrouble::Refused => {
            "GitHub doesn't accept the token. It is wrong, has expired or was taken back."
        }
        TokenTrouble::NotAllowed => {
            "The token isn't allowed to read this repository, or there is none with this name. It needs Contents: read-only for it, and an organization may have to approve that."
        }
        TokenTrouble::Unusable => {
            "The token here can't be used, so GitHub wasn't asked. Its file was changed, or others can read it. Set a token again."
        }
    }
}

impl Repository {
    /// Whether it counts, so that something can be decided about it.
    pub fn counts(&self) -> bool {
        self.linked.is_some() && self.standing != Standing::NameTaken
    }

    /// Whether somebody has to do something in Settings before its releases come again.
    pub fn needs_somebody(&self) -> bool {
        matches!(self.standing, Standing::Token(_))
    }

    /// In a word or two, for the list of releases.
    pub fn word(&self) -> String {
        match &self.standing {
            Standing::Asking => "asking".into(),
            Standing::Answered(_) => "up to date".into(),
            Standing::Rests(until) => format!("rests until {}", clock(*until)),
            Standing::Token(TokenTrouble::Missing) => "needs a token".into(),
            Standing::Token(TokenTrouble::Refused) => "token not accepted".into(),
            Standing::Token(TokenTrouble::NotAllowed) => "token not allowed".into(),
            Standing::Token(TokenTrouble::Unusable) => "token not usable".into(),
            Standing::Failed(_) => "not reachable".into(),
            Standing::NameTaken => "name taken".into(),
            Standing::Unreadable(_) => "not readable".into(),
        }
    }

    /// How it is with it, in sentences.
    pub fn explain(&self, now: Timestamp) -> String {
        let last = |start: String| match self.answered {
            Some(at) => format!("{start} It last answered {}.", heard(at, now)),
            None => start,
        };
        match &self.standing {
            Standing::Asking => "Asking GitHub.".into(),
            Standing::Answered(unfinished) => {
                let answered = match self.answered {
                    Some(at) => format!("GitHub last answered {}.", heard(at, now)),
                    None => "GitHub has answered.".into(),
                };
                let but = match unfinished {
                    None | Some(Unfinished::AskedTooOften { .. }) => {
                        "This window asks it every five minutes."
                    }
                    Some(Unfinished::TooMany) => {
                        "The repository has more releases than Rampe reads, so older ones are missing here."
                    }
                    Some(Unfinished::OutOfTime) => {
                        "Not everything is here yet. The rest comes with the next look."
                    }
                    Some(Unfinished::Unsteady) => {
                        "Its list of releases changed just then, so it is read again with the next look."
                    }
                    Some(Unfinished::Missing) => {
                        "It lists a release and doesn't have its files. It is asked for them again later."
                    }
                };
                format!("{answered} {but}")
            }
            Standing::Rests(until) => last(format!(
                "GitHub answers only so many questions in an hour, so nothing is asked until {}. Then it goes on by itself.",
                clock(*until)
            )),
            Standing::Token(what) => trouble(*what).into(),
            Standing::Failed(reason) => last(format!("{reason} It is asked again by itself.")),
            Standing::NameTaken => format!(
                "A build server has the name {} now, so nothing comes from this repository. Give the build server another name, and it goes on.",
                self.name
            ),
            Standing::Unreadable(reason) => reason.clone(),
        }
    }

    /// Whether there is a token, and since when.
    pub fn about_token(&self, now: Timestamp) -> String {
        let Some(token) = &self.token else {
            return "None. Only a private repository needs one.".into();
        };
        let since = match token.set {
            Some(at) => format!("Set {}", heard(at, now)),
            None => "There is one".into(),
        };
        match token.problem {
            None => format!("{since}. It goes only to GitHub, and is never shown."),
            Some(_) => format!("{since}, and it can't be used."),
        }
    }
}

/// Of a time that is less than a day away, on the clock of this computer.
fn clock(at: Timestamp) -> String {
    let local = at.to_zoned_datetime(TimeZone::system());
    local.strftime("%H:%M").to_string()
}

/// A token on its way from the field to the store. Nothing can print it, and it is the same only
/// as itself.
#[derive(Clone, Debug)]
pub struct Secret(Arc<Token>);

impl PartialEq for Secret {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Secret {}

impl Secret {
    /// What was typed, or why that is no token. The reason never repeats it.
    pub fn read(text: &str) -> Result<Self, String> {
        let token = Token::read(text.as_bytes()).map_err(|e| sentence(&e.message))?;
        Ok(Secret(Arc::new(token)))
    }

    pub(crate) fn token(&self) -> &Token {
        &self.0
    }
}

/// So much of a token says what kind it is.
pub const TOKEN_START: usize = 16;

/// Why somebody should think again about a token that starts like this. Nothing as long as it can
/// still become one that is as it should be.
pub fn token_warning(start: &str) -> Option<String> {
    let start = start.trim_start();
    let kind = TokenType::of(start);
    let mut known = ["github_pat_", "ghp_", "gho_"].into_iter();
    if kind == TokenType::Unknown && known.any(|known| known.starts_with(start)) {
        return None;
    }
    kind.warning().map(sentence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_warning_waits_until_it_is_clear() {
        for fine in ["", " ", "g", "gh", "ghp", "github_", " github_pat_11A"] {
            assert_eq!(token_warning(fine), None, "{fine}");
        }
        for (start, about) in [
            ("ghp_", "a classic token"),
            (" ghp_abc", "a classic token"),
            ("gho_abc", "“gh”"),
            ("x", "“github_pat_”"),
            ("ghs_1", "“github_pat_”"),
        ] {
            let warning = token_warning(start).unwrap();
            assert!(warning.contains(about) && warning.ends_with('.'), "{start}");
        }
    }

    #[test]
    fn a_secret_says_nothing() {
        let secret = Secret::read(" github_pat_TEST\n").unwrap();
        assert!(!format!("{secret:?}").contains("TEST"));
        assert_eq!(secret, secret.clone());
        assert_ne!(secret, Secret::read("github_pat_TEST").unwrap());
        for bad in ["", "TEST two", "TEST\ntwo", &"TEST".repeat(2000)] {
            let reason = Secret::read(bad).unwrap_err();
            assert!(!reason.contains("TEST"), "{reason}");
        }
    }

    #[test]
    fn a_rest_is_no_trouble() {
        let until = Timestamp::UNIX_EPOCH;
        let rests = Standing::after(Some(Unfinished::AskedTooOften { until }));
        assert_eq!(rests, Standing::Rests(until));
        let mut repository = Repository {
            name: "apps".parse().unwrap(),
            linked: None,
            standing: rests,
            looking: false,
            answered: None,
            token: None,
            advice: None,
        };
        assert!(!repository.needs_somebody());
        let text = repository.explain(until);
        assert!(text.contains("goes on by itself") && !text.contains("last answered"));
        repository.standing = Standing::Token(TokenTrouble::Refused);
        assert!(repository.needs_somebody());
    }
}
