use core::fmt;
use core::str::FromStr;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Supported canonical URI schemes in slimvim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UriScheme {
    File,
    Mem,
}

impl UriScheme {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Mem => "mem",
        }
    }
}

/// Errors produced when parsing or constructing a canonical `Uri`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum UriError {
    #[error("missing or unsupported URI scheme (expected file:// or mem://)")]
    UnsupportedScheme,
    #[error("URI path cannot be empty")]
    EmptyPath,
    #[error("file:// URI path must be absolute: {0}")]
    RelativeFilePath(String),
    #[error("URI contains control characters")]
    ControlCharacters,
}

/// Canonical resource identifier supporting `file://` and `mem://` schemes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Uri {
    raw: String,
    scheme: UriScheme,
    path_start: usize,
}

impl Uri {
    /// Parse a canonical `file://` or `mem://` URI string.
    pub fn parse(raw: &str) -> Result<Self, UriError> {
        if raw.chars().any(char::is_control) {
            return Err(UriError::ControlCharacters);
        }
        if let Some(rest) = raw.strip_prefix("file://") {
            return Self::from_file_rest(rest);
        }
        if let Some(rest) = raw.strip_prefix("mem://") {
            return Self::mem(rest);
        }
        Err(UriError::UnsupportedScheme)
    }

    /// Construct a `file://` URI from an absolute filesystem path (or `file://` URI).
    pub fn file(path: &str) -> Result<Self, UriError> {
        if path.chars().any(char::is_control) {
            return Err(UriError::ControlCharacters);
        }
        let stripped = path.strip_prefix("file://").unwrap_or(path);
        Self::from_file_rest(stripped)
    }

    fn from_file_rest(rest: &str) -> Result<Self, UriError> {
        if rest.is_empty() {
            return Err(UriError::EmptyPath);
        }
        if !rest.starts_with('/') {
            return Err(UriError::RelativeFilePath(rest.to_owned()));
        }
        Ok(Self {
            raw: format!("file://{rest}"),
            scheme: UriScheme::File,
            path_start: "file://".len(),
        })
    }

    /// Construct an editor-local `mem://` URI from a non-empty identifier.
    pub fn mem(id: &str) -> Result<Self, UriError> {
        if id.chars().any(char::is_control) {
            return Err(UriError::ControlCharacters);
        }
        let stripped = id.strip_prefix("mem://").unwrap_or(id);
        if stripped.is_empty() {
            return Err(UriError::EmptyPath);
        }
        Ok(Self {
            raw: format!("mem://{stripped}"),
            scheme: UriScheme::Mem,
            path_start: "mem://".len(),
        })
    }

    #[must_use]
    pub const fn scheme(&self) -> UriScheme {
        self.scheme
    }

    #[must_use]
    pub const fn is_file(&self) -> bool {
        matches!(self.scheme, UriScheme::File)
    }

    #[must_use]
    pub const fn is_mem(&self) -> bool {
        matches!(self.scheme, UriScheme::Mem)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    #[must_use]
    pub fn path(&self) -> &str {
        self.raw.get(self.path_start..).unwrap_or("")
    }
}

impl fmt::Display for Uri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl FromStr for Uri {
    type Err = UriError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for Uri {
    type Error = UriError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<Uri> for String {
    fn from(value: Uri) -> Self {
        value.raw
    }
}
