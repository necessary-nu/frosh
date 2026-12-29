use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use poem::http::{HeaderMap, Method, StatusCode};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug)]
pub struct TransportRequest {
    pub method: Method,
    pub url: String,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    pub timeout: Duration,
}

#[derive(Clone, Debug)]
pub struct TransportResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportError {
    /// Network failure before the request reached upstream (DNS, connect, TLS).
    Preflight(String),
    /// Request exceeded the attempt timeout (delivery outcome is ambiguous).
    Timeout(String),
    /// Non-preflight transport error after connection establishment.
    Other(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Preflight(msg) => write!(f, "preflight transport error: {msg}"),
            Self::Timeout(msg) => write!(f, "transport timeout: {msg}"),
            Self::Other(msg) => write!(f, "transport error: {msg}"),
        }
    }
}

impl std::error::Error for TransportError {}

// [spec:frosh:def:plausible.crate]
pub trait PlausibleTransport: Send + Sync + 'static {
    fn send(
        &self,
        req: TransportRequest,
    ) -> BoxFuture<'static, Result<TransportResponse, TransportError>>;
}

// [spec:frosh:def:plausible.crate]
#[derive(Clone, Debug)]
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl Default for ReqwestTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl ReqwestTransport {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
        }
    }

    pub fn from_client(client: reqwest::Client) -> Self {
        Self { client }
    }
}

impl PlausibleTransport for ReqwestTransport {
    fn send(
        &self,
        req: TransportRequest,
    ) -> BoxFuture<'static, Result<TransportResponse, TransportError>> {
        let client = self.client.clone();
        Box::pin(async move {
            let mut builder = client
                .request(req.method, &req.url)
                .headers(req.headers)
                .timeout(req.timeout);
            if !req.body.is_empty() {
                builder = builder.body(req.body);
            }
            let response = builder.send().await.map_err(|err| {
                if err.is_timeout() {
                    TransportError::Timeout(err.to_string())
                } else if err.is_connect() {
                    TransportError::Preflight(err.to_string())
                } else {
                    TransportError::Other(err.to_string())
                }
            })?;
            let status = response.status();
            let headers = response.headers().clone();
            let body = response
                .bytes()
                .await
                .map_err(|err| {
                    if err.is_timeout() {
                        TransportError::Timeout(err.to_string())
                    } else {
                        TransportError::Other(err.to_string())
                    }
                })?
                .to_vec();
            Ok(TransportResponse {
                status,
                headers,
                body,
            })
        })
    }
}
