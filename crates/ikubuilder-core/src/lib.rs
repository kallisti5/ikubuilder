//! Core library for `ikubuilder`.
//!
//! The crate is intentionally split into small modules that mirror the
//! concepts of the HaikuPorts world:
//!
//! * [`config`] — `haikuports.conf` handling
//! * [`recipe`] / [`recipe_parser`] — recipe attribute schema and evaluation
//! * [`port`] — a concrete recipe/version pair, its packages and sources
//! * [`repository`] — scanning a ports tree and answering queries
//! * [`dependency`] — `.DependencyInfo`, provides matching and build ordering
//! * [`build`] — the fetch/unpack/patch/build/install/package pipeline
//!
//! Recipes are, by design, shell scripts. Like the original HaikuPorter we
//! evaluate them with `bash` and then turn the resulting environment into a
//! strongly typed model. Keeping that boundary explicit makes the rest of the
//! library ordinary, testable Rust.

pub mod architecture;
pub mod build;
pub mod config;
pub mod dependency;
pub mod error;
pub mod jail;
pub mod package;
pub mod platform;
pub mod policy;
pub mod port;
pub mod recipe;
pub mod recipe_parser;
pub mod repository;
pub mod sandbox;
pub mod scriptlets;
pub mod shell;
pub mod source;
pub mod util;
pub mod version;

pub use error::{Error, Result};

/// The recipe format version supported by this implementation.
pub const RECIPE_FORMAT_VERSION: u64 = 1;
