// Copyright (c) Lerna Contributors. All Rights Reserved
//! OmegaConf error types

use std::error::Error;
use std::fmt;

/// The kind of an [`OmegaConfError`], one per OmegaConf exception class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    MissingMandatoryValue,
    Validation,
    Readonly,
    ConfigKey,
    ConfigType,
    ConfigIndex,
    /// A list indexed with something that is not an integer, a plain `TypeError`.
    Type,
    ConfigValue,
    /// Malformed YAML, or YAML that cannot become a config. `yaml.YAMLError` in Python.
    Yaml,
    GrammarParse,
    InterpolationResolution,
    UnsupportedInterpolationType,
    InterpolationKey,
    InterpolationToMissingValue,
    InterpolationValidation,
}

impl ErrorKind {
    /// Whether this kind is `InterpolationResolutionError` or one of its subclasses.
    pub fn is_interpolation_resolution(self) -> bool {
        matches!(
            self,
            ErrorKind::InterpolationResolution
                | ErrorKind::UnsupportedInterpolationType
                | ErrorKind::InterpolationKey
                | ErrorKind::InterpolationToMissingValue
                | ErrorKind::InterpolationValidation
        )
    }

    /// The name of the matching OmegaConf exception class.
    pub fn name(self) -> &'static str {
        match self {
            ErrorKind::MissingMandatoryValue => "MissingMandatoryValue",
            ErrorKind::Validation => "ValidationError",
            ErrorKind::Readonly => "ReadonlyConfigError",
            ErrorKind::ConfigKey => "ConfigKeyError",
            ErrorKind::ConfigType => "ConfigTypeError",
            ErrorKind::ConfigIndex => "ConfigIndexError",
            ErrorKind::Type => "TypeError",
            ErrorKind::ConfigValue => "ConfigValueError",
            ErrorKind::Yaml => "YAMLError",
            ErrorKind::GrammarParse => "GrammarParseError",
            ErrorKind::InterpolationResolution => "InterpolationResolutionError",
            ErrorKind::UnsupportedInterpolationType => "UnsupportedInterpolationType",
            ErrorKind::InterpolationKey => "InterpolationKeyError",
            ErrorKind::InterpolationToMissingValue => "InterpolationToMissingValueError",
            ErrorKind::InterpolationValidation => "InterpolationValidationError",
        }
    }
}

/// An error raised by an OmegaConf operation.
#[derive(Debug, Clone, PartialEq)]
pub struct OmegaConfError {
    pub kind: ErrorKind,
    pub message: String,
    pub full_key: Option<String>,
}

impl OmegaConfError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            full_key: None,
        }
    }
}

impl fmt::Display for OmegaConfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl Error for OmegaConfError {}

pub type Result<T> = std::result::Result<T, OmegaConfError>;
