use std::collections::BTreeMap;
use std::sync::Arc;

use poem::http::{Method, StatusCode, header};
use poem::{Request, Response};
use url::{Url, form_urlencoded};

use crate::event::{
    DEFAULT_EVENT_ENDPOINT, EventPayload, ForwardHeaders, RetryOptions, SendEventOptions,
    send_event,
};
use crate::headers::{
    DEFAULT_IP_HEADERS, extract_client_ip, extract_url, extract_user_agent, url_host_with_port,
};
use crate::tracker::{DefaultPropsFn, OnErrorFn, RemoteAddrFn};
use crate::transport::{PlausibleTransport, ReqwestTransport};

pub type ValidateTargetFn = Arc<dyn Fn(&Url, &Request) -> bool + Send + Sync>;

#[derive(Clone)]
pub struct OutboundConfig {
    pub domain: String,
    pub endpoint: String,
    pub transport: Arc<dyn PlausibleTransport>,
    pub default_props: Option<DefaultPropsFn>,
    pub ip_headers: Vec<String>,
    pub remote_addr: Option<RemoteAddrFn>,
    pub on_error: Option<OnErrorFn>,
    pub debug: bool,
    pub retry: RetryOptions,
    pub param: String,
    pub event_name: String,
    pub validate: Option<ValidateTargetFn>,
}

impl OutboundConfig {
    pub fn new(domain: impl Into<String>) -> Self {
        Self {
            domain: domain.into(),
            endpoint: DEFAULT_EVENT_ENDPOINT.to_owned(),
            transport: Arc::new(ReqwestTransport::new()),
            default_props: None,
            ip_headers: DEFAULT_IP_HEADERS.iter().map(|s| (*s).to_owned()).collect(),
            remote_addr: None,
            on_error: None,
            debug: false,
            retry: RetryOptions::default(),
            param: "url".to_owned(),
            event_name: "Outbound Link: Click".to_owned(),
            validate: None,
        }
    }
}

/// Logs an outbound click attributed to `Referer` before issuing a 302 so the
/// event completes before navigation tears down the request.
// [spec:frosh:req:plausible.proxy-and-outbound]
#[derive(Clone)]
pub struct OutboundHandler {
    config: Arc<OutboundConfig>,
}

impl OutboundHandler {
    pub fn new(config: OutboundConfig) -> Self {
        Self {
            config: Arc::new(config),
        }
    }

    pub async fn handle(
        &self,
        req: &Request,
        remote_addr: Option<&str>,
        scheme: Option<&str>,
    ) -> Response {
        if req.method() != Method::GET && req.method() != Method::HEAD {
            return Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .header(header::ALLOW, "GET, HEAD")
                .body("Method Not Allowed");
        }

        let cfg = &self.config;
        let raw_target = req.uri().query().and_then(|q| {
            form_urlencoded::parse(q.as_bytes())
                .find(|(k, _)| k == cfg.param.as_str())
                .map(|(_, v)| v.into_owned())
        });
        let Some(raw_target) = raw_target.filter(|s| !s.is_empty()) else {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body("missing url");
        };

        let Ok(target) = Url::parse(&raw_target) else {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body("invalid url");
        };

        let allowed = match &cfg.validate {
            Some(predicate) => predicate(&target, req),
            None => default_validate(&target, req, scheme),
        };
        if !allowed {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body("rejected url");
        }

        let user_agent = extract_user_agent(req.headers());
        let referer = req
            .headers()
            .get(header::REFERER)
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty());

        if let (Some(user_agent), Some(referer)) = (user_agent, referer) {
            let remote_fallback = remote_addr
                .map(ToOwned::to_owned)
                .or_else(|| cfg.remote_addr.as_ref().and_then(|f| f(req)));
            let client_ip =
                extract_client_ip(req.headers(), &cfg.ip_headers, remote_fallback.as_deref());

            let mut props = BTreeMap::new();
            props.insert("url".to_owned(), target.to_string());
            if let Some(default_props) = &cfg.default_props {
                props.extend(default_props(req));
            }

            let outcome = send_event(
                cfg.transport.as_ref(),
                SendEventOptions {
                    payload: EventPayload {
                        name: cfg.event_name.clone(),
                        url: referer.to_owned(),
                        domain: cfg.domain.clone(),
                        referrer: None,
                        props: Some(props),
                        revenue: None,
                        interactive: None,
                    },
                    forward: ForwardHeaders {
                        user_agent,
                        client_ip,
                        debug: cfg.debug,
                    },
                    endpoint: Some(&cfg.endpoint),
                    retry: Some(cfg.retry),
                },
            )
            .await;

            if let Err(err) = outcome {
                if let Some(on_error) = &cfg.on_error {
                    on_error(err);
                } else {
                    tracing::debug!("plausible outbound event failed: {err}");
                }
            }
        }

        Response::builder()
            .status(StatusCode::FOUND)
            .header(header::LOCATION, target.as_str())
            .finish()
    }
}

fn default_validate(target: &Url, req: &Request, scheme: Option<&str>) -> bool {
    if target.scheme() != "http" && target.scheme() != "https" {
        return false;
    }
    if let Ok(self_url) = Url::parse(&extract_url(req, scheme))
        && url_host_with_port(target) == url_host_with_port(&self_url)
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use parking_lot::Mutex;
    use poem::Request;
    use poem::http::{HeaderMap, Method, StatusCode, header};

    use super::{OutboundConfig, OutboundHandler};
    use crate::transport::{
        BoxFuture, PlausibleTransport, TransportError, TransportRequest, TransportResponse,
    };

    struct DelayedCapture {
        calls: Mutex<Vec<TransportRequest>>,
        completed: Arc<AtomicBool>,
        delay: Duration,
    }

    impl DelayedCapture {
        fn new(delay: Duration) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                completed: Arc::new(AtomicBool::new(false)),
                delay,
            })
        }
    }

    impl PlausibleTransport for DelayedCapture {
        fn send(
            &self,
            req: TransportRequest,
        ) -> BoxFuture<'static, Result<TransportResponse, TransportError>> {
            self.calls.lock().push(req);
            let delay = self.delay;
            let completed = Arc::clone(&self.completed);
            Box::pin(async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                completed.store(true, Ordering::SeqCst);
                Ok(TransportResponse {
                    status: StatusCode::ACCEPTED,
                    headers: HeaderMap::new(),
                    body: Vec::new(),
                })
            })
        }
    }

    // [spec:frosh:req:plausible.proxy-and-outbound/test]
    #[tokio::test]
    async fn outbound_logs_attributed_event_and_validates_targets() -> Result<(), String> {
        struct Report {
            ok_status: u16,
            ok_location: Option<String>,
            awaited_completion: bool,
            event_body: serde_json::Value,
            event_xff: Option<String>,
            no_referer_status: u16,
            js_scheme_status: u16,
            same_host_status: u16,
            missing_param_status: u16,
            post_status: u16,
            total_events: usize,
        }

        async fn produce() -> Report {
            let transport = DelayedCapture::new(Duration::from_millis(5));
            let mut cfg = OutboundConfig::new("example.com");
            cfg.transport = transport.clone();
            let handler = OutboundHandler::new(cfg);

            let ok_req = Request::builder()
                .uri(
                    "https://example.com/a/o?url=https%3A%2F%2Fother.com%2Fpage"
                        .parse()
                        .unwrap(),
                )
                .header("user-agent", "Mozilla/5.0")
                .header("referer", "https://example.com/blog/post")
                .finish();
            let ok_res = handler.handle(&ok_req, Some("198.51.100.42"), None).await;
            let awaited_completion = transport.completed.load(Ordering::SeqCst);
            let ok_status = ok_res.status().as_u16();
            let ok_location = ok_res
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);

            let no_ref_req = Request::builder()
                .uri(
                    "https://example.com/a/o?url=https%3A%2F%2Fother.com%2F"
                        .parse()
                        .unwrap(),
                )
                .header("user-agent", "M/1")
                .finish();
            let no_referer_status = handler
                .handle(&no_ref_req, None, None)
                .await
                .status()
                .as_u16();

            let js_req = Request::builder()
                .uri(
                    "https://example.com/a/o?url=javascript%3Aalert(1)"
                        .parse()
                        .unwrap(),
                )
                .header("user-agent", "M/1")
                .finish();
            let js_scheme_status = handler.handle(&js_req, None, None).await.status().as_u16();

            let same_req = Request::builder()
                .uri(
                    "https://example.com/a/o?url=https%3A%2F%2Fexample.com%2Finternal"
                        .parse()
                        .unwrap(),
                )
                .header("user-agent", "M/1")
                .finish();
            let same_host_status = handler
                .handle(&same_req, None, None)
                .await
                .status()
                .as_u16();

            let missing_req = Request::builder()
                .uri("https://example.com/a/o".parse().unwrap())
                .header("user-agent", "M/1")
                .finish();
            let missing_param_status = handler
                .handle(&missing_req, None, None)
                .await
                .status()
                .as_u16();

            let post_req = Request::builder()
                .method(Method::POST)
                .uri(
                    "https://example.com/a/o?url=https%3A%2F%2Fother.com%2F"
                        .parse()
                        .unwrap(),
                )
                .finish();
            let post_status = handler
                .handle(&post_req, None, None)
                .await
                .status()
                .as_u16();

            let calls = transport.calls.lock();
            Report {
                ok_status,
                ok_location,
                awaited_completion,
                event_body: serde_json::from_slice(&calls[0].body).unwrap(),
                event_xff: calls[0]
                    .headers
                    .get("x-forwarded-for")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned),
                no_referer_status,
                js_scheme_status,
                same_host_status,
                missing_param_status,
                post_status,
                total_events: calls.len(),
            }
        }

        fn assert_report(
            Report {
                ok_status,
                ok_location,
                awaited_completion,
                event_body,
                event_xff,
                no_referer_status,
                js_scheme_status,
                same_host_status,
                missing_param_status,
                post_status,
                total_events,
            }: Report,
        ) -> Result<(), String> {
            if ok_status != 302
                || ok_location.as_deref() != Some("https://other.com/page")
                || !awaited_completion
            {
                return Err(format!(
                    "outbound redirect failed: status={ok_status} loc={ok_location:?} awaited={awaited_completion}"
                ));
            }
            if event_body["name"] != "Outbound Link: Click"
                || event_body["url"] != "https://example.com/blog/post"
                || event_body["props"]["url"] != "https://other.com/page"
                || event_xff.as_deref() != Some("198.51.100.42")
            {
                return Err(format!(
                    "outbound payload failed: {event_body} xff={event_xff:?}"
                ));
            }
            if no_referer_status != 302
                || js_scheme_status != 400
                || same_host_status != 400
                || missing_param_status != 400
                || post_status != 405
                || total_events != 1
            {
                return Err(format!(
                    "validation failed: noref={no_referer_status} js={js_scheme_status} same={same_host_status} missing={missing_param_status} post={post_status} events={total_events}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
