//! Error type with the stable failure codes reported through the API (API.md §11).

use std::fmt;

/// Failure codes. The first five are the ones API.md §11 names; the rest are
/// proposed additions (updater/README.md, "Failure codes").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    BadHash,
    BadSignature,
    Rollback,
    WrongProduct,
    NoSpace,
    /// Header, manifest JSON or field values are malformed.
    BadManifest,
    /// A delta's base (`from_sha256`) is not what is installed.
    DeltaBase,
    /// A write the boot-chain guard refused. Never expected from a signed
    /// release; it means a bug or a bad layout file.
    Refused,
    /// Another install is staged or running, or a trial boot is pending.
    Busy,
    /// A service did not come back healthy after a service-scope update; the
    /// previous binary was restored.
    Unhealthy,
    /// A slot install needs our boot script in the environment first
    /// (`dtt-updater arm`, done once by the first install).
    NotArmed,
    /// An add-on for another firmware release than the one running.
    WrongRelease,
    /// Flash, file or environment I/O failed.
    Io,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::BadHash => "bad_hash",
            Code::BadSignature => "bad_signature",
            Code::Rollback => "rollback",
            Code::WrongProduct => "wrong_product",
            Code::NoSpace => "no_space",
            Code::BadManifest => "bad_manifest",
            Code::DeltaBase => "delta_base",
            Code::Refused => "refused",
            Code::Busy => "busy",
            Code::Unhealthy => "unhealthy",
            Code::NotArmed => "not_armed",
            Code::WrongRelease => "wrong_release",
            Code::Io => "io",
        }
    }
}

#[derive(Debug)]
pub struct UpdateError {
    pub code: Code,
    pub message: String,
}

impl UpdateError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        UpdateError {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for UpdateError {}

impl From<std::io::Error> for UpdateError {
    fn from(e: std::io::Error) -> Self {
        UpdateError::new(Code::Io, e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, UpdateError>;

/// Shorthand constructors.
pub fn err<T>(code: Code, message: impl Into<String>) -> Result<T> {
    Err(UpdateError::new(code, message))
}
