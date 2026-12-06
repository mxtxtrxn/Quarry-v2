use std::fmt;

/// Errors returned by the reader, the writer and the command line front end.
#[derive(Debug)]
pub enum Error {
    /// An operating system level failure.
    Io(std::io::Error),
    /// A structural problem with a segment file.
    Format(String),
    /// A checksum or consistency check failed.
    Corrupt(String),
    /// The caller asked for something the tool cannot do.
    Usage(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "io error: {e}"),
            Error::Format(m) => write!(f, "format error: {m}"),
            Error::Corrupt(m) => write!(f, "corrupt segment: {m}"),
            Error::Usage(m) => write!(f, "usage error: {m}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
