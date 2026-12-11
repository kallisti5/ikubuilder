//! Error type used throughout ikubuilder-core.

use std::fmt::Display;
use std::path::PathBuf;

/// The result type used by the core library.
pub type Result<T> = std::result::Result<T, Error>;

/// A single error type for the core.
///
/// The variants are deliberately coarsegrained: callers usually only need to
/// know whether a failure is recoverable, whether it came from the recipe, or
/// whether it came from the environment.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Message(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("HTTP error: {0}")]
    Http(String),

    #[error("recipe error in {path}: {message}")]
    Recipe { path: PathBuf, message: String },

    #[error("dependency resolution failed: {0}")]
    Resolution(String),

    #[error("unsupported operation: {0}")]
    Unsupported(String),

    #[error("{context}: {source}")]
    Context {
        context: String,
        #[source]
        source: Box<Error>,
    },
}

impl Error {
    /// Create a plain message error.
    pub fn msg(message: impl Into<String>) -> Self {
        Error::Message(message.into())
    }

    /// Attach additional context to an error.
    pub fn context(self, context: impl Into<String>) -> Self {
        Error::Context {
            context: context.into(),
            source: Box::new(self),
        }
    }

    /// Create a recipe error.
    pub fn recipe(path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Error::Recipe {
            path: path.into(),
            message: message.into(),
        }
    }
}

/// Convenience trait for attaching context to a [`Result`].
pub trait Context<T> {
    fn context(self, context: impl Into<String>) -> Result<T>;
    fn with_context<F, D>(self, f: F) -> Result<T>
    where
        F: FnOnce() -> D,
        D: Into<String>;
}

impl<T, E> Context<T> for std::result::Result<T, E>
where
    E: Into<Error>,
{
    fn context(self, context: impl Into<String>) -> Result<T> {
        self.map_err(|e| e.into().context(context))
    }

    fn with_context<F, D>(self, f: F) -> Result<T>
    where
        F: FnOnce() -> D,
        D: Into<String>,
    {
        self.map_err(|e| e.into().context(f()))
    }
}

impl From<anyhow::Error> for Error {
    fn from(value: anyhow::Error) -> Self {
        Error::Message(value.to_string())
    }
}

/// Small helper to reduce boilerplate when turning a displayable value into an
/// error.
pub fn err<T>(value: impl Display) -> Result<T> {
    Err(Error::Message(value.to_string()))
}
