//! Model, manifest, signatures, store, sources, runs and cleanup. No UI and no HTTP server.
//!
//! The way from a published release to a running app is a chain of types. Each one can only be
//! made from the one before it, so nothing unverified can run:
//!
//! [`source::TrustedSource`] (pinned keys) → [`release::Release`] (signature checked) →
//! [`store::Build`] (every byte checked and unpacked) → [`run::Running`].
//!
//! ```compile_fail
//! // A release can't be made from a record that nobody checked.
//! fn forge(record: rampe_core::model::ReleaseRecord) -> rampe_core::release::Release {
//!     rampe_core::release::Release { record }
//! }
//! ```

pub mod archive;
pub mod changes;
pub mod cleanup;
pub mod error;
mod files;
pub mod keys;
pub mod manifest;
pub mod model;
pub mod publish;
pub mod release;
pub mod run;
pub mod source;
pub mod store;

pub use error::{Error, Kind, Result};
