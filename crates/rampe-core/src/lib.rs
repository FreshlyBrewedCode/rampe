//! Model, manifest, signatures, store, sources, runs and cleanup. No UI and no HTTP server, only
//! the client of one.
//!
//! The way from a published release to a running app is a chain of types. Each one can only be
//! made from the one before it, so nothing unverified can run:
//!
//! [`source::TrustedSource`] (pinned keys) → [`release::Release`] (signature checked) →
//! [`store::Build`] (every byte checked and unpacked) → [`run::Running`].
//!
//! What was built on this computer has a type of its own, [`made::LocalBuild`]. The release says
//! who wrote its source, and nobody has signed what came of that, so it never becomes a `Build`.
//!
//! ```compile_fail
//! // A release can't be made from a record that nobody checked.
//! fn forge(record: rampe_core::model::ReleaseRecord) -> rampe_core::release::Release {
//!     rampe_core::release::Release { record }
//! }
//! ```
//!
//! ```compile_fail,E0308
//! // What was built here can't be started as something that was published.
//! fn pass(store: &rampe_core::store::Store, made: rampe_core::made::LocalBuild) {
//!     let _ = rampe_core::run::start(store, made, Default::default(), None);
//! }
//! ```
//!
//! ```compile_fail,E0277
//! // It can't be turned into that either.
//! fn turn(made: rampe_core::made::LocalBuild) -> rampe_core::store::Build {
//!     made.into()
//! }
//! ```
//!
//! ```compile_fail,E0451
//! // It comes from the store, which asks for the permission.
//! fn forge(release: rampe_core::release::Release) -> rampe_core::made::LocalBuild {
//!     rampe_core::made::LocalBuild { release, ..unimplemented!() }
//! }
//! ```
//!
//! A [`token::Token`] gets into no message, no document and no comparison:
//!
//! ```compile_fail,E0277
//! fn show(token: rampe_core::token::Token) -> String {
//!     format!("{token}")
//! }
//! ```
//!
//! ```compile_fail,E0277
//! fn write(token: rampe_core::token::Token) -> serde_json::Value {
//!     serde_json::json!({"token": token})
//! }
//! ```
//!
//! ```compile_fail,E0369
//! fn compare(one: rampe_core::token::Token, other: rampe_core::token::Token) -> bool {
//!     one == other
//! }
//! ```
//!
//! ```compile_fail,E0616
//! fn take(token: rampe_core::token::Token) -> String {
//!     token.0
//! }
//! ```

pub mod ahead;
pub mod archive;
pub mod building;
pub mod changes;
pub mod cleanup;
pub mod downloads;
pub mod error;
pub mod export;
mod files;
mod git;
pub mod github;
pub mod keys;
pub mod link;
pub mod linked;
pub mod login;
pub mod made;
pub mod manifest;
pub mod model;
pub mod project;
pub mod publish;
pub mod release;
pub mod report;
pub mod repositories;
pub mod run;
pub mod server;
pub mod source;
pub mod store;
pub mod sync;
pub mod token;
pub mod worktree;

pub use error::{Error, Kind, Misfit, NoFit, Result, TokenTrouble};
