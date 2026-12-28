//! Repositories on GitHub in the engine: what the window hears of them, and whom it asks. Without
//! a window, on temporary stores and a small GitHub on loopback.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::github::{Answer, Asked, has_secret};
use common::{Apps, Desk, Machine, asking_every, id, patiently, state, there};
use jiff::Timestamp;
use rampe_core::TokenTrouble;
use rampe_core::github::Unfinished;
use rampe_core::linked::Preparation;
use rampe_core::model::Target;
use rampe_core::repositories::LinkedRepository;
use rampe_core::store::ReleaseRef;
use rampe_core::token::Token;
use rampe_ui::engine::{Event, Pace};
use rampe_ui::model::{Ahead, Intent, Snapshot, State, Where};
use rampe_ui::repository::{Repository, Secret, Standing};

const TOKEN: &str = "github_pat_TEST_b51c7e0d";
const OTHER: &str = "github_pat_TEST_0f4418aa";

fn apps(data: &Snapshot) -> &Repository {
    data.repository(&id("apps")).unwrap()
}

fn stands(data: &Snapshot, standing: &Standing) -> bool {
    let apps = data.repository(&id("apps"));
    apps.is_some_and(|apps| apps.standing == *standing)
}

const ANSWERED: Standing = Standing::Answered(None);

fn has(data: &Snapshot, release: &ReleaseRef) -> bool {
    data.release(release).is_some()
}

/// A computer that added this repository as `apps`.
fn trusting(apps: &Apps) -> (Machine, LinkedRepository) {
    let here = Machine::new();
    let linked = apps.linked("apps");
    here.store.add_repository(&linked).unwrap();
    (here, linked)
}

fn set(linked: &LinkedRepository, token: &str) -> Intent {
    Intent::SetToken(Box::new(linked.clone()), Secret::read(token).unwrap())
}

fn is_list(asked: &Asked) -> bool {
    asked.path.contains("per_page")
}

/// Time for a thread that would do something wrong.
fn a_moment() {
    std::thread::sleep(Duration::from_millis(400));
}

#[test]
fn releases_come_by_themselves_and_start() {
    let apps_there = Apps::new();
    let release = apps_there.give("Painted garden");
    let (here, _) = trusting(&apps_there);
    let mut desk = Desk::with(here.root(), asking_every(Duration::from_millis(100)));
    let data = desk.until("the release", |d| has(d, &release));
    assert_eq!(state(&data, &release), Some(State::Available));
    desk.until_told("New from apps: “Painted garden”");
    let data = desk.until("answered", |d| stands(d, &ANSWERED));
    assert!(apps(&data).answered.is_some() && apps(&data).token.is_none());
    // It is no build server: it keeps nothing that somebody could look at or clean up.
    assert!(data.servers.is_empty());
    assert_eq!(data.storage.len(), 1);

    desk.engine.send(Intent::Download(release.clone()));
    desk.until("ready", |d| state(d, &release) == Some(State::Ready));
    desk.play(&release, "play", None);
    let data = desk.until("ended", |d| d.all_runs().iter().any(|r| !r.is_running()));
    let run = &data.all_runs()[0];
    assert!(run.sending.is_none() && !run.reports);

    // Its files go, and it is still on offer.
    apps_there.github.asked();
    let remove = Intent::Remove(Where::Here, release.clone());
    desk.engine.send(remove);
    desk.until("available again", |d| {
        state(d, &release) == Some(State::Available)
    });
    // GitHub counts each question, and the list is asked for anyway.
    let asked = apps_there.github.asked();
    assert!(asked.iter().all(is_list), "{asked:?}");

    let second = apps_there.give("Second try");
    desk.until("the second", |d| has(d, &second));

    // One that can't be read is no reason to show nothing.
    fs::write(here.root().join("github/broken.toml"), "?").unwrap();
    here.publish("Mine");
    let data = desk.until("all", |d| {
        d.releases().len() == 3 && d.repositories.len() == 2
    });
    let broken = data.repository(&id("broken")).unwrap();
    assert!(matches!(broken.standing, Standing::Unreadable(_)) && !broken.counts());
    assert!(apps(&data).counts());
    desk.engine.send(Intent::ForgetRepository(id("broken")));
    desk.until("without it", |d| d.repositories.len() == 1);
}

/// The mark of the last answer goes along, and an answer that nothing is new shows all the same.
#[test]
fn it_is_asked_again_as_long_as_the_window_is_open() {
    let there = Apps::new();
    let release = there.give("Painted garden");
    let (here, _) = trusting(&there);
    let mut desk = Desk::with(here.root(), asking_every(Duration::from_millis(100)));
    let data = desk.until("the release", |d| has(d, &release) && stands(d, &ANSWERED));
    let first = apps(&data).answered.unwrap();
    there.github.asked();
    desk.until("a later answer", |d| apps(d).answered > Some(first));
    let asked = there.github.asked();
    assert!(asked.iter().all(is_list), "{asked:?}");
    assert!(asked[0].headers.contains_key("if-none-match"));

    drop(desk);
    // It hears within a second that the window is gone.
    std::thread::sleep(Duration::from_millis(1500));
    there.github.asked();
    a_moment();
    assert!(there.github.asked().is_empty());
}

#[test]
fn somebody_who_wants_to_know_now_needs_not_wait() {
    let there = Apps::new();
    let first = there.give("Painted garden");
    let (here, _) = trusting(&there);
    let mut desk = Desk::with(here.root(), patiently());
    desk.until("the release", |d| has(d, &first) && stands(d, &ANSWERED));
    let second = there.give("Second try");
    a_moment();
    there.github.asked();
    // Two presses are one look, or two at most.
    for _ in 0..2 {
        desk.engine.send(Intent::LookNow(id("apps")));
    }
    desk.until("it looks", |d| apps(d).looking);
    let data = desk.until("the second", |d| has(d, &second) && !apps(d).looking);
    let before = apps(&data).answered;
    a_moment();
    there.github.asked();

    // Also if there is nothing, somebody hears that it was looked at.
    desk.engine.send(Intent::LookNow(id("apps")));
    let data = desk.until("another answer", |d| {
        apps(d).answered > before && !apps(d).looking
    });
    assert!(stands(&data, &ANSWERED));
    assert_eq!(there.github.asked().len(), 1);
    // Nobody is asked about one that isn't there.
    desk.engine.send(Intent::LookNow(id("nobody")));
}

#[test]
fn a_rest_that_github_asks_for_is_kept_also_by_look_now() {
    let there = Apps::new();
    let release = there.give("Painted garden");
    there.github.lie(|_| {
        let answer = Answer::new(429).body(r#"{"message": "API rate limit exceeded"}"#);
        Some(answer.header("Retry-After", 2))
    });
    let mut pace = patiently();
    pace.github.least_rest = Duration::from_secs(2);
    let (here, _) = trusting(&there);
    let mut desk = Desk::with(here.root(), pace);
    let rests = |d: &Snapshot| {
        matches!(
            d.repository(&id("apps")).unwrap().standing,
            Standing::Rests(_)
        )
    };
    let data = desk.until("rests", |d| !d.repositories.is_empty() && rests(d));
    let Standing::Rests(until) = apps(&data).standing else {
        unreachable!()
    };
    assert!(!apps(&data).needs_somebody());
    there.github.be_honest();
    there.github.asked();
    desk.engine.send(Intent::LookNow(id("apps")));
    let data = desk.until("still rests", rests);
    assert!(!apps(&data).looking);
    a_moment();
    assert!(there.github.asked().is_empty());
    // It goes on by itself, and nobody was told of an error.
    desk.until("the release", |d| has(d, &release));
    assert!(Timestamp::now().as_second() >= until.as_second());
    assert!(
        desk.told.iter().all(|notice| !notice.bad),
        "{:?}",
        desk.told
    );
}

/// Such a look says nothing about what was known before, and nothing pretends to go on.
#[test]
fn while_github_rests_everything_else_does_too() {
    let there = Apps::new();
    let release = there.give("Painted garden");
    let bad = there.give("Changed on the way");
    there.github.change(|releases| {
        let mut all = releases.iter_mut();
        let bad = all.find(|r| r.tag.ends_with(bad.release.as_str())).unwrap();
        bad.asset("release.json").bytes[20] ^= 1;
    });
    let mut pace = patiently();
    pace.github.least_rest = Duration::from_secs(3600);
    let (here, linked) = trusting(&there);
    let mut desk = Desk::with(here.root(), pace);
    let is_refused = |d: &Snapshot| matches!(state(d, &bad), Some(State::Refused { .. }));
    desk.until("both", |d| has(d, &release) && is_refused(d));

    there.github.lie(|_| Some(Answer::new(429)));
    desk.engine.send(Intent::LookNow(id("apps")));
    let rests = |d: &Snapshot| matches!(apps(d).standing, Standing::Rests(_));
    let data = desk.until("rests", |d| rests(d) && !apps(d).looking);
    assert!(has(&data, &release) && is_refused(&data));

    there.github.be_honest();
    there.github.asked();
    desk.engine.send(Intent::LookNow(id("apps")));
    let court = id("court");
    desk.engine
        .send(Intent::Prepare(id("apps"), court.clone(), Preparation::All));
    // What is due is looked for once a second.
    std::thread::sleep(Duration::from_millis(2500));
    let mut heard = Vec::new();
    while let Ok(event) = desk.events.try_recv() {
        if let Event::Changed(data) = event {
            heard.push(data);
        }
    }
    let last = heard.last().unwrap();
    assert_eq!(last.followed()[0].1.of(&court), Preparation::All);
    assert!(heard.iter().all(|d| rests(d) && !apps(d).looking));
    assert!(there.github.asked().is_empty());

    // The rest is for whoever asked too often. With a token that is somebody else.
    desk.engine.send(set(&linked, TOKEN));
    desk.until("answered", |d| stands(d, &ANSWERED));
}

/// With a refused one GitHub isn't asked for an hour. A new one counts at once.
#[test]
fn another_token_is_tried_at_once() {
    let there = Apps::new();
    let release = there.give("Painted garden");
    there.github.hide(TOKEN);
    let (here, linked) = trusting(&there);
    let mut desk = Desk::with(here.root(), patiently());
    let token = Standing::Token;
    let data = desk.until("none", |d| stands(d, &token(TokenTrouble::Missing)));
    assert!(apps(&data).needs_somebody() && apps(&data).token.is_none());

    desk.engine.send(set(&linked, OTHER));
    let data = desk.until("a wrong one", |d| stands(d, &token(TokenTrouble::Refused)));
    assert!(apps(&data).token.as_ref().unwrap().set.is_some());
    // Bad logins are counted too.
    there.github.asked();
    a_moment();
    assert!(there.github.asked().is_empty());

    desk.engine.send(set(&linked, TOKEN));
    let data = desk.until("the release", |d| has(d, &release));
    assert!(stands(&data, &ANSWERED));
    assert!(apps(&data).token.as_ref().unwrap().problem.is_none());

    // Without it nothing comes any more, and what is here stays.
    desk.engine.send(Intent::RemoveToken(id("apps")));
    let data = desk.until("without", |d| stands(d, &token(TokenTrouble::Missing)));
    assert!(apps(&data).token.is_none() && has(&data, &release));

    // The same from a terminal.
    let secret = Token::read(TOKEN.as_bytes()).unwrap();
    here.store.set_token(&linked, &secret).unwrap();
    let data = desk.until("again", |d| stands(d, &ANSWERED));
    assert!(apps(&data).token.is_some());

    // One that others could read isn't sent, and somebody has to know that.
    let open = std::os::unix::fs::PermissionsExt::from_mode(0o644);
    fs::set_permissions(here.root().join("tokens/apps"), open).unwrap();
    there.github.asked();
    let data = desk.until("open", |d| stands(d, &token(TokenTrouble::Unusable)));
    assert!(there.github.asked().is_empty());
    assert!(apps(&data).token.as_ref().unwrap().problem.is_some());
}

#[test]
fn a_token_that_may_not_read_it_says_so() {
    let there = Apps::new();
    there.github.lie(|_| Some(Answer::new(403)));
    let (here, linked) = trusting(&there);
    let mut desk = Desk::with(here.root(), patiently());
    // Without a token this is no question of one.
    desk.until("an error", |d| {
        let apps = d.repository(&id("apps"));
        apps.is_some_and(|apps| matches!(apps.standing, Standing::Failed(_)))
    });
    desk.engine.send(set(&linked, TOKEN));
    let allowed = Standing::Token(TokenTrouble::NotAllowed);
    desk.until("not allowed", |d| stands(d, &allowed));
}

/// Everything that the engine says while somebody sets a token, and it goes wrong in every way.
#[test]
fn a_token_is_nowhere_but_in_its_file() {
    let there = Apps::new();
    let release = there.give("Painted garden");
    there.github.hide(TOKEN);
    let (here, linked) = trusting(&there);
    let intents = [set(&linked, TOKEN), set(&linked, OTHER)];
    let mut desk = Desk::with(here.root(), patiently());
    let mut said = vec![format!("{intents:?} {intents:#?}")];
    let mut hear = |desk: &mut Desk, what: &str, fits: &dyn Fn(&Snapshot) -> bool| {
        for _ in 0..3000 {
            match desk.events.try_recv() {
                Ok(Event::Notice(notice)) => said.push(format!("{notice:?}")),
                Ok(Event::Leaving(leaving)) => said.push(format!("{leaving:?}")),
                Ok(Event::Changed(data)) => {
                    said.push(format!("{data:?}"));
                    let words = data.repositories.iter();
                    said.extend(words.map(|r| {
                        let now = Timestamp::now();
                        [r.word(), r.explain(now), r.about_token(now)].join("\n")
                    }));
                    if fits(&data) {
                        return;
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        panic!("never: {what}");
    };
    let [good, wrong] = intents;
    desk.engine.send(good.clone());
    hear(&mut desk, "the release", &|d| has(d, &release));
    desk.engine.send(Intent::Download(release.clone()));
    hear(&mut desk, "ready", &|d| {
        state(d, &release) == Some(State::Ready)
    });
    desk.play(&release, "play", None);
    hear(&mut desk, "ended", &|d| {
        d.all_runs().iter().any(|r| !r.is_running())
    });
    desk.engine
        .send(Intent::Remove(Where::Here, release.clone()));
    hear(&mut desk, "away", &|d| {
        state(d, &release) == Some(State::Available)
    });

    // It is taken back while a release is about to be downloaded. The source hears of it at once.
    there.github.hide("another");
    desk.engine.send(Intent::Download(release.clone()));
    let refused = Standing::Token(TokenTrouble::Refused);
    hear(&mut desk, "a problem", &|d| {
        d.release(&release).unwrap().problem.is_some()
    });
    hear(&mut desk, "refused", &|d| stands(d, &refused));
    desk.engine.send(wrong);
    hear(&mut desk, "refused too", &|d| {
        stands(d, &refused) && !apps(d).looking
    });
    // The repository is gone before the token arrives.
    desk.engine
        .send(Intent::RenameRepository(id("apps"), id("games")));
    desk.engine.send(good);
    hear(&mut desk, "renamed", &|d| {
        d.repository(&id("games"))
            .is_some_and(|r| r.standing == refused)
    });
    let tokens = here.root().join("tokens");
    let kept: Vec<_> = fs::read_dir(&tokens).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1);
    assert!(
        fs::read(tokens.join("games"))
            .unwrap()
            .ends_with(format!("{OTHER}\n").as_bytes())
    );

    let said = said.join("\n");
    assert!(said.contains("That wasn't saved."), "it was told");
    assert!(!said.contains("rampe source"), "nobody has a terminal here");
    let sent = there.github.check_tokens([TOKEN, OTHER]);
    assert!(sent.iter().all(|times| *times > 0), "{sent:?}");
    for secret in [TOKEN, OTHER] {
        assert!(!has_secret(said.as_bytes(), secret));
        for dir in [here.dir.path(), there.publisher.dir.path()] {
            // The store calls itself by the real path. On a Mac the temporary directory is
            // behind a link.
            let dir = fs::canonicalize(dir).unwrap();
            let found = places_of(&dir, &tokens, secret);
            assert!(found.is_empty(), "besides {tokens:?} also in {found:?}");
        }
    }
}

/// Every file and directory below `dir` that has the secret in it or in its name. What is in
/// `except` doesn't count.
fn places_of(dir: &Path, except: &Path, secret: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let in_name = has_secret(entry.file_name().as_encoded_bytes(), secret);
        let in_file = || has_secret(&fs::read(&path).unwrap_or_default(), secret);
        if path != except && path.is_dir() {
            found.extend(places_of(&path, except, secret));
        }
        if in_name || (!path.is_dir() && in_file()) {
            found.push(path);
        }
    }
    found
}

/// Lets a question wait until the test says so.
fn hold(apps: &Apps) -> Arc<AtomicBool> {
    let open = Arc::new(AtomicBool::new(false));
    let (github, waits) = (apps.github.clone(), open.clone());
    apps.github.lie(move |asked| {
        while !waits.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Some(github.honest(asked))
    });
    open
}

fn wait_for_a_question(apps: &Apps) {
    for _ in 0..1000 {
        if !apps.github.asked().is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("nobody asked");
}

#[test]
fn a_repository_can_get_another_name_while_it_is_asked() {
    let there_apps = Apps::new();
    let release = there_apps.give("Painted garden");
    let (here, _) = trusting(&there_apps);
    let open = hold(&there_apps);
    let mut desk = Desk::with(here.root(), patiently());
    desk.until("asked", |d| stands(d, &Standing::Asking));
    wait_for_a_question(&there_apps);
    desk.engine
        .send(Intent::RenameRepository(id("apps"), id("games")));
    desk.until("renamed", |d| d.repository(&id("games")).is_some());
    open.store(true, Ordering::Relaxed);
    let data = desk.until("the release", |d| has(d, &there("games", &release)));
    // What the first question brought belongs to nobody.
    assert!(!has(&data, &release) && data.repository(&id("apps")).is_none());
    assert_eq!(data.repositories.len(), 1);
    a_moment();
    assert!(
        desk.told.iter().all(|notice| !notice.bad),
        "{:?}",
        desk.told
    );
    assert!(!here.root().join("releases/apps").exists());

    // A name that something else has is refused, and everything stays as it is.
    let lab = Machine::new().serve("lab");
    here.store.add_source(&lab).unwrap();
    desk.engine
        .send(Intent::RenameRepository(id("games"), id("lab")));
    desk.until_told("There is a source “lab” already.");
}

#[test]
fn a_repository_can_go_while_it_is_asked() {
    let there = Apps::new();
    let release = there.give("Painted garden");
    let (here, _) = trusting(&there);
    let open = hold(&there);
    let mut desk = Desk::with(here.root(), patiently());
    desk.until("asked", |d| stands(d, &Standing::Asking));
    wait_for_a_question(&there);
    desk.engine.send(Intent::ForgetRepository(id("apps")));
    desk.until("removed", |d| {
        d.repositories.is_empty() && d.sources.is_empty()
    });
    open.store(true, Ordering::Relaxed);
    a_moment();
    assert!(there.github.asked().iter().all(is_list));
    assert!(!here.root().join("releases/apps").exists());
    desk.until_told("apps is not trusted any more.");
    assert!(
        desk.told.iter().all(|notice| !notice.bad),
        "{:?}",
        desk.told
    );

    // Added again it starts from nothing.
    let linked = there.linked("apps");
    desk.engine.send(Intent::AddRepository(Box::new(linked)));
    desk.until("the release", |d| has(d, &release));
}

/// Only an older Rampe does that. The build server has the name then, and what is said about it is
/// not said about the repository.
#[test]
fn a_build_server_can_take_its_name() {
    let there_apps = Apps::new();
    let release = there_apps.give("Painted garden");
    let (here, linked) = trusting(&there_apps);
    let secret = Token::read(TOKEN.as_bytes()).unwrap();
    here.store.set_token(&linked, &secret).unwrap();
    let mut desk = Desk::with(here.root(), asking_every(Duration::from_millis(100)));
    desk.until("the release", |d| has(d, &release));

    let lab = Machine::new();
    let other = there("apps", &lab.publish("From the lab"));
    let server = lab.serve("apps");
    let text = format!(
        "url = \"{}\"\nkeys = [\"{}\"]\nreports = true\n",
        server.url, server.keys[0]
    );
    fs::create_dir_all(here.root().join("sources")).unwrap();
    fs::write(here.root().join("sources/apps.toml"), text).unwrap();
    let data = desk.until("taken", |d| has(d, &other));
    assert!(stands(&data, &Standing::NameTaken) && !apps(&data).counts());
    assert_eq!(data.followed().len(), 1);
    // Nobody asks GitHub for it, and nothing that is meant for it gets to the build server.
    std::thread::sleep(Duration::from_millis(1200));
    there_apps.github.asked();
    for intent in [
        Intent::LookNow(id("apps")),
        set(&linked, OTHER),
        Intent::ForgetRepository(id("apps")),
        Intent::RenameRepository(id("apps"), id("games")),
    ] {
        desk.engine.send(intent);
    }
    a_moment();
    assert!(there_apps.github.asked().is_empty());
    assert_eq!(here.store.source(&id("apps")).unwrap(), server);
    assert_eq!(there_apps.github.check_tokens([TOKEN, OTHER])[1], 0);

    desk.engine
        .send(Intent::RenameServer(id("apps"), id("lab")));
    let data = desk.until("both", |d| {
        has(d, &there("lab", &other)) && has(d, &release) && stands(d, &ANSWERED)
    });
    assert_eq!(data.followed().len(), 2);
    assert!(there_apps.github.check_token(TOKEN) > 0);
}

/// Neither one that says nothing nor one that fails keeps the others waiting.
#[test]
fn one_repository_holds_up_no_other_source() {
    let [silent, broken, fine] = [(), (), ()].map(|()| Apps::new());
    let lab = Machine::new();
    let of_lab = there("lab", &lab.publish("From the lab"));
    let of_fine = there("fine", &fine.give("Painted garden"));
    let here = Machine::new();
    for (name, apps) in [("silent", &silent), ("broken", &broken), ("fine", &fine)] {
        here.store.add_repository(&apps.linked(name)).unwrap();
    }
    here.store.add_source(&lab.serve("lab")).unwrap();
    let open = hold(&silent);
    broken.github.lie(|_| Some(Answer::new(500)));
    let mut pace = patiently();
    pace.github.patience.answer = Duration::from_secs(60);
    let mut desk = Desk::with(here.root(), pace);
    let data = desk.until("both", |d| has(d, &of_lab) && has(d, &of_fine));
    let of = |data: &Snapshot, name| data.repository(&id(name)).unwrap().standing.clone();
    assert_eq!(of(&data, "silent"), Standing::Asking);
    let data = desk.until("an error", |d| {
        matches!(of(d, "broken"), Standing::Failed(_)) && of(d, "fine") == ANSWERED
    });
    assert!(!data.repository(&id("broken")).unwrap().needs_somebody());
    desk.engine.send(Intent::Download(of_fine.clone()));
    desk.until("ready", |d| state(d, &of_fine) == Some(State::Ready));
    // As soon as it is well again it says so by itself.
    broken.github.be_honest();
    desk.until("back", |d| of(d, "broken") == ANSWERED);
    open.store(true, Ordering::Relaxed);
}

#[test]
fn its_releases_are_prepared_like_those_of_a_build_server() {
    let there = Apps::new();
    let old = there.give("Painted garden");
    let (here, _) = trusting(&there);
    let mut desk = Desk::with(here.root(), asking_every(Duration::from_millis(100)));
    desk.until("the release", |d| has(d, &old));
    let court = id("court");
    desk.engine.send(Intent::Prepare(
        id("apps"),
        court.clone(),
        Preparation::Newest,
    ));
    let data = desk.until("prepared", |d| {
        d.release(&old).unwrap().ahead == Some(Ahead::Done)
    });
    assert_eq!(state(&data, &old), Some(State::Ready));
    let preparing = data.followed()[0].1.clone();
    assert_eq!(preparing.of(&court), Preparation::Newest);
    let new = there.give("Second try");
    desk.until("the new one too", |d| {
        d.release(&new)
            .is_some_and(|r| r.ahead == Some(Ahead::Done))
    });

    // Changing that is no reason to ask everything again.
    desk.engine.send(Intent::Prepare(
        id("apps"),
        court.clone(),
        Preparation::Nothing,
    ));
    desk.until("nothing", |d| {
        d.followed()[0].1.of(&court) == Preparation::Nothing
    });
    let third = there.give("Third time");
    let data = desk.until("the third", |d| has(d, &third));
    assert_eq!(state(&data, &third), Some(State::Available));
    a_moment();
    let trusted = here.store.trusted(&id("apps")).unwrap();
    let release = trusted.release(&third.app, &third.release).unwrap();
    let state = here.store.state(&release, &Target::current());
    assert_eq!(state, rampe_core::store::State::Available);
}

/// It says why not everything is here, which is no error either.
#[test]
fn files_that_are_not_there_yet_are_no_error() {
    let there = Apps::new();
    let release = there.give("Painted garden");
    there
        .github
        .lie(|asked| asked.path.contains("/assets/").then(|| Answer::new(404)));
    let (here, _) = trusting(&there);
    let mut pace: Pace = patiently();
    pace.github.missing_rest = Duration::from_secs(3600);
    let mut desk = Desk::with(here.root(), pace);
    let missing = Standing::Answered(Some(Unfinished::Missing));
    let data = desk.until("missing", |d| stands(d, &missing));
    assert!(!has(&data, &release));
    there.github.be_honest();
    // Whoever wants to know now doesn't wait for the hour that it rests.
    desk.engine.send(Intent::LookNow(id("apps")));
    desk.until("the release", |d| has(d, &release) && stands(d, &ANSWERED));
}
