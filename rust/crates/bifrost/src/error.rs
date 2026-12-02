use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use std::fmt;

/// Framework setup, manifest, or runtime error.
#[derive(Debug)]
pub struct Error(String);

impl Error {
    pub fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.starts_with("bifrost:") {
            f.write_str(&self.0)
        } else {
            write!(f, "bifrost: {}", self.0)
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Self(err.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(err: serde_json::Error) -> Self {
        Self(err.to_string())
    }
}

/// Error returned from a page loader, supporting custom HTTP statuses and redirects.
#[derive(Debug)]
pub enum LoaderError {
    Status {
        status: StatusCode,
        message: String,
    },
    Redirect {
        status: StatusCode,
        location: String,
    },
}

impl LoaderError {
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::Status {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::Status {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }

    pub fn status(status: StatusCode, message: impl Into<String>) -> Self {
        Self::Status {
            status,
            message: message.into(),
        }
    }

    pub fn redirect(location: impl Into<String>) -> Self {
        Self::Redirect {
            status: StatusCode::SEE_OTHER,
            location: location.into(),
        }
    }

    pub fn redirect_with_status(status: StatusCode, location: impl Into<String>) -> Self {
        Self::Redirect {
            status,
            location: location.into(),
        }
    }
}

impl fmt::Display for LoaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status { status, message } => write!(f, "{status}: {message}"),
            Self::Redirect { status, location } => write!(f, "redirect {status} -> {location}"),
        }
    }
}

impl std::error::Error for LoaderError {}

impl IntoResponse for LoaderError {
    fn into_response(self) -> Response {
        match self {
            Self::Status { status, message } => (status, message).into_response(),
            Self::Redirect { status, location } => match status {
                StatusCode::MOVED_PERMANENTLY => Redirect::permanent(&location).into_response(),
                StatusCode::TEMPORARY_REDIRECT => Redirect::temporary(&location).into_response(),
                _ => Redirect::to(&location).into_response(),
            },
        }
    }
}
