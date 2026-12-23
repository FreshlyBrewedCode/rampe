//! What the commands about sources say and ask when the source is a repository on GitHub, and
//! giving a release away as files for one.

use std::path::Path;

use rampe_core::github::{Repository, tag};
use rampe_core::keys::PublicKey;
use rampe_core::link::{Link, ServerUrl};
use rampe_core::linked::Linked;
use rampe_core::model::{Id, size_text};
use rampe_core::repositories::{Added, KnownRepository, LinkedRepository};
use rampe_core::store::{ReleaseRef, Store};
use rampe_core::{Error, Result};
use serde_json::{Value, json};

use crate::output::{self, Output};

pub fn name_for(repository: &Repository, name: Option<Id>) -> Result<Id> {
    let name = name.or_else(|| repository.suggested_name());
    name.ok_or_else(|| {
        Error::invalid(format!(
            "{repository} doesn't suggest a name, choose one with --name"
        ))
    })
}

/// The link that makes a launcher trust what this machine signed in a repository.
pub fn invite(store: &Store, repository: Repository, name: Option<Id>) -> Result<Output> {
    let key = store.public_key()?;
    let link = Link::Repository {
        name: name_for(&repository, name)?,
        repository,
        key: key.clone(),
    };
    Ok(output::invite(&link, &key))
}

/// The build server with this name, for what only a build server can do.
pub fn build_server(store: &Store, name: &Id) -> Result<Linked> {
    match store.added(name)? {
        Added::Server(linked) => Ok(linked),
        Added::GitHub(linked) => Err(Error::invalid(format!(
            "`{name}` is {} on GitHub, and that is only possible with a build server",
            linked.repository
        ))),
    }
}

/// Says which repositories count for nothing now, and why.
pub fn warn(unusable: &[KnownRepository]) {
    for known in unusable {
        eprint!("{}", output::printable(&problem_line(known)));
    }
}

/// Those that count for nothing.
pub fn unusable(store: &Store) -> Result<Vec<KnownRepository>> {
    let mut known = store.repositories()?;
    known.retain(|known| known.problem.is_some());
    Ok(known)
}

fn problem_line(known: &KnownRepository) -> String {
    let problem = known.problem.as_deref().unwrap_or_default();
    format!(
        "warning: the repository `{}` is left out: {}\n",
        known.name,
        output::continued(problem)
    )
}

pub fn unusable_json(unusable: &[KnownRepository]) -> Value {
    let json = unusable.iter().map(|known| {
        let repository = known.linked.as_ref().map(|linked| &linked.repository);
        json!({"name": known.name, "repository": repository, "problem": known.problem})
    });
    json.collect()
}

pub fn source_json(store: &Store, source: &LinkedRepository) -> Value {
    let key = |k: &PublicKey| json!({"key": k.to_string(), "id": k.id()});
    let keys: Vec<_> = source.keys.iter().map(key).collect();
    let token = store.token_state(source);
    let token = token.map(|token| json!({"set": token.set, "problem": token.problem}));
    json!({
        "name": source.name,
        "kind": "github",
        "url": null,
        "repository": source.repository,
        "api": source.api,
        "token": token,
        "keys": keys,
        "reports": false,
        "prepare": {},
        "prepare_new_apps": "nothing",
    })
}

/// Whether it has a token, and nothing about that. After its name or some space.
pub fn token_use(store: &Store, source: &LinkedRepository) -> String {
    let Some(token) = store.token_state(source) else {
        return "is read without a token, so it has to be public".into();
    };
    let since = token.set.map(output::time);
    let since = since.map_or_else(String::new, |at| format!(", set {at}"));
    match token.problem {
        None => format!("is read with a token{since}"),
        Some(why) => format!(
            "has a token{since}, but it can't be used: {}",
            output::continued(&why)
        ),
    }
}

/// Where it is, for people.
pub fn place(source: &LinkedRepository) -> String {
    match source.api == ServerUrl::github() {
        true => format!("{} on GitHub", source.repository),
        false => format!("{} at {}", source.repository, source.api),
    }
}

/// Writes a release into a new directory, for `scripts/publish-github` or anything else that can
/// put files somewhere.
pub fn export(store: &Store, release: &str, dir: &Path) -> Result<Output> {
    let found = store.find(release)?;
    let source = store.trusted(&found.source)?;
    let release = source.release(&found.app, &found.release)?;
    let exported = store.export(&release, dir)?;
    let name = ReleaseRef::from(&release);
    let tag = tag(&name.app, &name.release);
    if exported.has_source {
        eprintln!(
            "warning: the source of the app is among the files. Everybody who can read the repository can read it"
        );
    }
    let bytes = exported.files.iter().map(|(_, size)| size).sum();
    let text = format!(
        "exported {name} to {}, {} files with {}\nits tag on GitHub is {tag}\n",
        dir.display(),
        exported.files.len(),
        size_text(bytes)
    );
    let files = exported.files.iter();
    let files: Vec<_> = files
        .map(|(name, size)| json!({"name": name, "size": size}))
        .collect();
    let json = json!({
        "source": name.source, "app": name.app, "release": name.release, "tag": tag,
        "dir": dir, "files": files, "has_source": exported.has_source,
    });
    Ok(Output::new(json, text))
}
