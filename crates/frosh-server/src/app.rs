use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;

use poem::endpoint::BoxEndpoint;
use poem::http::{HeaderMap, Method, StatusCode, Uri, Version, header};
use poem::listener::TcpListener;
#[cfg(any(test, feature = "test-client"))]
use poem::test::TestClient;
use poem::{Body, Endpoint, EndpointExt, Request, Response, Route, Server};

use crate::compression::CompressionEndpoint;
use crate::context::{
    Context, ErrorHandler, ErrorStateSlot, FnErrorHandler, FnHandler, FnMiddleware, Handler,
    IntoRouteResult, Middleware, Next, RequestEnvelope,
};
use crate::fingerprint::AssetManifest;
use crate::fs_routes::{FsRouter, FsRouterEndpoint, MatchedParams};
use crate::info::ConnectionInfo;
use crate::layout::{LayoutChain, RsxLayoutChain};
use crate::request_path::normalize_uri;
use crate::route_name::RouteName;
use crate::security::{CspNonce, CsrfToken, LazyCspNonce, answer_cors_error};
use crate::ssr::{ClientBootConfig, PreparedClientBoot};

pub(crate) struct RequestHeadSnap {
    method: Method,
    uri: Uri,
    version: Version,
    headers: HeaderMap,
}

impl RequestHeadSnap {
    pub(crate) fn capture(req: &Request) -> Self {
        Self {
            method: req.method().clone(),
            uri: req.uri().clone(),
            version: req.version(),
            headers: req.headers().clone(),
        }
    }

    pub(crate) fn into_request(self) -> Request {
        let mut req = Request::builder()
            .method(self.method)
            .uri(self.uri)
            .version(self.version)
            .finish();
        *req.headers_mut() = self.headers;
        req
    }
}

pub(crate) struct RenderExtensionsSnap {
    assets: Option<AssetManifest>,
    shared_boot: Option<Arc<PreparedClientBoot>>,
    boot: Option<ClientBootConfig>,
    csp_nonce: Option<CspNonce>,
    lazy_csp_nonce: Option<LazyCspNonce>,
    csrf_token: Option<CsrfToken>,
    matched_params: Option<MatchedParams>,
    trace: Option<crate::otel::TraceContext>,
}

impl RenderExtensionsSnap {
    pub(crate) fn capture(req: &Request) -> Self {
        let ext = req.extensions();
        Self {
            assets: ext.get::<AssetManifest>().cloned(),
            shared_boot: ext.get::<Arc<PreparedClientBoot>>().cloned(),
            boot: ext.get::<ClientBootConfig>().cloned(),
            csp_nonce: ext.get::<CspNonce>().cloned(),
            lazy_csp_nonce: ext.get::<LazyCspNonce>().cloned(),
            csrf_token: ext.get::<CsrfToken>().cloned(),
            matched_params: ext.get::<MatchedParams>().cloned(),
            trace: ext.get::<crate::otel::TraceContext>().cloned(),
        }
    }

    pub(crate) fn apply_to(self, dst: &mut Request) {
        let ext = dst.extensions_mut();
        if let Some(m) = self.assets {
            ext.insert(m);
        }
        if let Some(b) = self.shared_boot {
            ext.insert(b);
        }
        if let Some(b) = self.boot {
            ext.insert(b);
        }
        if let Some(n) = self.csp_nonce {
            ext.insert(n);
        }
        if let Some(n) = self.lazy_csp_nonce {
            ext.insert(n);
        }
        if let Some(t) = self.csrf_token {
            ext.insert(t);
        }
        if let Some(p) = self.matched_params {
            ext.insert(p);
        }
        if let Some(tr) = self.trace {
            ext.insert(tr);
        }
    }
}

/// Asks an endpoint tree whether one of its routes matches a path. Middleware,
/// handlers and not-found hooks do not run.
#[derive(Clone, Copy)]
pub(crate) struct RouteProbe;

impl RouteProbe {
    async fn matches(endpoint: &BoxEndpoint<'static>, uri: Uri) -> bool {
        let probe = Request::builder().uri(uri).extension(RouteProbe).finish();
        endpoint.call(probe).await.is_ok()
    }
}

struct MethodMap<S> {
    methods: HashMap<Method, Arc<dyn Handler<S>>>,
    all: Option<Arc<dyn Handler<S>>>,
}

impl<S> Default for MethodMap<S> {
    fn default() -> Self {
        Self {
            methods: HashMap::new(),
            all: None,
        }
    }
}

impl<S> MethodMap<S> {
    fn allow_header(&self) -> String {
        const ORDER: [Method; 6] = [
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ];

        let mut allowed: Vec<&str> = Vec::new();
        for method in &ORDER {
            if self.methods.contains_key(method)
                || (*method == Method::HEAD && self.methods.contains_key(&Method::GET))
            {
                allowed.push(method.as_str());
            }
        }
        for method in self.methods.keys() {
            if !ORDER.contains(method) {
                allowed.push(method.as_str());
            }
        }
        allowed.join(", ")
    }
}

struct PathEndpoint<S> {
    map: Arc<MethodMap<S>>,
    initial_state: S,
    trust_proxy: bool,
    layouts: LayoutChain,
    rsx_layouts: RsxLayoutChain<S>,
}

impl<S: Clone + Send + Sync + 'static> Endpoint for PathEndpoint<S> {
    type Output = Response;

    // [spec:frosh:req:app.method-routing]
    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        if req.extensions().get::<RouteProbe>().is_some() {
            return Ok(Response::default());
        }
        RouteName::record(&req, "");
        let (state, info, layouts, rsx_layouts) =
            if let Some(env) = req.extensions_mut().remove::<RequestEnvelope<S>>() {
                (env.state, env.info, env.layouts, env.rsx_layouts)
            } else {
                let info = ConnectionInfo::from_request(&req, self.trust_proxy);
                (
                    self.initial_state.clone(),
                    info,
                    self.layouts.clone(),
                    self.rsx_layouts.clone(),
                )
            };

        let method = req.method().clone();
        if let Some(handler) = self.map.methods.get(&method) {
            let ctx = Context::new_with_rsx(req, state, info, layouts, rsx_layouts);
            return handler.call(ctx).await;
        }

        if method == Method::HEAD
            && let Some(get_handler) = self.map.methods.get(&Method::GET)
        {
            let ctx = Context::new_with_rsx(req, state, info, layouts, rsx_layouts);
            let mut resp = get_handler.call(ctx).await?;
            resp.set_body(Body::empty());
            return Ok(resp);
        }

        if let Some(all_handler) = &self.map.all {
            let ctx = Context::new_with_rsx(req, state, info, layouts, rsx_layouts);
            return all_handler.call(ctx).await;
        }

        Ok(Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, self.map.allow_header())
            .finish())
    }
}

struct AppEndpoint<S> {
    middlewares: Arc<[Arc<dyn Middleware<S>>]>,
    terminal: Arc<BoxEndpoint<'static>>,
    initial_state: S,
    trust_proxy: bool,
    layouts: LayoutChain,
    rsx_layouts: RsxLayoutChain<S>,
    assets: AssetManifest,
    client_boot: Option<Arc<PreparedClientBoot>>,
    on_error: Option<Arc<dyn ErrorHandler<S>>>,
    not_found: Option<Arc<dyn Handler<S>>>,
}

struct PrimaryMatcher {
    static_paths: HashSet<String>,
    mount_prefixes: Vec<String>,
    has_dynamic_routes: bool,
}

impl PrimaryMatcher {
    fn could_match(&self, path: &str) -> bool {
        self.has_dynamic_routes
            || self.static_paths.contains(path)
            || self.mount_prefixes.iter().any(|prefix| {
                prefix == "/"
                    || path == prefix
                    || path
                        .strip_prefix(prefix.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            })
    }
}

struct MultiFsRouterEndpoint<S> {
    routers: Vec<FsRouterEndpoint<S>>,
}

impl<S: Clone + Send + Sync + 'static> Endpoint for MultiFsRouterEndpoint<S> {
    type Output = Response;

    async fn call(&self, req: Request) -> poem::Result<Self::Output> {
        let path = req.uri().path();
        for router in &self.routers {
            if router.matches_path(path) {
                return router.call(req).await;
            }
        }
        Err(poem::error::NotFoundError.into())
    }
}

struct FallbackEndpoint<S> {
    primary: BoxEndpoint<'static>,
    primary_matcher: PrimaryMatcher,
    fs_routers: Vec<FsRouterEndpoint<S>>,
}

impl<S: Clone + Send + Sync + 'static> Endpoint for FallbackEndpoint<S> {
    type Output = Response;

    // [spec:frosh:req:runtime-net.upgrade-routing]
    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        let path = req.uri().path();
        let matching_fs = self.fs_routers.iter().position(|r| r.matches_path(path));
        if !self.primary_matcher.could_match(path) {
            return match matching_fs {
                Some(idx) => self.fs_routers[idx].call(req).await,
                None => Err(poem::error::NotFoundError.into()),
            };
        }
        let Some(fs_idx) = matching_fs else {
            return self.primary.call(req).await;
        };

        // A connection upgrade cannot be cloned, so the retry below would lose
        // it: the owning side has to be known before either one is called.
        if req.headers().contains_key(header::UPGRADE) {
            return if RouteProbe::matches(&self.primary, req.uri().clone()).await {
                self.primary.call(req).await
            } else {
                self.fs_routers[fs_idx].call(req).await
            };
        }

        let head = RequestHeadSnap::capture(&req);
        let body_bytes = req.take_body().into_bytes().await?;
        let extensions = req.extensions().clone();

        let mut primary_req = Request::builder()
            .method(req.method().clone())
            .uri(req.uri().clone())
            .version(req.version())
            .finish();
        *primary_req.headers_mut() = req.headers().clone();
        primary_req.set_body(body_bytes.clone());
        *primary_req.extensions_mut() = extensions.clone();

        match self.primary.call(primary_req).await {
            Ok(resp) => Ok(resp),
            Err(err) if err.is::<poem::error::NotFoundError>() => {
                let mut fb_req = head.into_request();
                fb_req.set_body(body_bytes);
                *fb_req.extensions_mut() = extensions;
                self.fs_routers[fs_idx].call(fb_req).await
            }
            Err(err) => Err(err),
        }
    }
}

impl<S: Clone + Send + Sync + 'static> AppEndpoint<S> {
    fn build_error_request(&self, snap: RequestHeadSnap) -> Request {
        let mut req = snap.into_request();
        if !self.assets.is_empty() {
            req.extensions_mut().insert(self.assets.clone());
        }
        if let Some(ref boot) = self.client_boot {
            req.extensions_mut().insert(Arc::clone(boot));
        }
        req
    }
}

impl<S: Clone + Send + Sync + 'static> Endpoint for AppEndpoint<S> {
    type Output = Response;

    // [spec:frosh:req:app.error-and-not-found]
    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        if req.extensions().get::<RouteProbe>().is_some() {
            return self.terminal.call(req).await;
        }
        normalize_uri(req.uri_mut());
        if !self.assets.is_empty() {
            req.extensions_mut().insert(self.assets.clone());
        }
        if let Some(ref boot) = self.client_boot {
            req.extensions_mut().insert(Arc::clone(boot));
        }
        let info = ConnectionInfo::from_request(&req, self.trust_proxy);
        let fallback_snap = if self.on_error.is_some() || self.not_found.is_some() {
            let slot = ErrorStateSlot(Arc::new(std::sync::Mutex::new(None)));
            req.extensions_mut().insert(slot.clone());
            Some((slot, RequestHeadSnap::capture(&req), info.clone()))
        } else {
            None
        };

        let next = Next::new(Arc::clone(&self.middlewares), Arc::clone(&self.terminal));
        match next
            .run(
                req,
                self.initial_state.clone(),
                info,
                self.layouts.clone(),
                self.rsx_layouts.clone(),
            )
            .await
        {
            Ok(resp) => Ok(resp),
            Err(err) => {
                let Some((state_slot, snap, fallback_info)) = fallback_snap else {
                    return Err(err);
                };
                let latest_state = state_slot
                    .latest()
                    .unwrap_or_else(|| self.initial_state.clone());
                if err.is::<poem::error::NotFoundError>()
                    && let Some(nf) = &self.not_found
                {
                    let nf_req = self.build_error_request(snap);
                    let ctx = Context::new_with_rsx(
                        nf_req,
                        latest_state.clone(),
                        fallback_info.clone(),
                        self.layouts.clone(),
                        self.rsx_layouts.clone(),
                    );
                    match nf.call(ctx).await {
                        Ok(resp) => return Ok(resp),
                        Err(nf_err) => {
                            if let Some(eh) = &self.on_error {
                                let err_req = Request::builder().finish();
                                let ctx = Context::new_with_rsx(
                                    err_req,
                                    latest_state,
                                    fallback_info,
                                    self.layouts.clone(),
                                    self.rsx_layouts.clone(),
                                );
                                return eh.call(ctx, nf_err).await;
                            }
                            return Err(nf_err);
                        }
                    }
                }

                if let Some(eh) = &self.on_error {
                    let err_req = self.build_error_request(snap);
                    let ctx = Context::new_with_rsx(
                        err_req,
                        latest_state,
                        fallback_info,
                        self.layouts.clone(),
                        self.rsx_layouts.clone(),
                    );
                    eh.call(ctx, err).await
                } else {
                    Err(err)
                }
            }
        }
    }
}

pub(crate) fn normalize_prefix(prefix: &str) -> String {
    let trimmed = prefix.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return String::new();
    }
    let stripped = trimmed.trim_end_matches('/');
    if stripped.starts_with('/') {
        stripped.to_owned()
    } else {
        format!("/{stripped}")
    }
}

// [spec:frosh:def:app.builder]
pub struct App<S = ()> {
    state: S,
    base_path: String,
    trust_proxy: bool,
    routes: Vec<(String, MethodMap<S>)>,
    route_index: HashMap<String, usize>,
    mounts: Vec<(String, BoxEndpoint<'static>)>,
    fs_routers: Vec<FsRouter<S>>,
    middlewares: Vec<Arc<dyn Middleware<S>>>,
    layouts: LayoutChain,
    rsx_layouts: RsxLayoutChain<S>,
    assets: AssetManifest,
    client_boot: Option<crate::ssr::ClientBootConfig>,
    on_error: Option<Arc<dyn ErrorHandler<S>>>,
    not_found: Option<Arc<dyn Handler<S>>>,
    compression: bool,
}

impl<S: Default + Clone + Send + Sync + 'static> Default for App<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S: Default + Clone + Send + Sync + 'static> App<S> {
    pub fn new() -> Self {
        Self::with_state(S::default())
    }
}

impl<S: Clone + Send + Sync + 'static> App<S> {
    pub fn with_state(state: S) -> Self {
        Self {
            state,
            base_path: String::new(),
            trust_proxy: false,
            routes: Vec::new(),
            route_index: HashMap::new(),
            mounts: Vec::new(),
            fs_routers: Vec::new(),
            middlewares: Vec::new(),
            layouts: LayoutChain::default(),
            rsx_layouts: RsxLayoutChain::default(),
            assets: AssetManifest::default(),
            client_boot: None,
            on_error: None,
            not_found: None,
            compression: true,
        }
    }

    // [spec:frosh:req:app.base-path]
    pub fn asset_manifest(mut self, manifest: AssetManifest) -> Self {
        self.assets = manifest;
        self
    }

    // [spec:frosh:req:islands.client-boot]
    pub fn client_boot(mut self, config: crate::ssr::ClientBootConfig) -> Self {
        self.client_boot = Some(config);
        self
    }

    pub fn base_path(mut self, prefix: &str) -> Self {
        self.base_path = normalize_prefix(prefix);
        self
    }

    // [spec:frosh:req:app.trust-proxy+1]
    pub fn trust_proxy(mut self, trust: bool) -> Self {
        self.trust_proxy = trust;
        self
    }

    // [spec:frosh:req:app.response-compression]
    pub fn compression(mut self, enabled: bool) -> Self {
        self.compression = enabled;
        self
    }

    // [spec:frosh:sem:app.layout-hooks]
    pub fn app_wrapper(
        mut self,
        wrapper: impl Fn(String) -> String + Send + Sync + 'static,
    ) -> Self {
        self.layouts.set_app_wrapper(wrapper);
        self
    }

    pub fn layout(mut self, layout: impl Fn(String) -> String + Send + Sync + 'static) -> Self {
        self.layouts.push_layout(layout);
        self
    }

    // [spec:frosh:req:ssr.context-layouts]
    pub fn rsx_app_wrapper(
        mut self,
        wrapper: impl Fn(&Context<S>, dioxus::prelude::Element) -> dioxus::prelude::Element
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.rsx_layouts.set_app_wrapper(wrapper);
        self
    }

    pub fn rsx_layout(
        mut self,
        layout: impl Fn(&Context<S>, dioxus::prelude::Element) -> dioxus::prelude::Element
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.rsx_layouts.push_layout(layout);
        self
    }

    // [spec:frosh:req:app.error-and-not-found]
    pub fn on_error<F, Fut, R, M>(mut self, handler: F) -> Self
    where
        F: Fn(Context<S>, poem::Error) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.on_error = Some(Arc::new(FnErrorHandler::new(handler)));
        self
    }

    pub fn not_found<F, Fut, R, M>(mut self, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.not_found = Some(Arc::new(FnHandler::new(handler)));
        self
    }

    // [spec:frosh:req:app.mount-app]
    pub fn mount_app<SubS>(mut self, prefix: &str, sub_app: App<SubS>) -> Self
    where
        SubS: Clone + Send + Sync + 'static,
    {
        let norm = normalize_prefix(prefix);
        let mount_path = if norm.is_empty() {
            "/".to_owned()
        } else {
            norm
        };
        self.mounts
            .push((mount_path, sub_app.into_uncompressed_endpoint()));
        self
    }

    fn method_map_mut(&mut self, path: &str) -> &mut MethodMap<S> {
        if let Some(&idx) = self.route_index.get(path) {
            &mut self.routes[idx].1
        } else {
            let idx = self.routes.len();
            self.route_index.insert(path.to_owned(), idx);
            self.routes.push((path.to_owned(), MethodMap::default()));
            &mut self.routes[idx].1
        }
    }

    fn register_method<F, Fut, R, M>(mut self, method: Method, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.method_map_mut(path)
            .methods
            .insert(method, Arc::new(FnHandler::new(handler)));
        self
    }

    // [spec:frosh:req:app.method-routing]
    pub fn get<F, Fut, R, M>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.register_method(Method::GET, path, handler)
    }

    // [spec:frosh:req:ssr.async-pages]
    pub fn page<F, Fut>(self, path: &str, page_fn: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = dioxus::prelude::Element> + Send + 'static,
    {
        let page_fn = Arc::new(page_fn);
        self.get(path, move |ctx: Context<S>| {
            let page_fn = Arc::clone(&page_fn);
            async move {
                let render_ctx = ctx.clone_for_render();
                let el = page_fn(ctx).await;
                render_ctx.render(el)
            }
        })
    }

    pub fn post<F, Fut, R, M>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.register_method(Method::POST, path, handler)
    }

    pub fn put<F, Fut, R, M>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.register_method(Method::PUT, path, handler)
    }

    pub fn patch<F, Fut, R, M>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.register_method(Method::PATCH, path, handler)
    }

    pub fn delete<F, Fut, R, M>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.register_method(Method::DELETE, path, handler)
    }

    pub fn head<F, Fut, R, M>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.register_method(Method::HEAD, path, handler)
    }

    pub fn all<F, Fut, R, M>(mut self, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.method_map_mut(path).all = Some(Arc::new(FnHandler::new(handler)));
        self
    }

    // [spec:frosh:req:app.middleware-chain]
    pub fn use_middleware<F, Fut, R, M>(mut self, middleware: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.middlewares
            .push(Arc::new(FnMiddleware::new(middleware)));
        self
    }

    pub fn with(mut self, middleware: impl Middleware<S>) -> Self {
        self.middlewares.push(Arc::new(middleware));
        self
    }

    pub fn fs_routes(mut self, router: FsRouter<S>) -> Self {
        self.fs_routers.push(router);
        self
    }

    // [spec:frosh:req:app.response-compression]
    pub fn into_endpoint(self) -> BoxEndpoint<'static> {
        let compression = self.compression;
        let endpoint = self
            .into_uncompressed_endpoint()
            .around(|app, req| async move { app.call(req).await.or_else(answer_cors_error) })
            .boxed();
        if compression {
            CompressionEndpoint { inner: endpoint }.boxed()
        } else {
            endpoint
        }
    }

    // A mounted sub-app is never compressed on its own: the outer app's
    // middlewares may still read or rewrite its response bodies.
    fn into_uncompressed_endpoint(self) -> BoxEndpoint<'static> {
        let has_primary = !self.routes.is_empty() || !self.mounts.is_empty();
        let mut static_paths = HashSet::new();
        let mut has_dynamic_routes = false;
        let mut mount_prefixes = Vec::with_capacity(self.mounts.len());

        let mut inner = Route::new();
        for (path, map) in self.routes {
            if path.contains(':') || path.contains('*') {
                has_dynamic_routes = true;
            } else {
                static_paths.insert(path.clone());
            }
            let ep = PathEndpoint {
                map: Arc::new(map),
                initial_state: self.state.clone(),
                trust_proxy: self.trust_proxy,
                layouts: self.layouts.clone(),
                rsx_layouts: self.rsx_layouts.clone(),
            };
            inner = inner.at(path, ep);
        }
        for (prefix, sub_ep) in self.mounts {
            mount_prefixes.push(prefix.clone());
            inner = inner.nest(prefix, sub_ep);
        }

        let fs_endpoints: Vec<FsRouterEndpoint<S>> = self
            .fs_routers
            .into_iter()
            .map(|fs_router| {
                fs_router.into_router_endpoint(
                    self.state.clone(),
                    self.trust_proxy,
                    self.layouts.clone(),
                    self.rsx_layouts.clone(),
                )
            })
            .collect();

        let terminal = if fs_endpoints.is_empty() {
            inner.boxed()
        } else if !has_primary {
            match <[FsRouterEndpoint<S>; 1]>::try_from(fs_endpoints) {
                Ok([single]) => single.boxed(),
                Err(routers) => MultiFsRouterEndpoint { routers }.boxed(),
            }
        } else {
            FallbackEndpoint {
                primary: inner.boxed(),
                primary_matcher: PrimaryMatcher {
                    static_paths,
                    mount_prefixes,
                    has_dynamic_routes,
                },
                fs_routers: fs_endpoints,
            }
            .boxed()
        };

        let terminal = if self.base_path.is_empty() {
            terminal
        } else {
            Route::new().nest(self.base_path, terminal).boxed()
        };

        let client_boot = self
            .client_boot
            .or_else(|| ClientBootConfig::from_manifest(&self.assets))
            .map(PreparedClientBoot::new)
            .map(Arc::new);

        AppEndpoint {
            middlewares: Arc::from(self.middlewares),
            terminal: Arc::new(terminal),
            initial_state: self.state,
            trust_proxy: self.trust_proxy,
            layouts: self.layouts,
            rsx_layouts: self.rsx_layouts,
            assets: self.assets,
            client_boot,
            on_error: self.on_error,
            not_found: self.not_found,
        }
        .boxed()
    }

    /// Sends requests to this app in process, without a port. Needs the
    /// `test-client` feature, which belongs in your dev-dependencies.
    // [spec:frosh:req:app.test-client]
    #[cfg(any(test, feature = "test-client"))]
    pub fn test_client(self) -> TestClient<BoxEndpoint<'static>> {
        TestClient::new(self.into_endpoint())
    }

    pub async fn listen(self, addr: &str) -> std::io::Result<()> {
        Server::new(TcpListener::bind(addr))
            .run(self.into_endpoint())
            .await
    }
}

#[cfg(test)]
mod tests {
    use poem::http::StatusCode;

    use crate::{App, FsRoute, FsRouter};

    // [spec:frosh:req:app.test-client/test]
    #[tokio::test]
    async fn test_client_needs_its_own_feature() -> Result<(), String> {
        struct Report {
            body: String,
            workspace_poem: String,
            server_feature: String,
            umbrella_feature: String,
            defaults: [String; 2],
        }

        fn setting(manifest: &str, name: &str) -> String {
            let value = manifest
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(" = "));
            value.unwrap_or_default().to_owned()
        }

        async fn produce() -> Report {
            let workspace = include_str!("../../../Cargo.toml");
            let server = include_str!("../Cargo.toml");
            let umbrella = include_str!("../../frosh/Cargo.toml");
            let client = App::<()>::new()
                .get("/hello", |_ctx| async { "in process" })
                .test_client();
            let response = client.get("/hello").send().await;
            Report {
                body: response.0.into_body().into_string().await.unwrap(),
                workspace_poem: setting(workspace, "poem"),
                server_feature: setting(server, "test-client"),
                umbrella_feature: setting(umbrella, "test-client"),
                defaults: [server, umbrella].map(|manifest| setting(manifest, "default")),
            }
        }

        fn assert_report(
            Report {
                body,
                workspace_poem,
                server_feature,
                umbrella_feature,
                defaults,
            }: Report,
        ) -> Result<(), String> {
            if body != "in process" {
                return Err(format!("unexpected response body {body:?}"));
            }
            if workspace_poem.is_empty() || workspace_poem.contains(r#""test""#) {
                return Err(format!("every build gets poem's tests: {workspace_poem}"));
            }
            for (feature, expected) in [
                (server_feature, r#"["poem/test"]"#),
                (umbrella_feature, r#"["frosh-server/test-client"]"#),
            ] {
                if feature != expected {
                    return Err(format!("expected {expected}, got {feature:?}"));
                }
            }
            for default in defaults {
                if default.is_empty() || default.contains("test-client") {
                    return Err(format!("the feature must be off by default: {default:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[test]
    fn single_fs_router_builds_without_expect() -> Result<(), String> {
        struct Report {
            status: u16,
            body: String,
        }

        fn produce() -> Report {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let router = FsRouter::<()>::default()
                    .route(FsRoute::new("/hello").get(|_ctx| async { "fs-ok" }));
                let client = App::<()>::new().fs_routes(router).test_client();
                let res = client.get("/hello").send().await;
                let status = res.0.status().as_u16();
                let body = res.0.into_body().into_string().await.unwrap_or_default();
                Report { status, body }
            })
        }

        fn assert_report(Report { status, body }: Report) -> Result<(), String> {
            if status != StatusCode::OK.as_u16() {
                return Err(format!("expected 200 status, got {status}"));
            }
            if body != "fs-ok" {
                return Err(format!("expected fs-ok body, got {body}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
