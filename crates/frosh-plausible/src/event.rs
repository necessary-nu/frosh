use std::collections::BTreeMap;
use std::time::Duration;

use poem::http::{HeaderMap, HeaderName, HeaderValue, Method, header};
use serde::{Deserialize, Serialize};

use crate::transport::{PlausibleTransport, TransportError, TransportRequest, TransportResponse};

pub const DEFAULT_EVENT_ENDPOINT: &str = "https://plausible.io/api/event";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revenue {
    pub currency: String,
    pub amount: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventPayload {
    pub name: String,
    pub url: String,
    pub domain: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub referrer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub props: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revenue: Option<Revenue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interactive: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardHeaders {
    pub user_agent: String,
    pub client_ip: Option<String>,
    pub debug: bool,
}

/// Retry policy. Plausible has no idempotency key, so event retries only repeat
/// pre-flight transport errors (DNS/connect/TLS), never timeouts or responses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryOptions {
    pub attempts: usize,
    pub backoff: Duration,
    pub timeout: Duration,
}

impl Default for RetryOptions {
    fn default() -> Self {
        Self {
            attempts: 1,
            backoff: Duration::from_millis(100),
            timeout: Duration::from_secs(5),
        }
    }
}

pub struct SendEventOptions<'a> {
    pub payload: EventPayload,
    pub forward: ForwardHeaders,
    pub endpoint: Option<&'a str>,
    pub retry: Option<RetryOptions>,
}

// [spec:frosh:req:plausible.event-and-headers]
pub async fn send_event(
    transport: &dyn PlausibleTransport,
    opts: SendEventOptions<'_>,
) -> Result<TransportResponse, TransportError> {
    let endpoint = opts.endpoint.unwrap_or(DEFAULT_EVENT_ENDPOINT).to_owned();
    let retry = opts.retry.unwrap_or_default();
    let body = serde_json::to_vec(&opts.payload)
        .map_err(|err| TransportError::Other(format!("failed to serialize event: {err}")))?;

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Ok(ua) = HeaderValue::from_str(&opts.forward.user_agent) {
        headers.insert(header::USER_AGENT, ua);
    }
    if let Some(ip) = opts.forward.client_ip.as_deref()
        && let Ok(val) = HeaderValue::from_str(ip)
    {
        headers.insert(HeaderName::from_static("x-forwarded-for"), val);
    }
    if opts.forward.debug {
        headers.insert(
            HeaderName::from_static("x-debug-request"),
            HeaderValue::from_static("true"),
        );
    }

    let req = TransportRequest {
        method: Method::POST,
        url: endpoint,
        headers,
        body,
        timeout: retry.timeout,
    };
    send_with_preflight_retry(transport, req, retry).await
}

// [spec:frosh:req:plausible.event-and-headers]
pub async fn send_with_preflight_retry(
    transport: &dyn PlausibleTransport,
    mut req: TransportRequest,
    retry: RetryOptions,
) -> Result<TransportResponse, TransportError> {
    let attempts = retry.attempts.max(1);
    req.timeout = retry.timeout;
    let mut attempt = 0usize;
    loop {
        match transport.send(req.clone()).await {
            Ok(res) => return Ok(res),
            Err(err) => {
                let is_preflight = matches!(err, TransportError::Preflight(_));
                if !is_preflight || attempt + 1 >= attempts {
                    return Err(err);
                }
                let shift = u32::try_from(attempt).unwrap_or(16).min(16);
                let delay = retry.backoff.saturating_mul(1u32 << shift);
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                attempt += 1;
            }
        }
    }
}

/// Permissive retry for idempotent static asset fetches: repeats on any
/// transport error and on 5xx upstream responses.
// [spec:frosh:req:plausible.event-and-headers]
pub async fn send_with_asset_retry(
    transport: &dyn PlausibleTransport,
    mut req: TransportRequest,
    retry: RetryOptions,
) -> Result<TransportResponse, TransportError> {
    let attempts = retry.attempts.max(1);
    req.timeout = retry.timeout;
    let mut attempt = 0usize;
    loop {
        match transport.send(req.clone()).await {
            Ok(res) if res.status.is_server_error() && attempt + 1 < attempts => {
                let shift = u32::try_from(attempt).unwrap_or(16).min(16);
                let delay = retry.backoff.saturating_mul(1u32 << shift);
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                attempt += 1;
            }
            Ok(res) => return Ok(res),
            Err(err) => {
                if attempt + 1 >= attempts {
                    return Err(err);
                }
                let shift = u32::try_from(attempt).unwrap_or(16).min(16);
                let delay = retry.backoff.saturating_mul(1u32 << shift);
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                attempt += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use parking_lot::Mutex;
    use poem::http::{HeaderMap, Method, StatusCode};

    use super::{
        DEFAULT_EVENT_ENDPOINT, EventPayload, ForwardHeaders, RetryOptions, SendEventOptions,
        send_event, send_with_asset_retry, send_with_preflight_retry,
    };
    use crate::transport::{
        BoxFuture, PlausibleTransport, TransportError, TransportRequest, TransportResponse,
    };

    type Responder = Arc<
        dyn Fn(usize, TransportRequest) -> Result<TransportResponse, TransportError> + Send + Sync,
    >;

    struct MockTransport {
        calls: AtomicUsize,
        captured: Mutex<Vec<TransportRequest>>,
        responder: Responder,
    }

    impl MockTransport {
        fn new(
            f: impl Fn(usize, TransportRequest) -> Result<TransportResponse, TransportError>
            + Send
            + Sync
            + 'static,
        ) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                captured: Mutex::new(Vec::new()),
                responder: Arc::new(f),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl PlausibleTransport for MockTransport {
        fn send(
            &self,
            req: TransportRequest,
        ) -> BoxFuture<'static, Result<TransportResponse, TransportError>> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            self.captured.lock().push(req.clone());
            let out = (self.responder)(n, req);
            Box::pin(async move { out })
        }
    }

    fn ok_response(status: StatusCode) -> TransportResponse {
        TransportResponse {
            status,
            headers: HeaderMap::new(),
            body: Vec::new(),
        }
    }

    // [spec:frosh:req:plausible.event-and-headers/test]
    #[tokio::test]
    async fn send_event_posts_json_and_forward_headers() -> Result<(), String> {
        struct Report {
            status: u16,
            url: String,
            user_agent: Option<String>,
            xff: Option<String>,
            debug: Option<String>,
            content_type: Option<String>,
            body: serde_json::Value,
        }

        async fn produce() -> Report {
            let mock = MockTransport::new(|_, _| Ok(ok_response(StatusCode::ACCEPTED)));
            let res = send_event(
                &mock,
                SendEventOptions {
                    payload: EventPayload {
                        name: "pageview".into(),
                        url: "https://e.com/".into(),
                        domain: "e.com".into(),
                        referrer: Some("https://ref.example/".into()),
                        props: None,
                        revenue: None,
                        interactive: None,
                    },
                    forward: ForwardHeaders {
                        user_agent: "Mozilla/5.0".into(),
                        client_ip: Some("203.0.113.5".into()),
                        debug: true,
                    },
                    endpoint: None,
                    retry: None,
                },
            )
            .await
            .unwrap();
            let req = mock.captured.lock().pop().unwrap();
            let hdr = |k| {
                req.headers
                    .get(k)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned)
            };
            let body = serde_json::from_slice(&req.body).unwrap();
            Report {
                status: res.status.as_u16(),
                url: req.url,
                user_agent: hdr("user-agent"),
                xff: hdr("x-forwarded-for"),
                debug: hdr("x-debug-request"),
                content_type: hdr("content-type"),
                body,
            }
        }

        fn assert_report(
            Report {
                status,
                url,
                user_agent,
                xff,
                debug,
                content_type,
                body,
            }: Report,
        ) -> Result<(), String> {
            if status != 202 || url != DEFAULT_EVENT_ENDPOINT {
                return Err(format!("unexpected status/url: {status} {url}"));
            }
            if user_agent.as_deref() != Some("Mozilla/5.0")
                || xff.as_deref() != Some("203.0.113.5")
                || debug.as_deref() != Some("true")
                || content_type.as_deref() != Some("application/json")
            {
                return Err(format!(
                    "unexpected headers: ua={user_agent:?} xff={xff:?} debug={debug:?} ct={content_type:?}"
                ));
            }
            if body["name"] != "pageview"
                || body["domain"] != "e.com"
                || body.get("props").is_some()
            {
                return Err(format!("unexpected payload: {body}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:plausible.event-and-headers/test]
    #[tokio::test]
    async fn preflight_retry_only_repeats_preflight_errors() -> Result<(), String> {
        struct Report {
            flaky_status: u16,
            flaky_calls: usize,
            timeout_applied: Duration,
            five_xx_status: u16,
            five_xx_calls: usize,
            timeout_is_err: bool,
            timeout_calls: usize,
        }

        async fn produce() -> Report {
            let flaky = MockTransport::new(|n, _| {
                if n < 3 {
                    Err(TransportError::Preflight("dns".into()))
                } else {
                    Ok(ok_response(StatusCode::OK))
                }
            });
            let retry = RetryOptions {
                attempts: 3,
                backoff: Duration::from_millis(1),
                timeout: Duration::from_millis(250),
            };
            let req = TransportRequest {
                method: Method::POST,
                url: "https://x/".into(),
                headers: HeaderMap::new(),
                body: Vec::new(),
                timeout: Duration::from_secs(1),
            };
            let flaky_res = send_with_preflight_retry(&flaky, req.clone(), retry)
                .await
                .unwrap();
            let five_xx =
                MockTransport::new(|_, _| Ok(ok_response(StatusCode::SERVICE_UNAVAILABLE)));
            let five_xx_res = send_with_preflight_retry(&five_xx, req.clone(), retry)
                .await
                .unwrap();
            let timed_out = MockTransport::new(|_, _| Err(TransportError::Timeout("slow".into())));
            let timeout_res = send_with_preflight_retry(&timed_out, req, retry).await;
            Report {
                flaky_status: flaky_res.status.as_u16(),
                flaky_calls: flaky.call_count(),
                timeout_applied: flaky.captured.lock()[0].timeout,
                five_xx_status: five_xx_res.status.as_u16(),
                five_xx_calls: five_xx.call_count(),
                timeout_is_err: matches!(timeout_res, Err(TransportError::Timeout(_))),
                timeout_calls: timed_out.call_count(),
            }
        }

        fn assert_report(
            Report {
                flaky_status,
                flaky_calls,
                timeout_applied,
                five_xx_status,
                five_xx_calls,
                timeout_is_err,
                timeout_calls,
            }: Report,
        ) -> Result<(), String> {
            if flaky_status != 200
                || flaky_calls != 3
                || timeout_applied != Duration::from_millis(250)
            {
                return Err(format!(
                    "preflight retry failed: status={flaky_status} calls={flaky_calls} timeout={timeout_applied:?}"
                ));
            }
            if five_xx_status != 503 || five_xx_calls != 1 {
                return Err(format!(
                    "5xx must not retry: status={five_xx_status} calls={five_xx_calls}"
                ));
            }
            if !timeout_is_err || timeout_calls != 1 {
                return Err(format!(
                    "timeout must not retry: err={timeout_is_err} calls={timeout_calls}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:plausible.event-and-headers/test]
    #[tokio::test]
    async fn asset_retry_repeats_5xx_and_errors() -> Result<(), String> {
        struct Report {
            server_status: u16,
            server_calls: usize,
            net_status: u16,
            net_calls: usize,
        }

        async fn produce() -> Report {
            let retry = RetryOptions {
                attempts: 3,
                backoff: Duration::from_millis(1),
                timeout: Duration::from_millis(250),
            };
            let req = TransportRequest {
                method: Method::GET,
                url: "https://plausible.io/js/pa-test.js".into(),
                headers: HeaderMap::new(),
                body: Vec::new(),
                timeout: Duration::from_secs(1),
            };
            let server_flaky = MockTransport::new(|n, _| {
                if n < 3 {
                    Ok(ok_response(StatusCode::SERVICE_UNAVAILABLE))
                } else {
                    Ok(ok_response(StatusCode::OK))
                }
            });
            let server_res = send_with_asset_retry(&server_flaky, req.clone(), retry)
                .await
                .unwrap();
            let net_flaky = MockTransport::new(|n, _| {
                if n < 2 {
                    Err(TransportError::Timeout("timeout".into()))
                } else {
                    Ok(ok_response(StatusCode::OK))
                }
            });
            let net_res = send_with_asset_retry(&net_flaky, req, retry).await.unwrap();
            Report {
                server_status: server_res.status.as_u16(),
                server_calls: server_flaky.call_count(),
                net_status: net_res.status.as_u16(),
                net_calls: net_flaky.call_count(),
            }
        }

        fn assert_report(
            Report {
                server_status,
                server_calls,
                net_status,
                net_calls,
            }: Report,
        ) -> Result<(), String> {
            if server_status != 200 || server_calls != 3 {
                return Err(format!(
                    "expected 5xx asset retry to succeed in 3 calls: {server_status} / {server_calls}"
                ));
            }
            if net_status != 200 || net_calls != 2 {
                return Err(format!(
                    "expected error asset retry to succeed in 2 calls: {net_status} / {net_calls}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
