//! Stable error model. Every public fallible API returns [`Result`].

use std::fmt;

/// Broad subsystem that produced an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    Config,
    Capture,
    Encode,
    Mux,
    Audio,
    Engine,
    Frame,
    Io,
    Internal,
}

impl ErrorKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Capture => "capture",
            Self::Encode => "encode",
            Self::Mux => "mux",
            Self::Audio => "audio",
            Self::Engine => "engine",
            Self::Frame => "frame",
            Self::Io => "io",
            Self::Internal => "internal",
        }
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Numeric error codes documented in `docs/ERROR_CODES.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum ErrorCode {
    InvalidConfig = 1000,
    CaptureUnavailable = 1001,
    PermissionDenied = 1002,
    SourceNotFound = 1003,
    DeviceLost = 1004,
    Timeout = 1005,
    BackendUnsupported = 1006,
    InvalidRegion = 1007,

    EncoderUnsupported = 2000,
    EncoderInit = 2001,
    EncoderFailed = 2002,

    MuxUnsupported = 3000,
    MuxIo = 3001,
    MuxInvalidTrack = 3002,
    MuxFinalized = 3003,
    DiskFull = 3004,

    InvalidState = 4000,
    AlreadyStarted = 4001,
    NotStarted = 4002,
    StopTimeout = 4003,

    AudioUnavailable = 5000,
    AudioFormat = 5001,

    InvalidFrame = 6000,
    Io = 7000,
    Internal = 9000,
}

impl ErrorCode {
    pub const fn number(self) -> u32 {
        self as u32
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::InvalidConfig => "INVALID_CONFIG",
            Self::CaptureUnavailable => "CAPTURE_UNAVAILABLE",
            Self::PermissionDenied => "PERMISSION_DENIED",
            Self::SourceNotFound => "SOURCE_NOT_FOUND",
            Self::DeviceLost => "DEVICE_LOST",
            Self::Timeout => "TIMEOUT",
            Self::BackendUnsupported => "BACKEND_UNSUPPORTED",
            Self::InvalidRegion => "INVALID_REGION",
            Self::EncoderUnsupported => "ENCODER_UNSUPPORTED",
            Self::EncoderInit => "ENCODER_INIT",
            Self::EncoderFailed => "ENCODER_FAILED",
            Self::MuxUnsupported => "MUX_UNSUPPORTED",
            Self::MuxIo => "MUX_IO",
            Self::MuxInvalidTrack => "MUX_INVALID_TRACK",
            Self::MuxFinalized => "MUX_FINALIZED",
            Self::DiskFull => "DISK_FULL",
            Self::InvalidState => "INVALID_STATE",
            Self::AlreadyStarted => "ALREADY_STARTED",
            Self::NotStarted => "NOT_STARTED",
            Self::StopTimeout => "STOP_TIMEOUT",
            Self::AudioUnavailable => "AUDIO_UNAVAILABLE",
            Self::AudioFormat => "AUDIO_FORMAT",
            Self::InvalidFrame => "INVALID_FRAME",
            Self::Io => "IO",
            Self::Internal => "INTERNAL",
        }
    }
}

/// Canonical error type. `code` is machine-readable; `message` is localised for developers.
#[derive(Debug)]
pub struct RsreError {
    kind: ErrorKind,
    code: ErrorCode,
    message: String,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl RsreError {
    pub fn new(kind: ErrorKind, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            kind,
            code,
            message: message.into(),
            source: None,
        }
    }

    pub fn with_source(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }

    pub fn config(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Config, ErrorCode::InvalidConfig, message)
    }

    pub fn capture(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Capture, code, message)
    }

    pub fn encode(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Encode, code, message)
    }

    pub fn mux(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Mux, code, message)
    }

    pub fn audio(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Audio, code, message)
    }

    pub fn engine(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Engine, code, message)
    }

    pub fn frame(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Frame, ErrorCode::InvalidFrame, message)
    }

    pub fn io(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Io, ErrorCode::Io, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, ErrorCode::Internal, message)
    }

    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }

    pub const fn code(&self) -> ErrorCode {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    /// Convert an I/O error into a mux error, preserving `ENOSPC` as its own code.
    pub fn from_mux_io(context: &str, err: std::io::Error) -> Self {
        let code = if is_disk_full(&err) {
            ErrorCode::DiskFull
        } else {
            ErrorCode::MuxIo
        };
        Self::mux(code, format!("{context}: {err}")).with_source(err)
    }
}

impl fmt::Display for RsreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "E{} [{}] {}: {}",
            self.code.number(),
            self.kind,
            self.code.name(),
            self.message
        )
    }
}

impl std::error::Error for RsreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|e| e as &(dyn std::error::Error + 'static))
    }
}

impl From<std::io::Error> for RsreError {
    fn from(err: std::io::Error) -> Self {
        let code = if is_disk_full(&err) {
            ErrorCode::DiskFull
        } else {
            ErrorCode::Io
        };
        Self::new(ErrorKind::Io, code, err.to_string()).with_source(err)
    }
}

/// `ENOSPC` is 28 on Linux/macOS and 112 on Windows; checking both keeps MSRV 1.80.
pub(crate) fn is_disk_full(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(28) | Some(112))
}

pub type Result<T> = std::result::Result<T, RsreError>;
