use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use frosh_server::{App, Context, Middleware, RouteResult};
use poem::http::StatusCode;
use poem::{Request, Response};

use crate::dedup::{DedupCache, DedupOptions, InMemoryDedupCache};
use crate::detect::{is_download, should_pageview};
use crate::event::{DEFAULT_EVENT_ENDPOINT, RetryOptions};
use crate::headers::{DEFAULT_IP_HEADERS, extract_url};
use crate::outbound::{OutboundConfig, OutboundHandler, ValidateTargetFn};
use crate::proxy::{PlausibleProxy, ProxyConfig};
use crate::tracker::{
    DefaultPropsFn, EventOverrides, OnErrorFn, PlausibleTracker, RemoteAddrFn, TrackRequest,
    TrackerConfig,
};
use crate::transport::{BoxFuture, PlausibleTransport, ReqwestTransport};

pub type ExcludeFn = Arc<dyn Fn(&Request) -> bool + Send + Sync>;
pub type PageviewPredicateFn = Arc<dyn Fn(&Request, &Response) -> bool + Send + Sync>;

#[derive(Clone, Default)]
pub enum TrackPageviews {
    #[default]
    Enabled,
    Disabled,
    Predicate(PageviewPredicateFn),
}

#[derive(Clone, Default)]
pub enum TrackDownloads {
    #[default]
    Enabled,
    Disabled,
    Extensions(HashSet<String>),
}

#[derive(Clone, Default)]
pub enum DedupSetting {
    /// Enabled automatically whenever `mount_proxy` is true.
    #[default]
    Auto,
    Disabled,
    Options(DedupOptions),
    Custom(Arc<dyn DedupCache>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlausibleConfigError {
    pub message: String,
}

impl fmt::Display for PlausibleConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PlausibleConfigError {}

#[derive(Clone)]
pub struct PlausibleConfig {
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
    pub script_retry: RetryOptions,
    pub script_cache_ttl: Duration,
    pub upstream_script_url: Option<String>,
    pub script_path: Option<String>,
    pub event_path: Option<String>,
    pub outbound_path: Option<String>,
    pub mount_proxy: bool,
    pub outbound_param: String,
    pub outbound_event_name: String,
    pub outbound_validate: Option<ValidateTargetFn>,
    pub track_pageviews: TrackPageviews,
    pub track_404: bool,
    pub track_downloads: TrackDownloads,
    pub exclude: Option<ExcludeFn>,
    pub dedup: DedupSetting,
}

impl PlausibleConfig {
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
            script_retry: RetryOptions {
                attempts: 3,
                ..RetryOptions::default()
            },
            script_cache_ttl: Duration::from_secs(86_400),
            upstream_script_url: None,
            script_path: None,
            event_path: None,
            outbound_path: None,
            mount_proxy: true,
            outbound_param: "url".to_owned(),
            outbound_event_name: "Outbound Link: Click".to_owned(),
            outbound_validate: None,
            track_pageviews: TrackPageviews::Enabled,
            track_404: true,
            track_downloads: TrackDownloads::Enabled,
            exclude: None,
            dedup: DedupSetting::Auto,
        }
    }

    pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }

    pub fn transport(mut self, transport: Arc<dyn PlausibleTransport>) -> Self {
        self.transport = transport;
        self
    }

    pub fn ip_headers<S: AsRef<str>>(mut self, headers: impl IntoIterator<Item = S>) -> Self {
        self.ip_headers = headers.into_iter().map(|s| s.as_ref().to_owned()).collect();
        self
    }

    pub fn upstream_script_url(mut self, url: impl Into<String>) -> Self {
        self.upstream_script_url = Some(url.into());
        self
    }

    pub fn script_path(mut self, path: impl Into<String>) -> Self {
        self.script_path = Some(path.into());
        self
    }

    pub fn event_path(mut self, path: impl Into<String>) -> Self {
        self.event_path = Some(path.into());
        self
    }

    pub fn outbound_path(mut self, path: impl Into<String>) -> Self {
        self.outbound_path = Some(path.into());
        self
    }

    pub fn mount_proxy(mut self, mount: bool) -> Self {
        self.mount_proxy = mount;
        self
    }

    pub fn fire_and_forget(mut self, enabled: bool) -> Self {
        self.fire_and_forget = enabled;
        self
    }

    pub fn track_pageviews(mut self, setting: TrackPageviews) -> Self {
        self.track_pageviews = setting;
        self
    }

    pub fn track_404(mut self, enabled: bool) -> Self {
        self.track_404 = enabled;
        self
    }

    pub fn track_downloads(mut self, setting: TrackDownloads) -> Self {
        self.track_downloads = setting;
        self
    }

    pub fn exclude<F>(mut self, predicate: F) -> Self
    where
        F: Fn(&Request) -> bool + Send + Sync + 'static,
    {
        self.exclude = Some(Arc::new(predicate));
        self
    }

    pub fn dedup(mut self, setting: DedupSetting) -> Self {
        self.dedup = setting;
        self
    }

    pub fn retry(mut self, retry: RetryOptions) -> Self {
        self.retry = retry;
        self
    }

    pub fn script_cache_ttl(mut self, ttl: Duration) -> Self {
        self.script_cache_ttl = ttl;
        self
    }

    fn resolve_dedup(&self) -> Option<Arc<dyn DedupCache>> {
        match &self.dedup {
            DedupSetting::Disabled => None,
            DedupSetting::Custom(cache) => Some(Arc::clone(cache)),
            DedupSetting::Options(opts) => Some(Arc::new(InMemoryDedupCache::new(opts.clone()))),
            DedupSetting::Auto => self
                .mount_proxy
                .then(|| Arc::new(InMemoryDedupCache::default()) as Arc<dyn DedupCache>),
        }
    }

    fn build_tracker(&self, dedup: Option<Arc<dyn DedupCache>>) -> PlausibleTracker {
        PlausibleTracker::new(TrackerConfig {
            domain: self.domain.clone(),
            endpoint: self.endpoint.clone(),
            transport: Arc::clone(&self.transport),
            default_props: self.default_props.clone(),
            ip_headers: self.ip_headers.clone(),
            fire_and_forget: self.fire_and_forget,
            remote_addr: self.remote_addr.clone(),
            on_error: self.on_error.clone(),
            debug: self.debug,
            retry: self.retry,
            dedup,
        })
    }
}

struct MiddlewareInner {
    tracker: PlausibleTracker,
    track_pageviews: TrackPageviews,
    track_404: bool,
    track_downloads: TrackDownloads,
    exclude: Option<ExcludeFn>,
    skip_paths: Vec<String>,
}

// [spec:frosh:req:plausible.frosh-adapter]
#[derive(Clone)]
pub struct PlausibleMiddleware {
    inner: Arc<MiddlewareInner>,
}

impl PlausibleMiddleware {
    pub fn new(config: PlausibleConfig) -> Self {
        let dedup = config.resolve_dedup();
        Self::from_config_and_dedup(&config, dedup, Vec::new())
    }

    fn from_config_and_dedup(
        config: &PlausibleConfig,
        dedup: Option<Arc<dyn DedupCache>>,
        skip_paths: Vec<String>,
    ) -> Self {
        let tracker = config.build_tracker(dedup);
        Self {
            inner: Arc::new(MiddlewareInner {
                tracker,
                track_pageviews: config.track_pageviews.clone(),
                track_404: config.track_404,
                track_downloads: config.track_downloads.clone(),
                exclude: config.exclude.clone(),
                skip_paths,
            }),
        }
    }

    pub fn tracker(&self) -> &PlausibleTracker {
        &self.inner.tracker
    }
}

fn snapshot_request_head(req: &Request) -> Request {
    let mut snap = Request::builder()
        .method(req.method().clone())
        .uri(req.uri().clone())
        .version(req.version())
        .finish();
    *snap.headers_mut() = req.headers().clone();
    snap
}

impl<S: Clone + Send + Sync + 'static> Middleware<S> for PlausibleMiddleware {
    // [spec:frosh:req:plausible.frosh-adapter]
    fn call(&self, mut ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let inner = Arc::clone(&self.inner);
        ctx.req_mut().extensions_mut().insert(inner.tracker.clone());

        let path = ctx.url().path().to_owned();
        let excluded = inner.skip_paths.iter().any(|p| p == &path)
            || inner.exclude.as_ref().is_some_and(|f| f(ctx.req()));
        let req_snap = (!excluded).then(|| snapshot_request_head(ctx.req()));
        let remote_addr = ctx.info().remote_addr.clone();
        let scheme = (!ctx.info().scheme.is_empty()).then(|| ctx.info().scheme.clone());

        Box::pin(async move {
            let outcome = ctx.next().await;
            let Some(req_snap) = req_snap else {
                return outcome;
            };

            let url = extract_url(&req_snap, scheme.as_deref());
            let track_req = TrackRequest::from_request(&req_snap)
                .with_remote_addr(remote_addr.as_deref())
                .with_scheme(scheme.as_deref());

            match outcome {
                Ok(res) => {
                    if inner.track_404 && res.status() == StatusCode::NOT_FOUND {
                        inner
                            .tracker
                            .not_found(track_req, EventOverrides::default().url(url))
                            .await;
                        return Ok(res);
                    }

                    let matched_download = match &inner.track_downloads {
                        TrackDownloads::Disabled => false,
                        TrackDownloads::Enabled => {
                            is_download(req_snap.method(), &url, res.status(), res.headers(), None)
                        }
                        TrackDownloads::Extensions(exts) => is_download(
                            req_snap.method(),
                            &url,
                            res.status(),
                            res.headers(),
                            Some(exts),
                        ),
                    };
                    if matched_download {
                        inner
                            .tracker
                            .download(track_req, EventOverrides::default().url(url))
                            .await;
                        return Ok(res);
                    }

                    let matched_pageview = match &inner.track_pageviews {
                        TrackPageviews::Disabled => false,
                        TrackPageviews::Enabled => {
                            should_pageview(req_snap.method(), res.status(), res.headers())
                        }
                        TrackPageviews::Predicate(pred) => pred(&req_snap, &res),
                    };
                    if matched_pageview {
                        inner
                            .tracker
                            .pageview(track_req, EventOverrides::default().url(url))
                            .await;
                    }
                    Ok(res)
                }
                Err(err) => {
                    // Unmatched routes without a custom not_found handler surface as Err(404).
                    if inner.track_404 && err.status() == StatusCode::NOT_FOUND {
                        inner
                            .tracker
                            .not_found(track_req, EventOverrides::default().url(url))
                            .await;
                    }
                    Err(err)
                }
            }
        })
    }
}

// [spec:frosh:req:plausible.frosh-adapter]
pub fn try_install_plausible<S: Clone + Send + Sync + 'static>(
    mut app: App<S>,
    config: PlausibleConfig,
) -> Result<App<S>, PlausibleConfigError> {
    let dedup = config.resolve_dedup();
    let mut skip_paths = Vec::new();

    if config.mount_proxy {
        let (Some(upstream), Some(script_path), Some(event_path)) = (
            config.upstream_script_url.clone().filter(|s| !s.is_empty()),
            config.script_path.clone().filter(|s| !s.is_empty()),
            config.event_path.clone().filter(|s| !s.is_empty()),
        ) else {
            return Err(PlausibleConfigError {
                message: "install_plausible(): script_path, event_path, and upstream_script_url are required when mount_proxy is enabled".to_owned(),
            });
        };

        let proxy = PlausibleProxy::new(ProxyConfig {
            upstream_script_url: upstream,
            event_endpoint: config.endpoint.clone(),
            script_cache_ttl: config.script_cache_ttl,
            transport: Arc::clone(&config.transport),
            ip_headers: config.ip_headers.clone(),
            remote_addr: config.remote_addr.clone(),
            retry: config.retry,
            script_retry: config.script_retry,
            dedup: dedup.clone(),
        });

        let get_proxy = proxy.clone();
        let head_proxy = proxy.clone();
        let post_proxy = proxy;
        app = app
            .get(&script_path, move |ctx: Context<S>| {
                let proxy = get_proxy.clone();
                async move { proxy.script(ctx.req()).await }
            })
            .head(&script_path, move |ctx: Context<S>| {
                let proxy = head_proxy.clone();
                async move { proxy.script(ctx.req()).await }
            })
            .post(&event_path, move |mut ctx: Context<S>| {
                let proxy = post_proxy.clone();
                async move {
                    let body = ctx.req_mut().take_body().into_vec().await?;
                    let remote = ctx.info().remote_addr.clone();
                    Ok::<Response, poem::Error>(
                        proxy.event(ctx.req(), body, remote.as_deref()).await,
                    )
                }
            });
        skip_paths.push(script_path);
        skip_paths.push(event_path);
    }

    if let Some(outbound_path) = config.outbound_path.clone().filter(|s| !s.is_empty()) {
        let outbound = OutboundHandler::new(OutboundConfig {
            domain: config.domain.clone(),
            endpoint: config.endpoint.clone(),
            transport: Arc::clone(&config.transport),
            default_props: config.default_props.clone(),
            ip_headers: config.ip_headers.clone(),
            remote_addr: config.remote_addr.clone(),
            on_error: config.on_error.clone(),
            debug: config.debug,
            retry: config.retry,
            param: config.outbound_param.clone(),
            event_name: config.outbound_event_name.clone(),
            validate: config.outbound_validate.clone(),
        });
        let get_outbound = outbound.clone();
        let head_outbound = outbound;
        app = app
            .get(&outbound_path, move |ctx: Context<S>| {
                let handler = get_outbound.clone();
                async move {
                    let remote = ctx.info().remote_addr.as_deref();
                    let scheme =
                        (!ctx.info().scheme.is_empty()).then_some(ctx.info().scheme.as_str());
                    handler.handle(ctx.req(), remote, scheme).await
                }
            })
            .head(&outbound_path, move |ctx: Context<S>| {
                let handler = head_outbound.clone();
                async move {
                    let remote = ctx.info().remote_addr.as_deref();
                    let scheme =
                        (!ctx.info().scheme.is_empty()).then_some(ctx.info().scheme.as_str());
                    handler.handle(ctx.req(), remote, scheme).await
                }
            });
        skip_paths.push(outbound_path);
    }

    let middleware = PlausibleMiddleware::from_config_and_dedup(&config, dedup, skip_paths);
    Ok(app.with(middleware))
}

// [spec:frosh:req:plausible.frosh-adapter]
pub fn install_plausible<S: Clone + Send + Sync + 'static>(
    app: App<S>,
    config: PlausibleConfig,
) -> App<S> {
    try_install_plausible(app, config).expect("invalid PlausibleConfig")
}

// [spec:frosh:req:plausible.frosh-adapter]
pub trait AppPlausibleExt<S>: Sized {
    fn try_with_plausible(self, config: PlausibleConfig) -> Result<Self, PlausibleConfigError>;
    fn with_plausible(self, config: PlausibleConfig) -> Self;
}

impl<S: Clone + Send + Sync + 'static> AppPlausibleExt<S> for App<S> {
    fn try_with_plausible(self, config: PlausibleConfig) -> Result<Self, PlausibleConfigError> {
        try_install_plausible(self, config)
    }

    fn with_plausible(self, config: PlausibleConfig) -> Self {
        install_plausible(self, config)
    }
}

// [spec:frosh:req:plausible.frosh-adapter]
pub trait PlausibleContextExt {
    fn plausible(&self) -> Option<&PlausibleTracker>;
    fn track_request(&self) -> TrackRequest<'_>;
}

impl<S: Clone + Send + Sync + 'static> PlausibleContextExt for Context<S> {
    fn plausible(&self) -> Option<&PlausibleTracker> {
        self.req().extensions().get::<PlausibleTracker>()
    }

    fn track_request(&self) -> TrackRequest<'_> {
        let scheme = (!self.info().scheme.is_empty()).then_some(self.info().scheme.as_str());
        TrackRequest::from_request(self.req())
            .with_remote_addr(self.info().remote_addr.as_deref())
            .with_scheme(scheme)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use frosh_server::App;
    use parking_lot::Mutex;
    use poem::Response;
    use poem::http::{HeaderMap, HeaderValue, Method, StatusCode, header};

    use super::{
        AppPlausibleExt, DedupSetting, PlausibleConfig, PlausibleContextExt, try_install_plausible,
    };
    use crate::tracker::EventOverrides;
    use crate::transport::{
        BoxFuture, PlausibleTransport, TransportError, TransportRequest, TransportResponse,
    };

    struct AdapterMock {
        script_fetches: AtomicUsize,
        events: Mutex<Vec<TransportRequest>>,
    }

    impl AdapterMock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                script_fetches: AtomicUsize::new(0),
                events: Mutex::new(Vec::new()),
            })
        }
    }

    impl PlausibleTransport for AdapterMock {
        fn send(
            &self,
            req: TransportRequest,
        ) -> BoxFuture<'static, Result<TransportResponse, TransportError>> {
            if req.method == Method::GET {
                self.script_fetches.fetch_add(1, Ordering::SeqCst);
                return Box::pin(async {
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/javascript"),
                    );
                    Ok(TransportResponse {
                        status: StatusCode::OK,
                        headers,
                        body: b"window.plausible=1".to_vec(),
                    })
                });
            }
            self.events.lock().push(req);
            Box::pin(async {
                Ok(TransportResponse {
                    status: StatusCode::ACCEPTED,
                    headers: HeaderMap::new(),
                    body: Vec::new(),
                })
            })
        }
    }

    // [spec:frosh:req:plausible.frosh-adapter/test]
    #[tokio::test]
    async fn adapter_tracks_auto_events_manual_and_exclude() -> Result<(), String> {
        struct Report {
            invalid_config_err: bool,
            event_names: Vec<String>,
            signup_plan: Option<String>,
            not_found_path: Option<String>,
            remote_ip_forwarded: Option<String>,
        }

        async fn produce() -> Report {
            let invalid_config_err =
                try_install_plausible(App::<()>::new(), PlausibleConfig::new("e.com")).is_err();

            let mock = AdapterMock::new();
            let cfg = PlausibleConfig::new("e.com")
                .transport(mock.clone())
                .mount_proxy(false)
                .fire_and_forget(false)
                .exclude(|req| {
                    let path = req.uri().path();
                    path.starts_with("/_health") || path == "/manual"
                });

            let client = App::<()>::new()
                .trust_proxy(true)
                .with_plausible(cfg)
                .get("/page", |_ctx| async {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                        .body("<h1>hi</h1>")
                })
                .get("/_health", |_ctx| async {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "text/html")
                        .body("ok")
                })
                .get("/report.pdf", |_ctx| async {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "application/pdf")
                        .body("%PDF-1.4")
                })
                .get("/manual", |ctx| async move {
                    if let Some(tracker) = ctx.plausible() {
                        tracker
                            .event(
                                ctx.track_request(),
                                "Signup",
                                EventOverrides::default().prop("plan", "pro"),
                            )
                            .await;
                    }
                    Response::builder()
                        .header(header::CONTENT_TYPE, "text/html")
                        .body("done")
                })
                .test_client();

            let send = |path: &str| {
                client
                    .get(path)
                    .header("host", "e.com")
                    .header("user-agent", "Mozilla/5.0")
                    .header("forwarded", "for=203.0.113.55;proto=https")
                    .send()
            };
            let _ = send("/page").await;
            let _ = send("/_health").await;
            let _ = send("/report.pdf").await;
            let _ = send("/manual").await;
            let _ = send("/missing").await;

            let events = mock.events.lock();
            let payloads: Vec<serde_json::Value> = events
                .iter()
                .map(|r| serde_json::from_slice(&r.body).unwrap())
                .collect();
            let event_names = payloads
                .iter()
                .map(|v| v["name"].as_str().unwrap_or_default().to_owned())
                .collect();
            let signup_plan = payloads
                .iter()
                .find(|v| v["name"] == "Signup")
                .and_then(|v| v["props"]["plan"].as_str())
                .map(str::to_owned);
            let not_found_path = payloads
                .iter()
                .find(|v| v["name"] == "404")
                .and_then(|v| v["props"]["path"].as_str())
                .map(str::to_owned);
            let remote_ip_forwarded = events[0]
                .headers
                .get("x-forwarded-for")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);

            Report {
                invalid_config_err,
                event_names,
                signup_plan,
                not_found_path,
                remote_ip_forwarded,
            }
        }

        fn assert_report(
            Report {
                invalid_config_err,
                event_names,
                signup_plan,
                not_found_path,
                remote_ip_forwarded,
            }: Report,
        ) -> Result<(), String> {
            if !invalid_config_err {
                return Err("mount_proxy without required paths must error".into());
            }
            if event_names != ["pageview", "File Download", "Signup", "404"] {
                return Err(format!("unexpected event sequence: {event_names:?}"));
            }
            if signup_plan.as_deref() != Some("pro")
                || not_found_path.as_deref() != Some("/missing")
            {
                return Err(format!(
                    "props mismatch: signup={signup_plan:?} 404={not_found_path:?}"
                ));
            }
            if remote_ip_forwarded.as_deref() != Some("203.0.113.55") {
                return Err(format!(
                    "expected ctx.info().remote_addr fallback 203.0.113.55, got {remote_ip_forwarded:?}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:plausible.frosh-adapter/test]
    #[tokio::test]
    async fn adapter_mounts_proxy_dedup_and_outbound() -> Result<(), String> {
        struct Report {
            script_status: u16,
            script_body: String,
            script_fetches: usize,
            dup_status: u16,
            after_dup_count: usize,
            after_other_url_count: usize,
            after_custom_count: usize,
            outbound_status: u16,
            outbound_location: Option<String>,
            dedup_disabled_count: usize,
        }

        async fn produce() -> Report {
            let mock = AdapterMock::new();
            let cfg = PlausibleConfig::new("e.com")
                .transport(mock.clone())
                .fire_and_forget(false)
                .upstream_script_url("https://plausible.io/js/pa-abc.js")
                .script_path("/a/s.js")
                .event_path("/a/e")
                .outbound_path("/a/o");

            let client = App::<()>::new()
                .with_plausible(cfg)
                .get("/blog", |_ctx| async {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "text/html")
                        .body("<h1>hi</h1>")
                })
                .test_client();

            let script_res = client.get("/a/s.js").send().await;
            let script_status = script_res.0.status().as_u16();
            let script_body = script_res.0.into_body().into_string().await.unwrap();
            let _ = client.head("/a/s.js").send().await;

            let _ = client
                .get("/blog")
                .header("host", "e.com")
                .header("user-agent", "Mozilla/5.0")
                .header("x-forwarded-for", "198.51.100.4")
                .header("accept-language", "en-US")
                .send()
                .await;

            let dup_res = client
                .post("/a/e")
                .header("host", "e.com")
                .header("user-agent", "Mozilla/5.0")
                .header("x-forwarded-for", "198.51.100.4")
                .header("accept-language", "en-US")
                .header("content-type", "application/json")
                .body(r#"{"name":"pageview","url":"http://e.com/blog","domain":"e.com"}"#)
                .send()
                .await;
            let dup_status = dup_res.0.status().as_u16();
            let after_dup_count = mock.events.lock().len();

            let _ = client
                .post("/a/e")
                .header("host", "e.com")
                .header("user-agent", "Mozilla/5.0")
                .header("x-forwarded-for", "198.51.100.4")
                .header("content-type", "application/json")
                .body(r#"{"name":"pageview","url":"http://e.com/other","domain":"e.com"}"#)
                .send()
                .await;
            let after_other_url_count = mock.events.lock().len();

            let _ = client
                .post("/a/e")
                .header("host", "e.com")
                .header("user-agent", "Mozilla/5.0")
                .header("x-forwarded-for", "198.51.100.4")
                .header("content-type", "application/json")
                .body(r#"{"name":"Signup","url":"http://e.com/blog","domain":"e.com"}"#)
                .send()
                .await;
            let after_custom_count = mock.events.lock().len();

            let out_res = client
                .get("/a/o?url=https%3A%2F%2Fother.example%2Fgo")
                .header("host", "e.com")
                .header("user-agent", "Mozilla/5.0")
                .header("x-forwarded-for", "198.51.100.4")
                .header("referer", "http://e.com/blog")
                .send()
                .await;
            let outbound_status = out_res.0.status().as_u16();
            let outbound_location = out_res
                .0
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);

            let mock2 = AdapterMock::new();
            let cfg2 = PlausibleConfig::new("e.com")
                .transport(mock2.clone())
                .fire_and_forget(false)
                .upstream_script_url("https://plausible.io/js/pa-abc.js")
                .script_path("/a/s.js")
                .event_path("/a/e")
                .dedup(DedupSetting::Disabled);
            let client2 = App::<()>::new()
                .with_plausible(cfg2)
                .get("/", |_ctx| async {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "text/html")
                        .body("<h1>hi</h1>")
                })
                .test_client();
            let _ = client2
                .get("/")
                .header("host", "e.com")
                .header("user-agent", "M/1")
                .header("x-forwarded-for", "198.51.100.4")
                .send()
                .await;
            let _ = client2
                .post("/a/e")
                .header("host", "e.com")
                .header("user-agent", "M/1")
                .header("x-forwarded-for", "198.51.100.4")
                .header("content-type", "application/json")
                .body(r#"{"name":"pageview","url":"http://e.com/","domain":"e.com"}"#)
                .send()
                .await;

            Report {
                script_status,
                script_body,
                script_fetches: mock.script_fetches.load(Ordering::SeqCst),
                dup_status,
                after_dup_count,
                after_other_url_count,
                after_custom_count,
                outbound_status,
                outbound_location,
                dedup_disabled_count: mock2.events.lock().len(),
            }
        }

        fn assert_report(
            Report {
                script_status,
                script_body,
                script_fetches,
                dup_status,
                after_dup_count,
                after_other_url_count,
                after_custom_count,
                outbound_status,
                outbound_location,
                dedup_disabled_count,
            }: Report,
        ) -> Result<(), String> {
            if script_status != 200 || script_body != "window.plausible=1" || script_fetches != 1 {
                return Err(format!(
                    "script proxy failed: status={script_status} body={script_body:?} fetches={script_fetches}"
                ));
            }
            if dup_status != 202
                || after_dup_count != 1
                || after_other_url_count != 2
                || after_custom_count != 3
            {
                return Err(format!(
                    "dedup integration failed: dup={dup_status} counts={after_dup_count}/{after_other_url_count}/{after_custom_count}"
                ));
            }
            if outbound_status != 302
                || outbound_location.as_deref() != Some("https://other.example/go")
                || dedup_disabled_count != 2
            {
                return Err(format!(
                    "outbound/dedup-off failed: out={outbound_status} loc={outbound_location:?} off={dedup_disabled_count}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
