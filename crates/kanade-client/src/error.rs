//! Why a client does not start, for programs that react to it.

use std::fmt;

/// What a program can do something about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// A setting is missing or wrong.
    Config,
    /// It cannot listen, most likely because the port is taken.
    Listen,
    /// libcronet cannot be loaded or does not start.
    Libcronet,
    /// The server does not answer, or its certificate is not the right one.
    Unreachable,
    /// Something answers, but it does not accept the user name and password
    /// or is no kanade server. Servers do not tell which.
    Refused,
}

/// Shows its causes too, on one line.
#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
    cause: anyhow::Error,
}

impl Error {
    pub(crate) fn new(kind: ErrorKind, cause: impl Into<anyhow::Error>) -> Self {
        let cause = cause.into();
        Self { kind, cause }
    }

    pub fn kind(&self) -> ErrorKind {
        self.kind
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#}", self.cause)
    }
}

impl std::error::Error for Error {}

pub(crate) trait Kind<T> {
    fn kind(self, kind: ErrorKind) -> Result<T, Error>;
}

impl<T, E: Into<anyhow::Error>> Kind<T> for Result<T, E> {
    fn kind(self, kind: ErrorKind) -> Result<T, Error> {
        self.map_err(|e| Error::new(kind, e))
    }
}
