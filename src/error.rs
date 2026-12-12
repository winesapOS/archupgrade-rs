use std::path::PathBuf;
use std::process::ExitCode;

use thiserror::Error;

pub const EXIT_OK: u8 = 0;
pub const EXIT_FATAL: u8 = 1;
pub const EXIT_USAGE_OR_SPEC: u8 = 2;
pub const EXIT_PREFLIGHT: u8 = 3;
pub const EXIT_PARTIAL_OR_VERIFY: u8 = 4;
pub const EXIT_SELF_UPDATED: u8 = 100;
pub const EXIT_REBOOT_REQUIRED: u8 = 101;

#[non_exhaustive]
#[derive(Debug, Error)]
pub enum AppError {
    #[error("invalid cli argument: {0}")]
    Cli(String),

    #[error("invalid upgrade specification: {0}")]
    SpecValidation(String),

    #[error("preflight check failed: {0}")]
    Preflight(String),

    #[error("upgrade completed with verification failures: {0}")]
    PartialFailure(String),

    #[error("archupgrade self-updated and must be re-run")]
    SelfUpdated,

    #[error("reboot required before continuing after phase '{phase}'")]
    RebootRequired { phase: String },

    #[error("command not implemented yet: {0}")]
    NotImplemented(String),

    #[error("failed to initialize logging: {0}")]
    Logging(String),

    #[error("network request to '{url}' failed: {message}")]
    Network { url: String, message: String },

    #[error("command '{program}' failed with exit code {exit_code}: {stderr}")]
    CommandFailed {
        program: String,
        exit_code: i32,
        stderr: String,
    },

    #[error("filesystem error at '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl AppError {
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        match self {
            Self::Cli(_) | Self::SpecValidation(_) => EXIT_USAGE_OR_SPEC,
            Self::Preflight(_) => EXIT_PREFLIGHT,
            Self::PartialFailure(_) => EXIT_PARTIAL_OR_VERIFY,
            Self::SelfUpdated => EXIT_SELF_UPDATED,
            Self::RebootRequired { .. } => EXIT_REBOOT_REQUIRED,
            Self::NotImplemented(_)
            | Self::Logging(_)
            | Self::Network { .. }
            | Self::CommandFailed { .. }
            | Self::Io { .. } => EXIT_FATAL,
        }
    }

    pub fn to_exit_code(&self) -> ExitCode {
        ExitCode::from(self.exit_code())
    }

    #[must_use]
    pub fn network(url: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Network {
            url: url.into(),
            message: message.into(),
        }
    }

    #[must_use]
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_match_specification() {
        assert_eq!(AppError::Cli("bad".into()).exit_code(), EXIT_USAGE_OR_SPEC);
        assert_eq!(AppError::SpecValidation("cycle".into()).exit_code(), EXIT_USAGE_OR_SPEC);
        assert_eq!(AppError::Preflight("offline".into()).exit_code(), EXIT_PREFLIGHT);
        assert_eq!(
            AppError::PartialFailure("updates remain".into()).exit_code(),
            EXIT_PARTIAL_OR_VERIFY
        );
        assert_eq!(AppError::SelfUpdated.exit_code(), EXIT_SELF_UPDATED);
        assert_eq!(
            AppError::RebootRequired { phase: "kernel".into() }.exit_code(),
            EXIT_REBOOT_REQUIRED
        );
        assert_eq!(AppError::NotImplemented("apply".into()).exit_code(), EXIT_FATAL);
    }

    #[test]
    fn io_error_preserves_source_chain() {
        let err = AppError::io("/etc/pacman.conf", std::io::Error::other("disk full"));
        assert_eq!(err.exit_code(), EXIT_FATAL);
        assert!(std::error::Error::source(&err).is_some());
        assert!(err.to_string().contains("/etc/pacman.conf"));
    }
}
