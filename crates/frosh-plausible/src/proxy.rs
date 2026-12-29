use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use poem::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use poem::{Request, Response};
use serde::Deserialize;
use tokio::sync::Mutex as AsyncMutex;

use crate::dedup::{DedupCache, FingerprintInputs, fingerprint};
use crate::event::{
    DEFAULT_EVENT_ENDPOINT, RetryOptions, send_with_asset_retry, send_with_preflight_retry,
};
use crate::headers::{DEFAULT_IP_HEADERS, extract_client_ip};
use crate::tracker::RemoteAddrFn;
use crate::transport::{PlausibleTransport, ReqwestTransport, TransportRequest};

#[derive(Clone)]
pub struct ProxyConfig {
    pub upstream_script_url: String,
    pub event_endpoint: String,
    pub script_cache_ttl: Duration,
    pub transport: Arc<dyn PlausibleTransport>,
    pub ip_headers: Vec<String>,
    pub remote_addr: Option<RemoteAddrFn>,
    pub retry: RetryOptions,
    pub script_retry: RetryOptions,
    pub dedup: Option<Arc<dyn DedupCache>>,
}

impl ProxyConfig {
    pub fn new(upstream_script_url: impl Into<String>) -> Self {
        Self {
            upstream_script_url: upstream_script_url.into(),
            event_endpoint: DEFAULT_EVENT_ENDPOINT.to_owned(),
            script_cache_ttl: Duration::from_secs(86_400),
            transport: Arc::new(ReqwestTransport::new()),
            ip_headers: DEFAULT_IP_HEADERS.iter().map(|s| (*s).to_owned()).collect(),
            remote_addr: None,
            retry: RetryOptions::default(),
            script_retry: RetryOptions {
                attempts: 3,
                ..RetryOptions::default()
            },
            dedup: None,
        }
    }
}

#[derive(Clone)]
struct ScriptCacheEntry {
    body: Vec<u8>,
    etag: Option<String>,
    last_modified: Option<String>,
    content_type: String,
    fetched_at: Instant,
}

/// `pa-*.js` sends the short names, and Plausible's older script the long ones.
#[derive(Deserialize)]
struct PartialEventBody {
    #[serde(alias = "n")]
    name: Option<String>,
    #[serde(alias = "u")]
    url: Option<String>,
}

struct ProxyInner {
    config: ProxyConfig,
    cache: RwLock<Option<ScriptCacheEntry>>,
    refresh_lock: AsyncMutex<()>,
}

// [spec:frosh:req:plausible.proxy-and-outbound]
#[derive(Clone)]
pub struct PlausibleProxy {
    inner: Arc<ProxyInner>,
}

impl PlausibleProxy {
    pub fn new(config: ProxyConfig) -> Self {
        Self {
            inner: Arc::new(ProxyInner {
                config,
                cache: RwLock::new(None),
                refresh_lock: AsyncMutex::new(()),
            }),
        }
    }

    // [spec:frosh:req:plausible.proxy-and-outbound]
    pub async fn script(&self, req: &Request) -> Response {
        if req.method() != Method::GET && req.method() != Method::HEAD {
            return Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .header(header::ALLOW, "GET, HEAD")
                .body("Method Not Allowed");
        }

        let entry = match self.cached_or_refresh().await {
            Ok(entry) => entry,
            Err(err) => {
                tracing::warn!("plausible upstream script fetch failed: {err}");
                return Response::builder()
                    .status(StatusCode::BAD_GATEWAY)
                    .body("Upstream script fetch failed");
            }
        };

        let max_age = self.inner.config.script_cache_ttl.as_secs();
        let if_none_match = req
            .headers()
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok());
        let if_modified_since = req
            .headers()
            .get(header::IF_MODIFIED_SINCE)
            .and_then(|v| v.to_str().ok());
        let etag_match = entry
            .etag
            .as_deref()
            .is_some_and(|etag| if_none_match == Some(etag));
        let modified_match = entry
            .last_modified
            .as_deref()
            .is_some_and(|lm| if_modified_since == Some(lm));

        if etag_match || modified_match {
            return build_script_response(StatusCode::NOT_MODIFIED, &entry, max_age, Vec::new());
        }

        let body = if req.method() == Method::HEAD {
            Vec::new()
        } else {
            entry.body.clone()
        };
        build_script_response(StatusCode::OK, &entry, max_age, body)
    }

    // [spec:frosh:req:plausible.proxy-and-outbound]
    // [spec:frosh:req:plausible.script-field-names]
    pub async fn event(&self, req: &Request, body: Vec<u8>, remote_addr: Option<&str>) -> Response {
        if req.method() != Method::POST {
            return Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .header(header::ALLOW, "POST")
                .body("Method Not Allowed");
        }

        let cfg = &self.inner.config;
        let user_agent = req
            .headers()
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let remote_fallback = remote_addr
            .map(ToOwned::to_owned)
            .or_else(|| cfg.remote_addr.as_ref().and_then(|f| f(req)));
        let client_ip =
            extract_client_ip(req.headers(), &cfg.ip_headers, remote_fallback.as_deref());

        if let (Some(dedup), Some(ip)) = (&cfg.dedup, client_ip.as_deref())
            && !user_agent.is_empty()
            && let Ok(parsed) = serde_json::from_slice::<PartialEventBody>(&body)
            && parsed.name.as_deref() == Some("pageview")
            && let Some(url) = parsed.url.as_deref()
        {
            let accept_lang = req
                .headers()
                .get(header::ACCEPT_LANGUAGE)
                .and_then(|v| v.to_str().ok());
            let fp = fingerprint(&FingerprintInputs {
                user_agent,
                client_ip: ip,
                accept_language: accept_lang,
                pathname: url,
                event_name: "pageview",
            });
            if dedup.claim(&fp) {
                return Response::builder().status(StatusCode::ACCEPTED).finish();
            }
        }

        // Only forward headers Plausible needs so session cookies/auth never leak upstream.
        let mut out_headers = HeaderMap::new();
        let content_type = req
            .headers()
            .get(header::CONTENT_TYPE)
            .cloned()
            .unwrap_or_else(|| HeaderValue::from_static("application/json"));
        out_headers.insert(header::CONTENT_TYPE, content_type);
        if let Ok(ua) = HeaderValue::from_str(user_agent) {
            out_headers.insert(header::USER_AGENT, ua);
        }
        if let Some(ip) = client_ip.as_deref()
            && let Ok(val) = HeaderValue::from_str(ip)
        {
            out_headers.insert(HeaderName::from_static("x-forwarded-for"), val);
        }
        if let Some(debug) = req.headers().get("x-debug-request") {
            out_headers.insert(HeaderName::from_static("x-debug-request"), debug.clone());
        }

        let upstream = match send_with_preflight_retry(
            cfg.transport.as_ref(),
            TransportRequest {
                method: Method::POST,
                url: cfg.event_endpoint.clone(),
                headers: out_headers,
                body,
                timeout: cfg.retry.timeout,
            },
            cfg.retry,
        )
        .await
        {
            Ok(res) => res,
            Err(err) => {
                tracing::warn!("plausible upstream event proxy failed: {err}");
                return Response::builder()
                    .status(StatusCode::BAD_GATEWAY)
                    .body("Upstream event proxy failed");
            }
        };

        let mut builder = Response::builder().status(upstream.status);
        for key in [header::CONTENT_TYPE, header::CACHE_CONTROL] {
            if let Some(val) = upstream.headers.get(&key) {
                builder = builder.header(key, val.clone());
            }
        }
        builder.body(upstream.body)
    }

    async fn cached_or_refresh(&self) -> Result<ScriptCacheEntry, String> {
        let ttl = self.inner.config.script_cache_ttl;
        if let Some(entry) = self.inner.cache.read().clone()
            && entry.fetched_at.elapsed() < ttl
        {
            return Ok(entry);
        }

        let _guard = self.inner.refresh_lock.lock().await;
        if let Some(entry) = self.inner.cache.read().clone()
            && entry.fetched_at.elapsed() < ttl
        {
            return Ok(entry);
        }

        let cfg = &self.inner.config;
        let res = send_with_asset_retry(
            cfg.transport.as_ref(),
            TransportRequest {
                method: Method::GET,
                url: cfg.upstream_script_url.clone(),
                headers: HeaderMap::new(),
                body: Vec::new(),
                timeout: cfg.script_retry.timeout,
            },
            cfg.script_retry,
        )
        .await
        .map_err(|err| err.to_string())?;

        if !res.status.is_success() {
            return Err(format!("upstream status {}", res.status));
        }

        let header_str = |key: header::HeaderName| {
            res.headers
                .get(key)
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned)
        };
        let entry = ScriptCacheEntry {
            body: res.body,
            etag: header_str(header::ETAG),
            last_modified: header_str(header::LAST_MODIFIED),
            content_type: header_str(header::CONTENT_TYPE)
                .unwrap_or_else(|| "application/javascript".to_owned()),
            fetched_at: Instant::now(),
        };
        *self.inner.cache.write() = Some(entry.clone());
        Ok(entry)
    }
}

fn build_script_response(
    status: StatusCode,
    entry: &ScriptCacheEntry,
    max_age_secs: u64,
    body: Vec<u8>,
) -> Response {
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, entry.content_type.as_str())
        .header(
            header::CACHE_CONTROL,
            format!("public, max-age={max_age_secs}"),
        );
    if let Some(ref etag) = entry.etag {
        builder = builder.header(header::ETAG, etag.as_str());
    }
    if let Some(ref lm) = entry.last_modified {
        builder = builder.header(header::LAST_MODIFIED, lm.as_str());
    }
    builder.body(body)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use parking_lot::Mutex;
    use poem::Request;
    use poem::http::{HeaderMap, HeaderValue, Method, StatusCode, header};

    use super::{PlausibleProxy, ProxyConfig};
    use crate::dedup::{DedupCache, FingerprintInputs, InMemoryDedupCache, fingerprint};
    use crate::transport::{
        BoxFuture, PlausibleTransport, TransportError, TransportRequest, TransportResponse,
    };

    struct ScriptAndEventMock {
        script_fetches: AtomicUsize,
        event_calls: Mutex<Vec<TransportRequest>>,
        script_delay: Duration,
    }

    impl ScriptAndEventMock {
        fn new(script_delay: Duration) -> Arc<Self> {
            Arc::new(Self {
                script_fetches: AtomicUsize::new(0),
                event_calls: Mutex::new(Vec::new()),
                script_delay,
            })
        }
    }

    impl PlausibleTransport for ScriptAndEventMock {
        fn send(
            &self,
            req: TransportRequest,
        ) -> BoxFuture<'static, Result<TransportResponse, TransportError>> {
            if req.method == Method::GET {
                self.script_fetches.fetch_add(1, Ordering::SeqCst);
                let delay = self.script_delay;
                return Box::pin(async move {
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/javascript"),
                    );
                    headers.insert(header::ETAG, HeaderValue::from_static("\"abc\""));
                    headers.insert(
                        header::LAST_MODIFIED,
                        HeaderValue::from_static("Mon, 01 Jan 2026 00:00:00 GMT"),
                    );
                    Ok(TransportResponse {
                        status: StatusCode::OK,
                        headers,
                        body: b"window.plausible=1".to_vec(),
                    })
                });
            }
            self.event_calls.lock().push(req);
            Box::pin(async {
                let mut headers = HeaderMap::new();
                headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
                Ok(TransportResponse {
                    status: StatusCode::ACCEPTED,
                    headers,
                    body: b"ok".to_vec(),
                })
            })
        }
    }

    // [spec:frosh:req:plausible.proxy-and-outbound/test]
    #[tokio::test]
    async fn script_proxy_caches_coalesces_and_returns_304() -> Result<(), String> {
        struct Report {
            get_status: u16,
            get_body: String,
            cache_control: Option<String>,
            head_status: u16,
            head_body: String,
            etag_304: u16,
            modified_304: u16,
            post_405: u16,
            upstream_fetches: usize,
        }

        async fn produce() -> Report {
            let mock = ScriptAndEventMock::new(Duration::from_millis(15));
            let mut cfg = ProxyConfig::new("https://plausible.io/js/pa-abc.js");
            cfg.script_cache_ttl = Duration::from_secs(3600);
            cfg.transport = mock.clone();
            let proxy = PlausibleProxy::new(cfg);

            let req1 = Request::builder().uri("/a/s.js".parse().unwrap()).finish();
            let req2 = Request::builder().uri("/a/s.js".parse().unwrap()).finish();
            let (res1, _res2) = tokio::join!(proxy.script(&req1), proxy.script(&req2));
            let get_status = res1.status().as_u16();
            let cache_control = res1
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let get_body = res1.into_body().into_string().await.unwrap();

            let head_req = Request::builder()
                .method(Method::HEAD)
                .uri("/a/s.js".parse().unwrap())
                .finish();
            let head_res = proxy.script(&head_req).await;
            let head_status = head_res.status().as_u16();
            let head_body = head_res.into_body().into_string().await.unwrap();

            let etag_req = Request::builder()
                .uri("/a/s.js".parse().unwrap())
                .header(header::IF_NONE_MATCH, "\"abc\"")
                .finish();
            let etag_304 = proxy.script(&etag_req).await.status().as_u16();

            let mod_req = Request::builder()
                .uri("/a/s.js".parse().unwrap())
                .header(header::IF_MODIFIED_SINCE, "Mon, 01 Jan 2026 00:00:00 GMT")
                .finish();
            let modified_304 = proxy.script(&mod_req).await.status().as_u16();

            let post_req = Request::builder()
                .method(Method::POST)
                .uri("/a/s.js".parse().unwrap())
                .finish();
            let post_405 = proxy.script(&post_req).await.status().as_u16();

            Report {
                get_status,
                get_body,
                cache_control,
                head_status,
                head_body,
                etag_304,
                modified_304,
                post_405,
                upstream_fetches: mock.script_fetches.load(Ordering::SeqCst),
            }
        }

        fn assert_report(
            Report {
                get_status,
                get_body,
                cache_control,
                head_status,
                head_body,
                etag_304,
                modified_304,
                post_405,
                upstream_fetches,
            }: Report,
        ) -> Result<(), String> {
            if get_status != 200
                || get_body != "window.plausible=1"
                || cache_control.as_deref() != Some("public, max-age=3600")
            {
                return Err(format!(
                    "script GET failed: {get_status} {get_body:?} {cache_control:?}"
                ));
            }
            if head_status != 200 || !head_body.is_empty() {
                return Err(format!("HEAD failed: {head_status} {head_body:?}"));
            }
            if etag_304 != 304 || modified_304 != 304 || post_405 != 405 {
                return Err(format!(
                    "conditional/method checks failed: etag={etag_304} mod={modified_304} post={post_405}"
                ));
            }
            if upstream_fetches != 1 {
                return Err(format!(
                    "expected single-flight fetch count 1, got {upstream_fetches}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:plausible.script-field-names/test]
    #[tokio::test]
    async fn pageviews_of_either_script_are_recognised() -> Result<(), String> {
        struct Report {
            forwarded: Vec<(&'static str, Vec<Vec<u8>>)>,
        }

        async fn produce() -> Report {
            let mut forwarded = Vec::new();
            for body in [
                r#"{"n":"pageview","v":37,"u":"https://e.com/blog","d":"e.com","r":null}"#,
                r#"{"name":"pageview","url":"https://e.com/blog","domain":"e.com"}"#,
            ] {
                let mock = ScriptAndEventMock::new(Duration::ZERO);
                let dedup = Arc::new(InMemoryDedupCache::default());
                dedup.register(&fingerprint(&FingerprintInputs {
                    user_agent: "Mozilla/5.0",
                    client_ip: "203.0.113.9",
                    accept_language: None,
                    pathname: "https://e.com/blog",
                    event_name: "pageview",
                }));
                let mut cfg = ProxyConfig::new("https://plausible.io/js/pa-abc.js");
                cfg.transport = mock.clone();
                cfg.dedup = Some(dedup);
                let proxy = PlausibleProxy::new(cfg);
                // The server has counted one view, so the second is a view of its own.
                for _ in 0..2 {
                    let req = Request::builder()
                        .method(Method::POST)
                        .uri("/a/e".parse().unwrap())
                        .header("user-agent", "Mozilla/5.0")
                        .header("x-real-ip", "203.0.113.9")
                        .finish();
                    proxy.event(&req, body.into(), None).await;
                }
                let calls = mock.event_calls.lock();
                forwarded.push((body, calls.iter().map(|call| call.body.clone()).collect()));
            }
            Report { forwarded }
        }

        fn assert_report(Report { forwarded }: Report) -> Result<(), String> {
            for (body, sent) in forwarded {
                if sent != [body.as_bytes()] {
                    return Err(format!("{body} was sent {} times", sent.len()));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:plausible.proxy-and-outbound/test]
    #[tokio::test]
    async fn event_proxy_dedups_and_strips_sensitive_headers() -> Result<(), String> {
        struct Report {
            get_405: u16,
            dedup_status: u16,
            dedup_forwarded: usize,
            forwarded_status: u16,
            forwarded_xff: Option<String>,
            forwarded_debug: Option<String>,
            cookie_stripped: bool,
            auth_stripped: bool,
            custom_endpoint_used: bool,
        }

        async fn produce() -> Report {
            let mock = ScriptAndEventMock::new(Duration::ZERO);
            let dedup = Arc::new(InMemoryDedupCache::default());
            dedup.register(&fingerprint(&FingerprintInputs {
                user_agent: "Mozilla/5.0",
                client_ip: "203.0.113.9",
                accept_language: None,
                pathname: "https://e.com/blog",
                event_name: "pageview",
            }));

            let mut cfg = ProxyConfig::new("https://plausible.io/js/pa-abc.js");
            cfg.event_endpoint = "https://custom.example/api/event".to_owned();
            cfg.transport = mock.clone();
            cfg.dedup = Some(dedup);
            let proxy = PlausibleProxy::new(cfg);

            let get_req = Request::builder().uri("/a/e".parse().unwrap()).finish();
            let get_405 = proxy
                .event(&get_req, Vec::new(), None)
                .await
                .status()
                .as_u16();

            let dup_req = Request::builder()
                .method(Method::POST)
                .uri("/a/e".parse().unwrap())
                .header("user-agent", "Mozilla/5.0")
                .header("x-real-ip", "203.0.113.9")
                .header("content-type", "application/json")
                .finish();
            let dup_body =
                br#"{"name":"pageview","url":"https://e.com/blog","domain":"e.com"}"#.to_vec();
            let dedup_status = proxy
                .event(&dup_req, dup_body, None)
                .await
                .status()
                .as_u16();
            let dedup_forwarded = mock.event_calls.lock().len();

            let fwd_req = Request::builder()
                .method(Method::POST)
                .uri("/a/e".parse().unwrap())
                .header("user-agent", "Mozilla/5.0")
                .header("x-real-ip", "203.0.113.9")
                .header("x-forwarded-for", "1.2.3.4")
                .header("x-debug-request", "true")
                .header("cookie", "session=secret")
                .header("authorization", "Bearer secret")
                .header("content-type", "application/json")
                .finish();
            let fwd_body =
                br#"{"name":"Signup","url":"https://e.com/blog","domain":"e.com"}"#.to_vec();
            let forwarded_status = proxy
                .event(&fwd_req, fwd_body, None)
                .await
                .status()
                .as_u16();

            let calls = mock.event_calls.lock();
            let sent = &calls[0];
            let hdr = |k| {
                sent.headers
                    .get(k)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned)
            };
            Report {
                get_405,
                dedup_status,
                dedup_forwarded,
                forwarded_status,
                forwarded_xff: hdr("x-forwarded-for"),
                forwarded_debug: hdr("x-debug-request"),
                cookie_stripped: sent.headers.get("cookie").is_none(),
                auth_stripped: sent.headers.get("authorization").is_none(),
                custom_endpoint_used: sent.url == "https://custom.example/api/event",
            }
        }

        fn assert_report(
            Report {
                get_405,
                dedup_status,
                dedup_forwarded,
                forwarded_status,
                forwarded_xff,
                forwarded_debug,
                cookie_stripped,
                auth_stripped,
                custom_endpoint_used,
            }: Report,
        ) -> Result<(), String> {
            if get_405 != 405 || dedup_status != 202 || dedup_forwarded != 0 {
                return Err(format!(
                    "dedup/method failed: 405={get_405} dedup={dedup_status} fwd={dedup_forwarded}"
                ));
            }
            if forwarded_status != 202
                || forwarded_xff.as_deref() != Some("203.0.113.9")
                || forwarded_debug.as_deref() != Some("true")
            {
                return Err(format!(
                    "forwarding failed: status={forwarded_status} xff={forwarded_xff:?} debug={forwarded_debug:?}"
                ));
            }
            if !cookie_stripped || !auth_stripped || !custom_endpoint_used {
                return Err(format!(
                    "security/endpoint failed: cookie={cookie_stripped} auth={auth_stripped} url={custom_endpoint_used}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
