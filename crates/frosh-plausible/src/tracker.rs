use std::collections::BTreeMap;
use std::sync::Arc;

use poem::Request;
use poem::http::header;
use url::Url;

use crate::dedup::{DedupCache, FingerprintInputs, fingerprint};
use crate::event::{
    DEFAULT_EVENT_ENDPOINT, EventPayload, ForwardHeaders, RetryOptions, Revenue, SendEventOptions,
    send_event,
};
use crate::headers::{
    DEFAULT_IP_HEADERS, extract_client_ip, extract_referrer, extract_url, extract_user_agent,
    url_host_with_port,
};
use crate::transport::{PlausibleTransport, ReqwestTransport, TransportError};

pub type DefaultPropsFn = Arc<dyn Fn(&Request) -> BTreeMap<String, String> + Send + Sync>;
pub type RemoteAddrFn = Arc<dyn Fn(&Request) -> Option<String> + Send + Sync>;
pub type OnErrorFn = Arc<dyn Fn(TransportError) + Send + Sync>;

#[derive(Clone)]
pub struct TrackerConfig {
    pub domain: String,
    pub endpoint: String,
    pub transport: Arc<dyn PlausibleTransport>,
    pub default_props: Option<DefaultPropsFn>,
    pub ip_headers: Vec<String>,
    pub fire_and_forget: bool,
    pub remote_addr: Option<RemoteAddrFn>,
    pub on_error: Option<OnErrorFn>,
    pub debug: bool,
    pub retry: RetryOptions,
    pub dedup: Option<Arc<dyn DedupCache>>,
}

impl TrackerConfig {
    pub fn new(domain: impl Into<String>) -> Self {
        Self {
            domain: domain.into(),
            endpoint: DEFAULT_EVENT_ENDPOINT.to_owned(),
            transport: Arc::new(ReqwestTransport::new()),
            default_props: None,
            ip_headers: DEFAULT_IP_HEADERS.iter().map(|s| (*s).to_owned()).collect(),
            fire_and_forget: true,
            remote_addr: None,
            on_error: None,
            debug: false,
            retry: RetryOptions::default(),
            dedup: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventOverrides {
    pub url: Option<String>,
    pub referrer: Option<String>,
    pub props: BTreeMap<String, String>,
    pub revenue: Option<Revenue>,
    pub interactive: Option<bool>,
    pub user_agent: Option<String>,
    pub client_ip: Option<String>,
}

impl EventOverrides {
    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    pub fn referrer(mut self, referrer: impl Into<String>) -> Self {
        self.referrer = Some(referrer.into());
        self
    }

    pub fn prop(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.props.insert(key.into(), value.into());
        self
    }

    pub fn revenue(mut self, currency: impl Into<String>, amount: impl Into<String>) -> Self {
        self.revenue = Some(Revenue {
            currency: currency.into(),
            amount: amount.into(),
        });
        self
    }

    pub fn interactive(mut self, interactive: bool) -> Self {
        self.interactive = Some(interactive);
        self
    }

    pub fn user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = Some(user_agent.into());
        self
    }

    pub fn client_ip(mut self, client_ip: impl Into<String>) -> Self {
        self.client_ip = Some(client_ip.into());
        self
    }
}

#[derive(Clone, Copy)]
pub struct TrackRequest<'a> {
    pub req: &'a Request,
    pub remote_addr: Option<&'a str>,
    pub scheme: Option<&'a str>,
}

impl<'a> TrackRequest<'a> {
    pub fn from_request(req: &'a Request) -> Self {
        Self {
            req,
            remote_addr: None,
            scheme: None,
        }
    }

    pub fn with_remote_addr(mut self, remote_addr: Option<&'a str>) -> Self {
        self.remote_addr = remote_addr;
        self
    }

    pub fn with_scheme(mut self, scheme: Option<&'a str>) -> Self {
        self.scheme = scheme;
        self
    }
}

// [spec:frosh:req:plausible.tracker-and-detect]
#[derive(Clone)]
pub struct PlausibleTracker {
    config: Arc<TrackerConfig>,
}

impl PlausibleTracker {
    pub fn new(config: TrackerConfig) -> Self {
        Self {
            config: Arc::new(config),
        }
    }

    pub async fn pageview(&self, req: TrackRequest<'_>, overrides: EventOverrides) {
        self.emit(req, "pageview", overrides).await;
    }

    pub async fn event(&self, req: TrackRequest<'_>, name: &str, overrides: EventOverrides) {
        self.emit(req, name, overrides).await;
    }

    // [spec:frosh:req:plausible.tracker-and-detect]
    pub async fn not_found(&self, req: TrackRequest<'_>, mut overrides: EventOverrides) {
        let extracted = overrides
            .url
            .clone()
            .unwrap_or_else(|| extract_url(req.req, req.scheme));
        let path = Url::parse(&extracted)
            .map(|parsed| parsed.path().to_owned())
            .unwrap_or_default();
        overrides.props.entry("path".to_owned()).or_insert(path);
        self.emit(req, "404", overrides).await;
    }

    // [spec:frosh:req:plausible.tracker-and-detect]
    pub async fn download(&self, req: TrackRequest<'_>, mut overrides: EventOverrides) {
        let file_url = overrides
            .url
            .clone()
            .unwrap_or_else(|| extract_url(req.req, req.scheme));
        overrides
            .props
            .entry("url".to_owned())
            .or_insert_with(|| file_url.clone());
        overrides.url = Some(file_url);
        self.emit(req, "File Download", overrides).await;
    }

    async fn emit(&self, input: TrackRequest<'_>, name: &str, overrides: EventOverrides) {
        let cfg = Arc::clone(&self.config);
        let url = overrides
            .url
            .unwrap_or_else(|| extract_url(input.req, input.scheme));
        let host = Url::parse(&url).ok().and_then(|u| url_host_with_port(&u));

        let Some(user_agent) = overrides
            .user_agent
            .or_else(|| extract_user_agent(input.req.headers()))
        else {
            return;
        };

        let remote_fallback = input
            .remote_addr
            .map(ToOwned::to_owned)
            .or_else(|| cfg.remote_addr.as_ref().and_then(|f| f(input.req)));
        let client_ip = overrides.client_ip.or_else(|| {
            extract_client_ip(
                input.req.headers(),
                &cfg.ip_headers,
                remote_fallback.as_deref(),
            )
        });

        let mut props = cfg
            .default_props
            .as_ref()
            .map(|f| f(input.req))
            .unwrap_or_default();
        props.extend(overrides.props);

        let payload = EventPayload {
            name: name.to_owned(),
            url: url.clone(),
            domain: cfg.domain.clone(),
            referrer: overrides
                .referrer
                .or_else(|| extract_referrer(input.req.headers(), host.as_deref())),
            props: (!props.is_empty()).then_some(props),
            revenue: overrides.revenue,
            interactive: overrides.interactive,
        };

        if let (Some(dedup), Some(ip)) = (&cfg.dedup, client_ip.as_deref())
            && name == "pageview"
        {
            let accept_lang = input
                .req
                .headers()
                .get(header::ACCEPT_LANGUAGE)
                .and_then(|v| v.to_str().ok());
            dedup.register(&fingerprint(&FingerprintInputs {
                user_agent: &user_agent,
                client_ip: ip,
                accept_language: accept_lang,
                pathname: &url,
                event_name: name,
            }));
        }

        let forward = ForwardHeaders {
            user_agent,
            client_ip,
            debug: cfg.debug,
        };
        let task = async move {
            let outcome = send_event(
                cfg.transport.as_ref(),
                SendEventOptions {
                    payload,
                    forward,
                    endpoint: Some(&cfg.endpoint),
                    retry: Some(cfg.retry),
                },
            )
            .await;
            if let Err(err) = outcome {
                if let Some(on_error) = &cfg.on_error {
                    on_error(err);
                } else {
                    tracing::debug!("plausible event delivery failed: {err}");
                }
            }
        };

        if self.config.fire_and_forget {
            tokio::spawn(task);
        } else {
            task.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::Duration;

    use parking_lot::Mutex;
    use poem::Request;
    use poem::http::{HeaderMap, StatusCode};

    use super::{EventOverrides, PlausibleTracker, TrackRequest, TrackerConfig};
    use crate::dedup::{DedupCache, FingerprintInputs, InMemoryDedupCache, fingerprint};
    use crate::transport::{
        BoxFuture, PlausibleTransport, TransportError, TransportRequest, TransportResponse,
    };

    struct CaptureTransport {
        calls: Mutex<Vec<TransportRequest>>,
        fail: Option<TransportError>,
    }

    impl CaptureTransport {
        fn ok() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                fail: None,
            })
        }

        fn failing(err: TransportError) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                fail: Some(err),
            })
        }
    }

    impl PlausibleTransport for CaptureTransport {
        fn send(
            &self,
            req: TransportRequest,
        ) -> BoxFuture<'static, Result<TransportResponse, TransportError>> {
            self.calls.lock().push(req);
            let fail = self.fail.clone();
            Box::pin(async move {
                match fail {
                    Some(err) => Err(err),
                    None => Ok(TransportResponse {
                        status: StatusCode::ACCEPTED,
                        headers: HeaderMap::new(),
                        body: Vec::new(),
                    }),
                }
            })
        }
    }

    // [spec:frosh:req:plausible.tracker-and-detect/test]
    #[tokio::test]
    async fn tracker_emits_pageview_404_download_and_custom() -> Result<(), String> {
        struct Report {
            pageview_body: serde_json::Value,
            pageview_xff: Option<String>,
            skipped_no_ua: usize,
            same_host_ref_present: bool,
            not_found_body: serde_json::Value,
            download_body: serde_json::Value,
            custom_body: serde_json::Value,
            dedup_claimed: bool,
        }

        async fn produce() -> Report {
            let transport = CaptureTransport::ok();
            let dedup = Arc::new(InMemoryDedupCache::default());
            let mut cfg = TrackerConfig::new("example.com");
            cfg.transport = transport.clone();
            cfg.fire_and_forget = false;
            cfg.dedup = Some(dedup.clone());
            cfg.default_props = Some(Arc::new(|_| {
                BTreeMap::from([
                    ("tier".to_owned(), "free".to_owned()),
                    ("override".to_owned(), "default".to_owned()),
                ])
            }));
            let tracker = PlausibleTracker::new(cfg);

            let pv_req = Request::builder()
                .uri("http://localhost:8000/blog?x=1".parse().unwrap())
                .header("user-agent", "Mozilla/5.0")
                .header("x-forwarded-for", "198.51.100.4")
                .header("x-forwarded-proto", "https")
                .header("x-forwarded-host", "example.com")
                .header("referer", "https://google.com/search")
                .finish();
            tracker
                .pageview(
                    TrackRequest::from_request(&pv_req),
                    EventOverrides::default(),
                )
                .await;

            let dedup_claimed = dedup.claim(&fingerprint(&FingerprintInputs {
                user_agent: "Mozilla/5.0",
                client_ip: "198.51.100.4",
                accept_language: None,
                pathname: "https://example.com/blog?x=1",
                event_name: "pageview",
            }));

            let count_before_no_ua = transport.calls.lock().len();
            let no_ua_req = Request::builder()
                .uri("https://example.com/".parse().unwrap())
                .finish();
            tracker
                .pageview(
                    TrackRequest::from_request(&no_ua_req),
                    EventOverrides::default(),
                )
                .await;
            let skipped_no_ua = transport.calls.lock().len() - count_before_no_ua;

            let same_ref_req = Request::builder()
                .uri("https://example.com/b".parse().unwrap())
                .header("user-agent", "M/1")
                .header("referer", "https://example.com/a")
                .finish();
            tracker
                .pageview(
                    TrackRequest::from_request(&same_ref_req),
                    EventOverrides::default(),
                )
                .await;

            let missing_req = Request::builder()
                .uri("https://example.com/missing".parse().unwrap())
                .header("user-agent", "M/1")
                .finish();
            tracker
                .not_found(
                    TrackRequest::from_request(&missing_req),
                    EventOverrides::default(),
                )
                .await;

            let dl_req = Request::builder()
                .uri("https://example.com/x.pdf".parse().unwrap())
                .header("user-agent", "M/1")
                .finish();
            tracker
                .download(
                    TrackRequest::from_request(&dl_req),
                    EventOverrides::default(),
                )
                .await;

            let buy_req = Request::builder()
                .uri("https://example.com/co".parse().unwrap())
                .header("user-agent", "M/1")
                .finish();
            tracker
                .event(
                    TrackRequest::from_request(&buy_req),
                    "Purchase",
                    EventOverrides::default()
                        .prop("override", "caller")
                        .revenue("EUR", "9.99")
                        .interactive(false),
                )
                .await;

            let calls = transport.calls.lock();
            let body = |idx: usize| serde_json::from_slice(&calls[idx].body).unwrap();
            let same_ref_body: serde_json::Value = body(1);
            Report {
                pageview_body: body(0),
                pageview_xff: calls[0]
                    .headers
                    .get("x-forwarded-for")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned),
                skipped_no_ua,
                same_host_ref_present: same_ref_body.get("referrer").is_some(),
                not_found_body: body(2),
                download_body: body(3),
                custom_body: body(4),
                dedup_claimed,
            }
        }

        fn assert_report(
            Report {
                pageview_body,
                pageview_xff,
                skipped_no_ua,
                same_host_ref_present,
                not_found_body,
                download_body,
                custom_body,
                dedup_claimed,
            }: Report,
        ) -> Result<(), String> {
            if pageview_body["name"] != "pageview"
                || pageview_body["url"] != "https://example.com/blog?x=1"
                || pageview_body["referrer"] != "https://google.com/search"
                || pageview_xff.as_deref() != Some("198.51.100.4")
                || !dedup_claimed
            {
                return Err(format!(
                    "pageview mismatch: {pageview_body} xff={pageview_xff:?} dedup={dedup_claimed}"
                ));
            }
            if skipped_no_ua != 0 || same_host_ref_present {
                return Err(format!(
                    "filtering failed: no_ua={skipped_no_ua} same_ref={same_host_ref_present}"
                ));
            }
            if not_found_body["name"] != "404" || not_found_body["props"]["path"] != "/missing" {
                return Err(format!("404 mismatch: {not_found_body}"));
            }
            if download_body["name"] != "File Download"
                || download_body["props"]["url"] != "https://example.com/x.pdf"
            {
                return Err(format!("download mismatch: {download_body}"));
            }
            if custom_body["name"] != "Purchase"
                || custom_body["props"]["tier"] != "free"
                || custom_body["props"]["override"] != "caller"
                || custom_body["revenue"]["currency"] != "EUR"
                || custom_body["interactive"] != false
            {
                return Err(format!("custom event mismatch: {custom_body}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:plausible.tracker-and-detect/test]
    #[tokio::test]
    async fn fire_and_forget_routes_errors_to_on_error() -> Result<(), String> {
        struct Report {
            captured_error: Option<TransportError>,
        }

        async fn produce() -> Report {
            let seen = Arc::new(Mutex::new(None));
            let seen_clone = Arc::clone(&seen);
            let mut cfg = TrackerConfig::new("example.com");
            cfg.transport = CaptureTransport::failing(TransportError::Preflight("offline".into()));
            cfg.fire_and_forget = true;
            cfg.on_error = Some(Arc::new(move |err| {
                *seen_clone.lock() = Some(err);
            }));
            let tracker = PlausibleTracker::new(cfg);
            let req = Request::builder()
                .uri("https://example.com/".parse().unwrap())
                .header("user-agent", "M/1")
                .finish();
            tracker
                .pageview(
                    TrackRequest::from_request(&req).with_remote_addr(Some("198.51.100.42")),
                    EventOverrides::default(),
                )
                .await;
            for _ in 0..20 {
                if seen.lock().is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Report {
                captured_error: seen.lock().clone(),
            }
        }

        fn assert_report(Report { captured_error }: Report) -> Result<(), String> {
            match captured_error {
                Some(TransportError::Preflight(msg)) if msg == "offline" => Ok(()),
                other => Err(format!("expected preflight error, got {other:?}")),
            }
        }

        assert_report(produce().await)
    }
}
