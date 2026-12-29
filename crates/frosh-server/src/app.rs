use std::future::Future;
use std::sync::Arc;

use poem::endpoint::BoxEndpoint;
use poem::http::{HeaderMap, Method, Uri, Version};
use poem::listener::TcpListener;
#[cfg(any(test, feature = "test-client"))]
use poem::test::TestClient;
use poem::{Endpoint, EndpointExt, IntoResponse, Request, Response, Server};

use crate::base_path::BasePath;
use crate::chain::{ErrorStateSlot, Next};
use crate::compression::CompressionEndpoint;
use crate::context::{
    Context, ErrorHandler, FnErrorHandler, FnHandler, FnMiddleware, Handler, IntoRouteResult,
    Middleware,
};
use crate::dev::{PageVersion, with_live_reload};
use crate::dispatch::{AppRoutes, Fallthrough, MountedApp};
use crate::error::ErrorPages;
use crate::fingerprint::AssetManifest;
use crate::fs_routes::{FsRouter, MatchedParams};
use crate::info::{ConnectionInfo, ProxyTrust};
use crate::layout::{LayoutChain, RsxLayoutChain};
use crate::origin::{Origin, Site};
use crate::panics::{self, Asked};
use crate::partial_redirects::AskedFor;
use crate::registered::RouteTable;
use crate::request_path::{RequestedUri, below, normalize_uri};
use crate::robots::Robots;
use crate::route_pattern::RoutePattern;
use crate::security::{CspNonce, CsrfToken, IpNet, LazyCspNonce, answer_cors_error};
use crate::sitemap::{Pages, Sitemap, SitemapFile};
use crate::ssr::{ClientBootConfig, PreparedClientBoot};

#[derive(Clone)]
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

#[derive(Clone)]
pub(crate) struct RenderExtensionsSnap {
    assets: Option<AssetManifest>,
    shared_boot: Option<Arc<PreparedClientBoot>>,
    boot: Option<ClientBootConfig>,
    csp_nonce: Option<CspNonce>,
    lazy_csp_nonce: Option<LazyCspNonce>,
    csrf_token: Option<CsrfToken>,
    matched_params: Option<MatchedParams>,
    requested_uri: Option<RequestedUri>,
    trace: Option<crate::otel::TraceContext>,
    site: Option<Site>,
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
            requested_uri: ext.get::<RequestedUri>().cloned(),
            trace: ext.get::<crate::otel::TraceContext>().cloned(),
            site: ext.get::<Site>().cloned(),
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
        if let Some(uri) = self.requested_uri {
            ext.insert(uri);
        }
        if let Some(tr) = self.trace {
            ext.insert(tr);
        }
        if let Some(site) = self.site {
            ext.insert(site);
        }
    }
}

/// The connection an outer app resolved, for the apps mounted under it.
#[derive(Clone)]
struct OuterConnection(ConnectionInfo);

struct AppEndpoint<S> {
    base_path: BasePath,
    middlewares: Arc<[Arc<dyn Middleware<S>>]>,
    terminal: Arc<BoxEndpoint<'static>>,
    initial_state: Arc<S>,
    site: Site,
    proxies: ProxyTrust,
    layouts: LayoutChain,
    rsx_layouts: RsxLayoutChain<S>,
    /// `None` for a mounted app without files, which uses the outer app's.
    assets: Option<AssetManifest>,
    client_boot: Option<Arc<PreparedClientBoot>>,
    error_pages: Option<Arc<ErrorPages<S>>>,
    answers_unmatched: bool,
}

impl<S: Clone + Send + Sync + 'static> Endpoint for AppEndpoint<S> {
    type Output = Response;

    // [spec:frosh:req:app.base-path+1]
    // [spec:frosh:req:app.trust-proxy+2]
    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        RequestedUri::remember(&mut req);
        normalize_uri(req.uri_mut());
        if below(req.uri().path(), self.base_path.as_str()).is_none() {
            return Err(poem::error::NotFoundError.into());
        }
        if self.answers_unmatched {
            Fallthrough::yield_to_not_found(&mut req, &self.base_path);
        }
        req.extensions_mut().insert(self.base_path.clone());
        self.site.enter(&mut req);
        if let Some(ref assets) = self.assets {
            req.extensions_mut().insert(assets.current());
        }
        if let Some(ref boot) = self.client_boot {
            req.extensions_mut().insert(Arc::clone(boot));
        }
        let info = match req.extensions().get::<OuterConnection>() {
            Some(OuterConnection(outer)) if matches!(self.proxies, ProxyTrust::Nobody) => {
                outer.clone()
            }
            _ => ConnectionInfo::from_request(&req, self.proxies.clone()),
        };
        req.extensions_mut().insert(OuterConnection(info.clone()));
        // A mounted app may share the outer app's state type, but not its state.
        req.extensions_mut().remove::<ErrorStateSlot<S>>();

        Next::new(
            Arc::clone(&self.middlewares),
            Arc::clone(&self.terminal),
            self.error_pages.clone(),
        )
        .run(
            req,
            S::clone(&self.initial_state),
            info,
            self.layouts.clone(),
            self.rsx_layouts.clone(),
        )
        .await
    }
}

// [spec:frosh:def:app.builder]
pub struct App<S = ()> {
    state: Arc<S>,
    base_path: BasePath,
    origin: Option<Origin>,
    proxies: ProxyTrust,
    routes: RouteTable<S>,
    mounts: Vec<MountedApp>,
    fs_router: FsRouter<S>,
    middlewares: Vec<Arc<dyn Middleware<S>>>,
    layouts: LayoutChain,
    rsx_layouts: RsxLayoutChain<S>,
    assets: AssetManifest,
    client_boot: Option<crate::ssr::ClientBootConfig>,
    on_error: Option<Arc<dyn ErrorHandler<S>>>,
    not_found: Option<Arc<dyn Handler<S>>>,
    robots: Option<Robots>,
    sitemap: Option<Sitemap>,
    /// Those registered with `App::page` that have no parameters.
    page_paths: Vec<String>,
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
            state: Arc::new(state),
            base_path: BasePath::default(),
            origin: None,
            proxies: ProxyTrust::Nobody,
            routes: RouteTable::default(),
            mounts: Vec::new(),
            fs_router: FsRouter::default(),
            middlewares: Vec::new(),
            layouts: LayoutChain::default(),
            rsx_layouts: RsxLayoutChain::default(),
            assets: AssetManifest::default(),
            client_boot: None,
            on_error: None,
            not_found: None,
            robots: None,
            sitemap: None,
            page_paths: Vec::new(),
            compression: true,
        }
    }

    pub fn asset_manifest(mut self, manifest: AssetManifest) -> Self {
        self.assets = manifest;
        self
    }

    // [spec:frosh:req:islands.client-boot]
    pub fn client_boot(mut self, config: crate::ssr::ClientBootConfig) -> Self {
        self.client_boot = Some(config);
        self
    }

    /// Serves the app below `prefix` only. Any other path is a 404 that no
    /// middleware sees.
    // [spec:frosh:req:app.base-path+1]
    pub fn base_path(mut self, prefix: &str) -> Self {
        self.base_path = BasePath::new(prefix);
        self
    }

    /// Fixes the address that [`Context::origin`] and [`Context::absolute_url`] give,
    /// such as `https://example.com`, so that it does not depend on the host that a
    /// request names. An app mounted in another uses the outer app's.
    ///
    /// # Panics
    ///
    /// If `origin` is not an `http` or `https` scheme and a host, with or without a
    /// port.
    // [spec:frosh:req:app.origin]
    #[track_caller]
    pub fn origin(mut self, origin: &str) -> Self {
        let Some(parsed) = Origin::parse(origin) else {
            panic!("origin: {origin:?} is not a scheme and a host, such as `https://example.com`");
        };
        self.origin = Some(parsed);
        self
    }

    /// Believes the `Forwarded` and `X-Forwarded-*` headers of every request.
    /// Prefer [`trust_proxies`](Self::trust_proxies) where you know your
    /// proxies' addresses.
    // [spec:frosh:req:app.trust-proxy+2]
    pub fn trust_proxy(mut self, trust: bool) -> Self {
        self.proxies = ProxyTrust::from(trust);
        self
    }

    /// Believes the `Forwarded` and `X-Forwarded-*` headers of requests that
    /// come from one of these networks, and of no others. Takes the place of an
    /// earlier [`trust_proxy`](Self::trust_proxy) or `trust_proxies`.
    // [spec:frosh:req:app.trusted-proxies]
    pub fn trust_proxies(mut self, proxies: impl IntoIterator<Item = IpNet>) -> Self {
        self.proxies = ProxyTrust::Named(proxies.into_iter().collect());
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

    // [spec:frosh:req:app.error-and-not-found+1]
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

    /// Answers `/robots.txt`. A file of that name in `static/` comes before it.
    ///
    /// Crawlers only look for it at the root of a site, so building the app
    /// panics if it has a base path or is mounted in another.
    // [spec:frosh:req:app.robots]
    pub fn robots(mut self, robots: Robots) -> Self {
        self.robots = Some(robots);
        self
    }

    /// Answers `/sitemap.xml` with the pages of the app and of those mounted in it. A
    /// file of that name in `static/` comes before it.
    ///
    /// A page whose path has parameters is listed if its route file exports
    /// `pub async fn sitemap(ctx: Context<S>) -> Vec<String>`, which returns the paths.
    /// Building an app panics if it is mounted in another and has a sitemap itself.
    // [spec:frosh:req:app.sitemap]
    pub fn sitemap(mut self, sitemap: Sitemap) -> Self {
        self.sitemap = Some(sitemap);
        self
    }

    fn pages(&self) -> Pages<S> {
        let mut pages = Pages {
            fixed: self.page_paths.clone(),
            exported: Vec::new(),
            mounted: self.mounts.iter().map(|app| app.pages.clone()).collect(),
        };
        self.fs_router.list_in(&mut pages);
        pages
    }

    // [spec:frosh:req:app.mount-app]
    pub fn mount_app<SubS>(mut self, prefix: &str, sub_app: App<SubS>) -> Self
    where
        SubS: Clone + Send + Sync + 'static,
    {
        let prefix = BasePath::new(prefix);
        let scope = format!("{}{}", prefix.as_str(), sub_app.base_path.as_str());
        self.mounts.push(MountedApp {
            prefix,
            base_path: sub_app.base_path.clone(),
            pages: sub_app
                .pages()
                .mounted_at(scope, Arc::clone(&sub_app.state)),
            build: Box::new(|outermost| sub_app.into_uncompressed_endpoint(Some(outermost))),
        });
        self
    }

    fn register_method<F, Fut, R, M>(mut self, method: Method, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.routes
            .methods_mut(path)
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
    pub fn page<F, Fut>(mut self, path: &str, page_fn: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = dioxus::prelude::Element> + Send + 'static,
    {
        let page_fn = Arc::new(page_fn);
        let pattern = RoutePattern::parse(path).ok();
        let fixed_path = pattern.as_ref().and_then(RoutePattern::fixed_path);
        self.page_paths.extend(fixed_path.map(ToOwned::to_owned));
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
        self.routes.methods_mut(path).all = Some(Arc::new(FnHandler::new(handler)));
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

    /// Adds a router's file routes to the app's. The routes of all its routers are
    /// ranked together; of two with the same pattern, the first added wins.
    // [spec:frosh:sem:routing.specificity]
    pub fn fs_routes(mut self, router: FsRouter<S>) -> Self {
        self.fs_router = self.fs_router.merge(router);
        self
    }

    // [spec:frosh:req:app.response-compression]
    pub fn into_endpoint(self) -> BoxEndpoint<'static> {
        let compression = self.compression;
        let endpoint = self
            .into_uncompressed_endpoint(None)
            .around(|app, req| async move {
                let asked = AskedFor::by(&req);
                let outcome = panics::answer(Asked::by(&req), app.call(req)).await;
                let response = outcome.or_else(answer_cors_error)?;
                Ok(asked.answer_with(response))
            })
            .boxed();
        let endpoint = with_live_reload(endpoint, PageVersion::from_env());
        if compression {
            CompressionEndpoint { inner: endpoint }.boxed()
        } else {
            endpoint
        }
    }

    // [spec:frosh:req:app.robots]
    // [spec:frosh:req:app.sitemap]
    fn add_crawler_files(&mut self, is_mounted: bool) {
        let robots = self.robots.take();
        let sitemap = self.sitemap.take();
        assert!(
            sitemap.is_none() || !is_mounted,
            "sitemap: the `/sitemap.xml` of the outer app lists the pages of a mounted app. Set it \
             there"
        );
        let admission = robots.as_ref().map(Robots::admission);
        let has_sitemap = sitemap.is_some();
        if let Some(sitemap) = sitemap {
            let file = Arc::new(SitemapFile {
                sitemap,
                pages: self.pages(),
                base_path: self.base_path.as_str().to_owned(),
                admission: admission.unwrap_or_default(),
            });
            self.routes.add_file("/sitemap.xml", move |ctx| {
                let file = Arc::clone(&file);
                async move { file.answer(ctx).await }
            });
        }
        if let Some(robots) = robots {
            assert!(
                !is_mounted && self.base_path.is_empty(),
                "robots: no crawler reads the `/robots.txt` of an app that is mounted or has a \
                 base path. Set it on the app at the root of the site"
            );
            self.routes.add_file("/robots.txt", move |ctx| {
                let origin = has_sitemap.then(|| ctx.origin()).flatten();
                let text = robots.text(origin.map(|origin| origin + "/sitemap.xml"));
                async move { text.with_content_type("text/plain; charset=utf-8") }
            });
        }
    }

    // A mounted sub-app is never compressed on its own: the outer app's
    // middlewares may still read or rewrite its response bodies.
    //
    // `outermost` is the base path of the app that the browser reaches, which every
    // URL starts with. A mounted app cannot know it before that app is built.
    fn into_uncompressed_endpoint(mut self, outermost: Option<&BasePath>) -> BoxEndpoint<'static> {
        let page_urls = outermost.unwrap_or(&self.base_path).clone();
        self.add_crawler_files(outermost.is_some());
        let fs_router = if self.not_found.is_some() {
            self.fs_router.without_boundaries()
        } else {
            self.fs_router
        };
        let answers_unmatched = self.not_found.is_some() || fs_router.has_boundaries();
        let error_pages = ErrorPages::new(self.not_found, self.on_error);
        let routes = AppRoutes::new(
            self.base_path.clone(),
            self.routes,
            self.mounts
                .into_iter()
                .map(|mounted| mounted.build(&page_urls))
                .collect(),
            fs_router,
            error_pages.clone(),
        );

        let has_assets = !self.assets.is_empty() || (outermost.is_none() && !page_urls.is_empty());
        let assets = self.assets.served_below(page_urls.clone());
        let client_boot = self
            .client_boot
            .map(|config| config.served_below(&page_urls))
            .or_else(|| ClientBootConfig::from_manifest(&assets))
            .map(PreparedClientBoot::new)
            .map(Arc::new);

        AppEndpoint {
            base_path: self.base_path,
            middlewares: Arc::from(self.middlewares),
            terminal: Arc::new(routes.boxed()),
            initial_state: self.state,
            site: Site {
                origin: self.origin,
                base_path: page_urls,
            },
            proxies: self.proxies,
            layouts: self.layouts,
            rsx_layouts: self.rsx_layouts,
            assets: has_assets.then_some(assets),
            client_boot,
            error_pages,
            answers_unmatched,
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
    use poem::http::{Method, StatusCode, header};

    use crate::{App, CsrfConfig, FsRoute, FsRouter, IpFilterConfig, csrf, ip_filter};

    // [spec:frosh:sem:routing.specificity/test]
    #[tokio::test]
    async fn specificity_spans_every_file_router() -> Result<(), String> {
        struct Report {
            alone: String,
            beside_a_route: String,
            behind_a_mount: String,
            same_pattern: String,
        }

        async fn produce() -> Report {
            let page = |pattern: &str, page: &'static str| {
                FsRoute::<()>::new(pattern).get(move |_ctx| async move { page })
            };
            let app = || {
                App::<()>::new()
                    .fs_routes(
                        FsRouter::default()
                            .route(page("/*rest", "catch-all"))
                            .route(page("/blog/:slug", "first slug")),
                    )
                    .fs_routes(
                        FsRouter::default()
                            .route(page("/blog/:name", "second slug"))
                            .route(page("/blog/featured", "featured")),
                    )
            };
            let get = async |app: App<()>, path: &str| {
                let response = app.test_client().get(path).send().await;
                response.0.into_body().into_string().await.unwrap()
            };
            Report {
                alone: get(app(), "/blog/featured").await,
                beside_a_route: get(app().get("/up", |_ctx| async { "up" }), "/blog/featured")
                    .await,
                behind_a_mount: get(app().mount_app("/blog", App::<()>::new()), "/blog/featured")
                    .await,
                same_pattern: get(app(), "/blog/hello").await,
            }
        }

        fn assert_report(
            Report {
                alone,
                beside_a_route,
                behind_a_mount,
                same_pattern,
            }: Report,
        ) -> Result<(), String> {
            for (label, got, expected) in [
                ("only file routes", alone, "featured"),
                ("beside a registered route", beside_a_route, "featured"),
                ("behind a mount", behind_a_mount, "featured"),
                ("the same pattern twice", same_pattern, "first slug"),
            ] {
                if got != expected {
                    return Err(format!("{label}: expected {expected:?}, got {got:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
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

    // [spec:frosh:req:app.trust-proxy+2/test]
    #[tokio::test]
    async fn mounted_apps_share_the_resolved_connection() -> Result<(), String> {
        struct Report {
            denied_client: u16,
            forged_origin: u16,
            nested: String,
            untrusted: String,
            opted_in: String,
        }

        fn show_connection(app: App<()>) -> App<()> {
            app.get("/whoami", |ctx| async move {
                let info = ctx.info();
                format!("{:?} {}", info.remote_addr.as_deref(), info.scheme)
            })
        }

        async fn visit(app: App<()>, method: Method, path: &str) -> (u16, String) {
            let response = app
                .test_client()
                .request(method, path)
                .header("x-forwarded-for", "198.51.100.5")
                .header("x-forwarded-proto", "https")
                .header(header::HOST, "app.example")
                .header(header::ORIGIN, "http://app.example")
                .send()
                .await
                .0;
            let status = response.status().as_u16();
            (status, response.into_body().into_string().await.unwrap())
        }

        async fn produce() -> Report {
            let deny = IpFilterConfig::default().deny("198.51.100.5/32".parse().unwrap());
            let filtered = show_connection(App::new().with(ip_filter(deny)));
            let guarded = App::<()>::new()
                .with(csrf(CsrfConfig::default()))
                .post("/save", |_ctx| async { "saved" });
            let nested = App::<()>::new().mount_app("/inner", show_connection(App::new()));
            let outer = |sub: App<()>| App::<()>::new().mount_app("/sub", sub);
            let behind_proxy = |sub: App<()>| outer(sub).trust_proxy(true);
            let whoami = "/sub/whoami";
            Report {
                denied_client: visit(behind_proxy(filtered), Method::GET, whoami).await.0,
                forged_origin: visit(behind_proxy(guarded), Method::POST, "/sub/save")
                    .await
                    .0,
                nested: visit(behind_proxy(nested), Method::GET, "/sub/inner/whoami")
                    .await
                    .1,
                untrusted: visit(outer(show_connection(App::new())), Method::GET, whoami)
                    .await
                    .1,
                opted_in: visit(
                    outer(show_connection(App::new().trust_proxy(true))),
                    Method::GET,
                    whoami,
                )
                .await
                .1,
            }
        }

        fn assert_report(
            Report {
                denied_client,
                forged_origin,
                nested,
                untrusted,
                opted_in,
            }: Report,
        ) -> Result<(), String> {
            for (label, status) in [
                ("denied client", denied_client),
                ("http origin on an https site", forged_origin),
            ] {
                if status != StatusCode::FORBIDDEN.as_u16() {
                    return Err(format!("{label}: expected 403, got {status}"));
                }
            }
            let forwarded = "Some(\"198.51.100.5\") https";
            for (label, got, expected) in [
                ("nested mount", nested, forwarded),
                ("untrusted headers", untrusted, "None http"),
                ("sub-app that trusts the proxy itself", opted_in, forwarded),
            ] {
                if got != expected {
                    return Err(format!("{label}: expected {expected}, got {got}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
