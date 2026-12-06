use std::error::Error as StdError;
use std::fmt;

use poem::Response;
use poem::error::ResponseError;
use poem::http::{StatusCode, header};

// [spec:frosh:def:ssr.http-errors]
pub struct HttpError {
    pub status: StatusCode,
    pub message: String,
    source: Option<Box<dyn StdError + Send + Sync>>,
}

impl HttpError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            source: None,
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }

    pub fn with_source(
        status: StatusCode,
        message: impl Into<String>,
        source: impl StdError + Send + Sync + 'static,
    ) -> Self {
        Self {
            status,
            message: message.into(),
            source: Some(Box::new(source)),
        }
    }
}

impl fmt::Debug for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpError")
            .field("status", &self.status)
            .field("message", &self.message)
            .finish()
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for HttpError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|e| e as &(dyn StdError + 'static))
    }
}

impl ResponseError for HttpError {
    fn status(&self) -> StatusCode {
        self.status
    }

    fn as_response(&self) -> Response {
        Response::builder()
            .status(self.status)
            .body(self.message.clone())
    }
}

pub struct NotFoundError {
    pub message: String,
    source: Option<Box<dyn StdError + Send + Sync>>,
}

impl Default for NotFoundError {
    fn default() -> Self {
        Self::new("Not Found")
    }
}

impl NotFoundError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            source: None,
        }
    }

    pub fn with_source(
        message: impl Into<String>,
        source: impl StdError + Send + Sync + 'static,
    ) -> Self {
        Self {
            message: message.into(),
            source: Some(Box::new(source)),
        }
    }
}

impl fmt::Debug for NotFoundError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NotFoundError")
            .field("message", &self.message)
            .finish()
    }
}

impl fmt::Display for NotFoundError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for NotFoundError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|e| e as &(dyn StdError + 'static))
    }
}

impl ResponseError for NotFoundError {
    fn status(&self) -> StatusCode {
        StatusCode::NOT_FOUND
    }

    fn as_response(&self) -> Response {
        Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(self.message.clone())
    }
}

pub struct MethodNotAllowedError {
    pub allowed: Vec<String>,
    pub message: String,
    source: Option<Box<dyn StdError + Send + Sync>>,
}

impl MethodNotAllowedError {
    pub fn new(allowed: Vec<String>) -> Self {
        Self {
            allowed,
            message: "Method Not Allowed".to_owned(),
            source: None,
        }
    }

    pub fn with_source(
        allowed: Vec<String>,
        message: impl Into<String>,
        source: impl StdError + Send + Sync + 'static,
    ) -> Self {
        Self {
            allowed,
            message: message.into(),
            source: Some(Box::new(source)),
        }
    }
}

impl fmt::Debug for MethodNotAllowedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MethodNotAllowedError")
            .field("allowed", &self.allowed)
            .field("message", &self.message)
            .finish()
    }
}

impl fmt::Display for MethodNotAllowedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for MethodNotAllowedError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|e| e as &(dyn StdError + 'static))
    }
}

impl ResponseError for MethodNotAllowedError {
    fn status(&self) -> StatusCode {
        StatusCode::METHOD_NOT_ALLOWED
    }

    fn as_response(&self) -> Response {
        Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, self.allowed.join(", "))
            .body(self.message.clone())
    }
}
