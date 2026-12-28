//! The launcher window.
//!
//! `load` turns the store into the plain data of `model`, `repository`, `settings` and `project`. `engine`
//! does what a person asked for on threads of its own and sends new data. `view` draws the data and
//! sends intents. Only `view`, `app`, `theme` and `assets` know GPUI. `docs/ui.md` has more.

pub mod app;
pub mod assets;
pub mod engine;
pub mod instance;
pub mod load;
pub mod model;
pub mod project;
pub mod repository;
pub mod settings;
pub mod theme;
pub mod view;
