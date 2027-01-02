//! One error enum decides everything: variant to code, code to HTTP status
//! and exit code, each in an exhaustive `match`.
//!
//! Governing: the error envelope is cairn's shape, so one client library
//! reads both stacks.
//!
//! @joestump-agent 12/26/2026 - Added with the scaffold.
//! @joestump-agent 12/26/2026 - Added `code()` as a fieldless contract and
//!   `Code::status()` beside `Code::exit()`, so the server and the CLI
//!   cannot drift.
//! @joestump 12/29/2026 - Added the unauthorized code for the trace receiver.
//! @joestump 12/29/2026 - Added the unsupported media type refusal for
//!   OTLP encodings the trace receiver cannot decode.
//!
//! @joestump-agent 12/30/2026 - Added with issue #8: the search error, for
//!   a graph that holds no run under the trace asked for, or holds one
//!   without the vector the search queries.
//! @joestump 01/01/2027 - Added the upstream code for the run-outcome hook
//!   (issue #26), for an endpoint that refused the export or was unreachable.
//! @joestump 1/1/2027 - Added the bad-request code for a query parameter the
//!   route cannot use (`GET /v1/runs?limit=`).
//! @joestump 01/01/2027 - Added the forbidden code (issue #39): a valid token
//!   without the route's scope is refused 403, not 401.
use std::path::PathBuf;

use thiserror::Error;

/// The public contract: a fieldless enum with a status and an exit code.
/// Each `match` has no `_` arm, so a new code does not compile until
/// someone decides both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    /// Configuration could not be read or parsed.
    Config,
    /// A request did not present a valid writer token.
    Unauthorized,
    /// A valid token that lacks the scope the route requires.
    Forbidden,
    /// The Engram database refused or failed.
    Database,
    /// A request body was not a well-formed OTLP export.
    MalformedExport,
    /// An evaluation could not be built from what was given.
    InvalidEvaluation,
    /// Writing to the database timed out.
    DatabaseTimeout,
    /// The request named an OTLP encoding the receiver does not accept.
    UnsupportedMediaType,
    /// A body axum refused: not JSON, or the wrong shape.
    BodyRefused,
    /// A body over the size limit.
    BodyTooLarge,
    /// A request parameter was malformed or out of the accepted range.
    BadRequest,
    /// No such route.
    NoRoute,
    /// The run-outcome endpoint refused the export or could not be reached.
    Upstream,
    /// A panic in a handler.
    Panic,
}

impl Code {
    /// The fixed message a client sees. The `Display` text of `Error`
    /// never leaves the process.
    pub fn message(self) -> &'static str {
        match self {
            Code::Config => "invalid configuration",
            Code::Unauthorized => "a valid writer token is required",
            Code::Forbidden => "the token lacks the scope this route requires",
            Code::Database => "database unavailable",
            Code::MalformedExport => "the export was not valid OTLP",
            Code::InvalidEvaluation => "the evaluation was invalid",
            Code::DatabaseTimeout => "database write timed out",
            Code::UnsupportedMediaType => "the content type was not supported",
            Code::BodyRefused => "the request body was refused",
            Code::BodyTooLarge => "the request body was too large",
            Code::BadRequest => "the request parameter was invalid",
            Code::NoRoute => "no such route",
            Code::Upstream => "the run endpoint refused the export",
            Code::Panic => "internal error",
        }
    }

    /// The HTTP status a client receives.
    pub fn status(self) -> u16 {
        match self {
            Code::Config => 500,
            Code::Unauthorized => 401,
            Code::Forbidden => 403,
            Code::Database => 503,
            Code::MalformedExport => 400,
            Code::InvalidEvaluation => 400,
            Code::DatabaseTimeout => 503,
            Code::UnsupportedMediaType => 415,
            Code::BodyRefused => 400,
            Code::BodyTooLarge => 413,
            Code::BadRequest => 400,
            Code::NoRoute => 404,
            Code::Upstream => 502,
            Code::Panic => 500,
        }
    }

    /// The exit code the CLI returns. The table is cairn's.
    pub fn exit(self) -> i32 {
        match self {
            Code::Config => 2,
            Code::Unauthorized => 3,
            Code::Forbidden => 3,
            Code::Database => 1,
            Code::MalformedExport => 2,
            Code::InvalidEvaluation => 2,
            Code::DatabaseTimeout => 1,
            Code::UnsupportedMediaType => 2,
            Code::BodyRefused => 2,
            Code::BodyTooLarge => 2,
            Code::BadRequest => 2,
            Code::NoRoute => 5,
            Code::Upstream => 1,
            Code::Panic => 1,
        }
    }
}

/// Every failure the binary reports. The client sees the code's fixed
/// message; the log sees the cause.
#[derive(Debug, Error)]
pub enum Error {
    /// Configuration could not be read or parsed.
    #[error("invalid configuration")]
    Config {
        #[from]
        source: ConfigError,
    },
    /// A request did not present a valid writer token.
    #[error("a valid writer token is required")]
    Unauthorized,
    /// A valid token without the scope the route requires.
    #[error("the token lacks the {0} scope")]
    Forbidden(crate::auth::Scope),
    /// The Engram database refused or failed.
    #[error("database: {0}")]
    Database(#[from] engram::Error),
    /// A request body was not a well-formed OTLP export.
    #[error("malformed export: {0}")]
    MalformedExport(String),
    /// An evaluation could not be built from what was given.
    #[error("invalid evaluation: {0}")]
    InvalidEvaluation(String),
    /// Writing to the database timed out.
    #[error("database write timed out")]
    DatabaseTimeout,
    /// The request named an unsupported OTLP encoding.
    #[error("unsupported content type")]
    UnsupportedMediaType,
    /// A body axum refused: not JSON, or the wrong shape.
    #[error("body refused: {0}")]
    BodyRefused(String),
    /// A body over the size limit.
    #[error("body too large")]
    BodyTooLarge,
    /// A handler panicked.
    #[error("a handler panicked")]
    Panic,
    /// A command that reads the graph was given no data directory.
    #[error("no database: pass --data-dir or set LATTICE_DB__PATH")]
    NoDatabase,
    /// The signal handlers could not be installed.
    #[error("could not install signal handlers: {0}")]
    Signals(std::io::Error),
    /// A request parameter was malformed or out of the accepted range.
    #[error("bad request: {0}")]
    BadRequest(String),
    /// No such route.
    #[error("no such route")]
    NoRoute,
    /// Could not bind the listener.
    #[error("could not listen on {0}")]
    Listen(String),
    /// The graph could not serve a search: no run under that trace id, or a
    /// run without the vector the search queries.
    #[error("search: {0}")]
    Search(String),
    /// The run-outcome endpoint refused the export or could not be reached.
    #[error("the run endpoint: {0}")]
    Upstream(String),
}

impl Error {
    /// The code a client branches on.
    pub fn code(&self) -> Code {
        match self {
            Error::Config { .. } => Code::Config,
            Error::Unauthorized => Code::Unauthorized,
            Error::Forbidden(_) => Code::Forbidden,
            Error::Database(_) => Code::Database,
            Error::MalformedExport(_) => Code::MalformedExport,
            Error::InvalidEvaluation(_) => Code::InvalidEvaluation,
            Error::DatabaseTimeout => Code::DatabaseTimeout,
            Error::UnsupportedMediaType => Code::UnsupportedMediaType,
            Error::BodyRefused(_) => Code::BodyRefused,
            Error::BodyTooLarge => Code::BodyTooLarge,
            Error::Panic => Code::Panic,
            Error::NoDatabase => Code::Config,
            Error::Signals(_) => Code::Config,
            Error::BadRequest(_) => Code::BadRequest,
            Error::NoRoute => Code::NoRoute,
            Error::Listen(_) => Code::Config,
            Error::Search(_) => Code::NoRoute,
            Error::Upstream(_) => Code::Upstream,
        }
    }

    /// The exit code the CLI returns for this error.
    pub fn exit(&self) -> i32 {
        self.code().exit()
    }
}

/// Configuration failures, each naming what was being read.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("could not read {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The file was not valid TOML for this configuration. The offending
    /// line is not repeated, as it may hold a key.
    #[error("could not parse {path}: {message}")]
    Parse { path: PathBuf, message: String },
    /// An environment variable did not parse.
    #[error("{name}: {message}")]
    Variable { name: String, message: String },
    /// A setting parsed but cannot be used. The message carries no secret.
    #[error("{setting}: {message}")]
    Invalid {
        setting: &'static str,
        message: String,
    },
}

impl Code {
    /// The stable snake_case code a client branches on.
    pub fn name(self) -> &'static str {
        match self {
            Code::Config => "config",
            Code::Unauthorized => "unauthorized",
            Code::Forbidden => "forbidden",
            Code::Database => "database",
            Code::MalformedExport => "malformed_export",
            Code::InvalidEvaluation => "invalid_evaluation",
            Code::DatabaseTimeout => "database_timeout",
            Code::UnsupportedMediaType => "unsupported_media_type",
            Code::BodyRefused => "body_refused",
            Code::BodyTooLarge => "body_too_large",
            Code::BadRequest => "bad_request",
            Code::NoRoute => "not_found",
            Code::Upstream => "upstream",
            Code::Panic => "internal",
        }
    }
}

impl From<axum::extract::rejection::JsonRejection> for Error {
    fn from(rejection: axum::extract::rejection::JsonRejection) -> Self {
        Error::BodyRefused(rejection.body_text())
    }
}

impl From<axum::extract::rejection::BytesRejection> for Error {
    fn from(rejection: axum::extract::rejection::BytesRejection) -> Self {
        if rejection.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
            Error::BodyTooLarge
        } else {
            Error::BodyRefused(rejection.body_text())
        }
    }
}
