use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Stable, machine-readable categories for domain failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidConfig,
    UnsupportedSchema,
    InvalidGeometry,
    NonFiniteValue,
    SingularTransform,
    NoCaptureRegion,
    NoOutput,
    ResourceLimit,
    DuplicateId,
    MissingRegion,
    MissingObject,
    MissingPin,
    WrongObjectKind,
    StepOverflow,
    InvalidCommand,
}

/// Errors produced by the pure core model.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid configuration at {field}: {message}")]
    InvalidConfig {
        field: &'static str,
        message: String,
    },

    #[error("unsupported configuration schema version {found}; expected {expected}")]
    UnsupportedSchema { found: u32, expected: u32 },

    #[error("invalid geometry: {0}")]
    InvalidGeometry(&'static str),

    #[error("non-finite value in {0}")]
    NonFiniteValue(&'static str),

    #[error("affine transform is singular")]
    SingularTransform,

    #[error("at least one non-empty capture region is required")]
    NoCaptureRegion,

    #[error("at least one output snapshot is required")]
    NoOutput,

    #[error("resource limit exceeded for {resource}: required {required}, limit {limit}")]
    ResourceLimit {
        resource: &'static str,
        required: u64,
        limit: u64,
    },

    #[error("duplicate stable identifier")]
    DuplicateId,

    #[error("capture region {0} does not exist")]
    MissingRegion(String),

    #[error("scene object {0} does not exist")]
    MissingObject(String),

    #[error("pin {0} does not exist")]
    MissingPin(String),

    #[error("scene object has the wrong kind for this operation")]
    WrongObjectKind,

    #[error("step counter exhausted its integer range")]
    StepOverflow,

    #[error("invalid edit command: {0}")]
    InvalidCommand(&'static str),
}

impl From<crate::memory::MemoryError> for CoreError {
    fn from(error: crate::memory::MemoryError) -> Self {
        match error {
            crate::memory::MemoryError::ResourceLimit {
                resource,
                required,
                limit,
            } => Self::ResourceLimit {
                resource,
                required,
                limit,
            },
            crate::memory::MemoryError::InvalidCommand(message) => Self::InvalidCommand(message),
        }
    }
}

impl CoreError {
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::InvalidConfig { .. } => ErrorCode::InvalidConfig,
            Self::UnsupportedSchema { .. } => ErrorCode::UnsupportedSchema,
            Self::InvalidGeometry(_) => ErrorCode::InvalidGeometry,
            Self::NonFiniteValue(_) => ErrorCode::NonFiniteValue,
            Self::SingularTransform => ErrorCode::SingularTransform,
            Self::NoCaptureRegion => ErrorCode::NoCaptureRegion,
            Self::NoOutput => ErrorCode::NoOutput,
            Self::ResourceLimit { .. } => ErrorCode::ResourceLimit,
            Self::DuplicateId => ErrorCode::DuplicateId,
            Self::MissingRegion(_) => ErrorCode::MissingRegion,
            Self::MissingObject(_) => ErrorCode::MissingObject,
            Self::MissingPin(_) => ErrorCode::MissingPin,
            Self::WrongObjectKind => ErrorCode::WrongObjectKind,
            Self::StepOverflow => ErrorCode::StepOverflow,
            Self::InvalidCommand(_) => ErrorCode::InvalidCommand,
        }
    }

    pub(crate) fn invalid_config(field: &'static str, message: impl Into<String>) -> Self {
        Self::InvalidConfig {
            field,
            message: message.into(),
        }
    }
}
