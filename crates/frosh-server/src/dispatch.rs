use std::sync::Arc;

use poem::endpoint::BoxEndpoint;
use poem::http::{Extensions, Uri};
use poem::{Endpoint, EndpointExt, Request, Response};

use crate::base_path::BasePath;
use crate::chain::{ErrorStateSlot, Next, RequestEnvelope};
use crate::context::RouteResult;
use crate::either_slash::EitherSlash;
use crate::error::ErrorPages;
use crate::fingerprint::AssetManifest;
use crate::fs_routes::{FsRouter, FsRouterEndpoint, RouteMatch};
use crate::origin::Site;
use crate::registered::RouteTable;
use crate::request_path::{below, enter};
use crate::route_name::MountPoint;
use crate::route_pattern::{Precedence, RoutePattern};
use crate::sitemap::MountedPages;
use crate::ssr::PreparedClientBoot;

/// An app to mount once the base path of the outermost app is known.
pub(crate) struct MountedApp {
    pub(crate) prefix: BasePath,
    /// The mounted app's own.
    pub(crate) base_path: BasePath,
    pub(crate) pages: MountedPages,
    pub(crate) build: Box<dyn FnOnce(&BasePath) -> BoxEndpoint<'static> + Send + Sync>,
}

impl MountedApp {
    /// # Panics
    ///
    /// If the prefix has parameters, which nothing could read.
    pub(crate) fn build(self, outermost: &BasePath) -> Mount {
        let scope = format!("{}{}", self.prefix.as_str(), self.base_path.as_str());
        assert!(
            !scope.contains([':', '*']),
            "`{scope}` cannot be a mount prefix: it holds a parameter"
        );
        let everything = RoutePattern::parse(&format!("{scope}/*")).expect("a prefix is text");
        Mount {
            prefix: self.prefix,
            precedence: everything.precedence(),
            scope,
            app: (self.build)(outermost),
        }
    }
}

pub(crate) struct Mount {
    /// What the app does not see of a path.
    prefix: BasePath,
    /// The prefix and the app's own base path. Without a slash at its end, so that
    /// of an app mounted at `/` is empty.
    scope: String,
    /// That of a catch-all route below the scope.
    precedence: Precedence,
    app: BoxEndpoint<'static>,
}

/// What an app has behind its middleware.
pub(crate) struct AppRoutes<S> {
    base_path: BasePath,
    registered: RouteTable<S>,
    /// The longest scope first.
    mounts: Vec<Mount>,
    file_routes: Arc<FsRouterEndpoint<S>>,
    error_pages: Option<Arc<ErrorPages<S>>>,
}

impl<S: Clone + Send + Sync + 'static> AppRoutes<S> {
    /// # Panics
    ///
    /// If a mounted app could never answer, because another is mounted at the
    /// same prefix or a registered route takes all of its paths.
    pub(crate) fn new(
        base_path: BasePath,
        registered: RouteTable<S>,
        mut mounts: Vec<Mount>,
        file_routes: FsRouter<S>,
        error_pages: Option<Arc<ErrorPages<S>>>,
    ) -> Self {
        mounts.sort_by_key(|mount| std::cmp::Reverse(mount.scope.len()));
        for (index, mount) in mounts.iter().enumerate() {
            let is_hidden = registered.holds(&mount.precedence)
                || mounts[..index]
                    .iter()
                    .any(|other| other.scope == mount.scope);
            assert!(
                !is_hidden,
                "the app mounted at `{}/` would never answer: a route or another app takes all \
                 of its paths",
                mount.scope
            );
        }
        Self {
            base_path,
            registered: registered.sorted(),
            mounts,
            file_routes: Arc::new(file_routes.into_router_endpoint()),
            error_pages,
        }
    }
}

impl<S: Clone + Send + Sync + 'static> Endpoint for AppRoutes<S> {
    type Output = Response;

    // [spec:frosh:req:app.route-ownership+1]
    // [spec:frosh:req:app.mount-fallthrough]
    // [spec:frosh:req:runtime-net.upgrade-routing+1]
    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        let outer = req.extensions().get::<Fallthrough>().cloned();
        req.extensions_mut().remove::<BasePath>();
        if below(req.uri().path(), self.base_path.as_str()).is_none() {
            return Fallthrough::answer(outer, req).await;
        }
        enter(&mut req, self.base_path.as_str());
        let either_slash = req.extensions().get::<EitherSlash>().copied();
        let path = req.uri().path();
        let mount = self
            .mounts
            .iter()
            .find(|mount| below(path, &mount.scope).is_some());
        if let Some((route, params)) = self.registered.find(path, either_slash)
            && mount.is_none_or(|mount| route.precedence < mount.precedence)
        {
            return route.call(req, params).await;
        }
        let file_route = self.file_routes.match_route(path);
        let file_route = file_route.map(|matched| (&self.file_routes, matched));
        let page = match file_route {
            None if outer.is_none() => self.file_routes.match_boundary(path),
            file_route => file_route,
        };
        if let Some(mount) = mount {
            if let Some((router, matched)) = page {
                let pages = self.error_pages.clone();
                let fallthrough = Fallthrough::new(&mut req, Arc::clone(router), matched, pages)?;
                req.extensions_mut().insert(fallthrough);
            }
            enter(&mut req, mount.prefix.as_str());
            return mount.app.call(req).await;
        }
        match page {
            Some((router, matched)) => router.serve(req, matched).await,
            None => Fallthrough::answer(outer, req).await,
        }
    }
}

fn segment_count(path: &str) -> usize {
    path.split('/').filter(|part| !part.is_empty()).count()
}

/// An outer app's file route for a path under a mount prefix. The mounted app
/// calls it from inside its own middleware, once it knows that none of its own
/// routes match.
#[derive(Clone)]
pub(crate) struct Fallthrough {
    route: Arc<BoxEndpoint<'static>>,
    path_segments: usize,
    static_segments: Option<usize>,
}

impl Fallthrough {
    fn new<S: Clone + Send + Sync + 'static>(
        req: &mut Request,
        router: Arc<FsRouterEndpoint<S>>,
        matched: RouteMatch,
        error_pages: Option<Arc<ErrorPages<S>>>,
    ) -> poem::Result<Self> {
        Ok(Self {
            path_segments: segment_count(req.uri().path()),
            static_segments: router.static_prefix_len(&matched),
            route: Arc::new(OuterFileRoute::detach(req, router, matched, error_pages)?.boxed()),
        })
    }

    async fn answer(outer: Option<Self>, req: Request) -> RouteResult {
        match outer {
            Some(outer) => outer.route.call(req).await,
            None => Err(poem::error::NotFoundError.into()),
        }
    }

    /// For a mounted app that answers unmatched paths itself: drops the outer
    /// route unless its pattern spells out the prefix the app is mounted at.
    // [spec:frosh:req:app.mount-fallthrough]
    pub(crate) fn yield_to_not_found(req: &mut Request, base_path: &BasePath) {
        let Some(outer) = req.extensions().get::<Self>() else {
            return;
        };
        let path = segment_count(req.uri().path());
        let below_mount = path - segment_count(base_path.as_str());
        let spelled_out = outer
            .static_segments
            .is_some_and(|leading| leading + below_mount >= outer.path_segments);
        if !spelled_out {
            req.extensions_mut().remove::<Self>();
        }
    }
}

struct MatchedRoute<S> {
    router: Arc<FsRouterEndpoint<S>>,
    matched: RouteMatch,
}

impl<S: Clone + Send + Sync + 'static> Endpoint for MatchedRoute<S> {
    type Output = Response;

    async fn call(&self, req: Request) -> poem::Result<Self::Output> {
        self.router.serve(req, self.matched.clone()).await
    }
}

/// A matched file route together with what a mounted app replaces on the request,
/// and with its own app's error pages, which come before the mounted app's.
struct OuterFileRoute<S> {
    route: Arc<BoxEndpoint<'static>>,
    error_pages: Option<Arc<ErrorPages<S>>>,
    uri: Uri,
    mounted_at: Option<MountPoint>,
    envelope: RequestEnvelope<S>,
    state_slot: Option<ErrorStateSlot<S>>,
    assets: Option<AssetManifest>,
    client_boot: Option<Arc<PreparedClientBoot>>,
    site: Option<Site>,
}

impl<S: Clone + Send + Sync + 'static> OuterFileRoute<S> {
    fn detach(
        req: &mut Request,
        router: Arc<FsRouterEndpoint<S>>,
        matched: RouteMatch,
        error_pages: Option<Arc<ErrorPages<S>>>,
    ) -> poem::Result<Self> {
        Ok(Self {
            route: Arc::new(MatchedRoute { router, matched }.boxed()),
            error_pages,
            uri: req.uri().clone(),
            mounted_at: req.extensions().get().cloned(),
            envelope: RequestEnvelope::take(req)?,
            state_slot: req.extensions().get().cloned(),
            assets: req.extensions().get().cloned(),
            client_boot: req.extensions().get().cloned(),
            site: req.extensions().get().cloned(),
        })
    }
}

fn restore<T: Clone + Send + Sync + 'static>(extensions: &mut Extensions, value: &Option<T>) {
    match value {
        Some(value) => extensions.insert(value.clone()),
        None => extensions.remove::<T>(),
    };
}

impl<S: Clone + Send + Sync + 'static> Endpoint for OuterFileRoute<S> {
    type Output = Response;

    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        *req.uri_mut() = self.uri.clone();
        let extensions = req.extensions_mut();
        restore(extensions, &self.mounted_at);
        restore(extensions, &self.state_slot);
        restore(extensions, &self.assets);
        restore(extensions, &self.client_boot);
        restore(extensions, &self.site);
        let RequestEnvelope {
            state,
            info,
            layouts,
            rsx_layouts,
        } = self.envelope.clone();
        Next::new(
            Arc::from([]),
            Arc::clone(&self.route),
            self.error_pages.clone(),
        )
        .run(req, state, info, layouts, rsx_layouts)
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::StreamExt;
    use poem::http::{Method, StatusCode, header};
    use poem::web::{LocalAddr, RemoteAddr};
    use poem::{Addr, Body, Endpoint, Request, RequestParts};
    use tokio::io::AsyncReadExt;

    use crate::{
        App, Context, FsRoute, FsRouter, IpFilterConfig, ip_filter, middleware_fn, static_files,
    };

    const PEER: &str = "203.0.113.7";

    fn request(method: Method, path: &str, body: Body) -> Request {
        let (parts, ()) = poem::http::Request::builder()
            .method(method)
            .uri(path)
            .body(())
            .unwrap()
            .into_parts();
        let peer = RemoteAddr(Addr::SocketAddr(format!("{PEER}:4321").parse().unwrap()));
        let scheme = poem::http::uri::Scheme::HTTP;
        Request::from_parts(
            RequestParts::from((parts, LocalAddr::default(), peer, scheme)),
            body,
        )
    }

    async fn answer<S: Clone + Send + Sync + 'static>(app: App<S>, request: Request) -> String {
        let response = app.into_endpoint().get_response(request).await;
        let status = response.status().as_u16();
        let body = response.into_body().into_string().await.unwrap();
        format!("{status} {body}")
    }

    async fn get<S: Clone + Send + Sync + 'static>(app: App<S>, path: &str) -> String {
        answer(app, request(Method::GET, path, Body::empty())).await
    }

    fn file_page(pattern: &str, page: &'static str) -> FsRoute<()> {
        FsRoute::new(pattern).get(move |_ctx| async move { page })
    }

    fn catch_all() -> FsRouter<()> {
        FsRouter::default().route(file_page("/*rest", "catch-all"))
    }

    // [spec:frosh:req:app.route-ownership+1/test]
    #[tokio::test]
    async fn route_owner_receives_the_original_request() -> Result<(), String> {
        struct Report {
            raised_not_found: String,
            regex_route: String,
            first_body_bytes: String,
            wrong_method: String,
            file_page: String,
        }

        async fn produce() -> Report {
            let app = || {
                App::<()>::new()
                    .get("/items/:id", |_ctx| async {
                        Err::<String, poem::Error>(poem::error::NotFoundError.into())
                    })
                    .post("/upload", |mut ctx| async move {
                        let mut first = [0u8; 5];
                        let mut reader = ctx.req_mut().take_body().into_async_read();
                        reader.read_exact(&mut first).await.unwrap();
                        String::from_utf8_lossy(&first).into_owned()
                    })
                    .fs_routes(catch_all())
            };
            let regex_app = App::<()>::new()
                .get("/d/<\\d+>", |_ctx| async { "digits" })
                .fs_routes(catch_all());
            let endless = futures_util::stream::iter([Ok::<_, std::io::Error>("hello")])
                .chain(futures_util::stream::pending());
            let upload = answer(
                app(),
                request(Method::POST, "/upload", Body::from_bytes_stream(endless)),
            );
            Report {
                raised_not_found: get(app(), "/items/7").await,
                regex_route: get(regex_app, "/d/42").await,
                first_body_bytes: tokio::time::timeout(Duration::from_secs(3), upload)
                    .await
                    .unwrap_or_else(|_| "buffered the body".to_owned()),
                wrong_method: get(app(), "/upload").await,
                file_page: get(app(), "/about").await,
            }
        }

        fn assert_report(
            Report {
                raised_not_found,
                regex_route,
                first_body_bytes,
                wrong_method,
                file_page,
            }: Report,
        ) -> Result<(), String> {
            for (label, got, expected) in [
                ("raised not found", raised_not_found, "404 not found"),
                ("regex route", regex_route, "200 digits"),
                ("streamed upload", first_body_bytes, "200 hello"),
                ("wrong method", wrong_method, "405 "),
                ("file page", file_page, "200 catch-all"),
            ] {
                if got != expected {
                    return Err(format!("{label}: expected {expected:?}, got {got:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.mount-fallthrough/test]
    // [spec:frosh:req:runtime-net.upgrade-routing+1/test]
    #[tokio::test]
    async fn mounted_middleware_guards_its_whole_prefix() -> Result<(), String> {
        struct Report {
            denied: Vec<(String, u16)>,
            admitted: Vec<(String, String)>,
        }

        fn visit(method: Method, path: &str, upgrade: bool) -> Request {
            let mut request = request(method, path, Body::empty());
            if upgrade {
                let headers = request.headers_mut();
                headers.insert(header::UPGRADE, "x".parse().unwrap());
            }
            request
        }

        async fn produce() -> Report {
            let static_dir =
                std::env::temp_dir().join(format!("frosh-mounted-files-{}", std::process::id()));
            std::fs::create_dir_all(&static_dir).unwrap();
            std::fs::write(static_dir.join("logo.svg"), "logo").unwrap();
            let app = |base: &str, filter: IpFilterConfig, inner: App<()>| {
                let admin = App::<()>::new()
                    .with(ip_filter(filter))
                    .with(static_files(&static_dir))
                    .get("/", |_ctx| async { "admin" })
                    .mount_app("/nested", inner);
                let files = catch_all()
                    .route(file_page("/admin/report", "report"))
                    .route(file_page("/admin/nested/deep", "deep"));
                let app = App::<()>::new().base_path(base);
                app.mount_app("/admin", admin).fs_routes(files)
            };
            let deny = || IpFilterConfig::default().deny(format!("{PEER}/32").parse().unwrap());
            let allow = || IpFilterConfig::default().allow(format!("{PEER}/32").parse().unwrap());

            let mut denied = Vec::new();
            let mut admitted = Vec::new();
            for (base, upgrade) in [("", false), ("", true), ("/v1", false), ("/v1", true)] {
                let below = |path: &str| format!("{base}{path}");
                for method in [Method::GET, Method::HEAD, Method::POST] {
                    for path in [
                        "/admin",
                        "/admin/report",
                        "/%61dmin/%72eport",
                        "/admin//report",
                        "/admin/unknown",
                        "/admin/logo.svg",
                        "/admin/nested/deep",
                    ] {
                        let outer = app(base, deny(), App::new()).into_endpoint();
                        let request = visit(method.clone(), &below(path), upgrade);
                        let status = outer.get_response(request).await.status().as_u16();
                        denied.push((format!("{method} {base}{path} upgrade={upgrade}"), status));
                    }
                    let filtered = App::new().with(ip_filter(deny()));
                    let inner = app(base, allow(), filtered).into_endpoint();
                    let request = visit(method.clone(), &below("/admin/nested/deep"), upgrade);
                    let status = inner.get_response(request).await.status().as_u16();
                    denied.push((format!("{method} to the inner app, base {base:?}"), status));
                }
                for path in [
                    "/admin",
                    "/admin/report",
                    "/admin/logo.svg",
                    "/admin/nested/deep",
                ] {
                    let request = visit(Method::GET, &below(path), upgrade);
                    let page = answer(app(base, allow(), App::new()), request).await;
                    admitted.push((path.to_owned(), page));
                }
            }
            std::fs::remove_dir_all(&static_dir).unwrap();
            Report { denied, admitted }
        }

        fn assert_report(Report { denied, admitted }: Report) -> Result<(), String> {
            for (visit, status) in denied {
                if status != StatusCode::FORBIDDEN.as_u16() {
                    return Err(format!("{visit} got past the filter with {status}"));
                }
            }
            for (path, page) in admitted {
                let expected = match path.as_str() {
                    "/admin" => "200 admin",
                    "/admin/report" => "200 report",
                    "/admin/logo.svg" => "200 logo",
                    _ => "200 deep",
                };
                if page != expected {
                    return Err(format!("{path}: expected {expected:?}, got {page:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.route-ownership+1/test]
    // [spec:frosh:req:app.mount-fallthrough/test]
    #[tokio::test]
    async fn mounted_app_answers_in_documented_order() -> Result<(), String> {
        struct Report {
            registered_beats_mount: String,
            parameter_yields_to_mount: String,
            own_route: String,
            own_wrong_method: String,
            spelled_out_file_route: String,
            head_of_file_route: String,
            own_not_found: String,
            catch_all_without_not_found: String,
            nested_mount: String,
            beside_root_mount: String,
            under_base_path: String,
        }

        async fn produce() -> Report {
            let docs = || {
                App::<()>::new()
                    .get("/intro", |_ctx| async { "docs intro" })
                    .post("/faq", |_ctx| async { "asked" })
            };
            let docs_404 = || docs().not_found(|_ctx| async { "docs 404" });
            let app = |docs: App<()>| {
                App::<()>::new()
                    .mount_app("/docs", docs)
                    .get("/docs/health", |_ctx| async { "healthy" })
                    .get("/:section/:page", |_ctx| async { "section page" })
                    .fs_routes(
                        catch_all()
                            .route(file_page("/docs/intro", "file intro"))
                            .route(file_page("/docs/faq", "file faq"))
                            .route(file_page("/docs/guide", "file guide")),
                    )
            };
            let outer = App::<()>::new()
                .mount_app("/site", App::<()>::new().mount_app("/docs", docs_404()))
                .fs_routes(catch_all().route(file_page("/site/docs/guide", "outer guide")));
            let root_mount = App::<()>::new()
                .mount_app("/", docs_404())
                .fs_routes(catch_all());
            let head = request(Method::HEAD, "/docs/guide", Body::empty());
            Report {
                registered_beats_mount: get(app(docs_404()), "/docs/health").await,
                parameter_yields_to_mount: get(app(docs_404()), "/docs/other").await,
                own_route: get(app(docs_404()), "/docs/intro").await,
                own_wrong_method: get(app(docs_404()), "/docs/faq").await,
                spelled_out_file_route: get(app(docs_404()), "/docs/guide").await,
                head_of_file_route: answer(app(docs_404()), head).await,
                own_not_found: get(app(docs_404()), "/docs/a/b").await,
                catch_all_without_not_found: get(app(docs()), "/docs/a/b").await,
                nested_mount: get(outer, "/site/docs/guide").await,
                beside_root_mount: get(root_mount, "/elsewhere").await,
                under_base_path: get(app(docs_404()).base_path("/v1"), "/v1/docs/guide").await,
            }
        }

        fn assert_report(
            Report {
                registered_beats_mount,
                parameter_yields_to_mount,
                own_route,
                own_wrong_method,
                spelled_out_file_route,
                head_of_file_route,
                own_not_found,
                catch_all_without_not_found,
                nested_mount,
                beside_root_mount,
                under_base_path,
            }: Report,
        ) -> Result<(), String> {
            for (label, got, expected) in [
                ("registered route", registered_beats_mount, "200 healthy"),
                ("parameter", parameter_yields_to_mount, "200 docs 404"),
                ("own route", own_route, "200 docs intro"),
                ("own wrong method", own_wrong_method, "405 "),
                ("file route", spelled_out_file_route, "200 file guide"),
                ("HEAD of a file route", head_of_file_route, "200 "),
                ("own not_found", own_not_found, "200 docs 404"),
                ("catch-all", catch_all_without_not_found, "200 catch-all"),
                ("nested mount", nested_mount, "200 outer guide"),
                ("beside a root mount", beside_root_mount, "200 catch-all"),
                ("under a base path", under_base_path, "200 file guide"),
            ] {
                if got != expected {
                    return Err(format!("{label}: expected {expected:?}, got {got:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.mount-fallthrough/test]
    #[tokio::test]
    async fn file_route_keeps_its_app_behind_a_mount() -> Result<(), String> {
        struct Report {
            page: String,
            sub_app_header: bool,
        }

        async fn produce() -> Report {
            let sub_app = App::<String>::with_state("sub-app state".to_owned())
                .layout(|inner| format!("<sub>{inner}</sub>"))
                .use_middleware(|mut ctx| async move {
                    ctx.state_mut().push_str(" touched");
                    let mut response = ctx.next().await?;
                    response
                        .headers_mut()
                        .insert("x-sub-app", "ran".parse().unwrap());
                    Ok(response)
                });
            let route = FsRoute::<String>::new("/docs/:page").post(|mut ctx| async move {
                let body = ctx.req_mut().take_body().into_string().await.unwrap();
                ctx.render_html(format!(
                    "{} {} {} {} {body}",
                    ctx.url(),
                    ctx.param("page").unwrap_or("none"),
                    ctx.state(),
                    ctx.info().remote_addr.as_deref().unwrap_or("nobody"),
                ))
            });
            let app = App::<String>::with_state("outer".to_owned())
                .layout(|inner| format!("<outer>{inner}</outer>"))
                .use_middleware(|mut ctx| async move {
                    ctx.state_mut().push_str(" state");
                    ctx.next().await
                })
                .mount_app("/docs", sub_app)
                .fs_routes(FsRouter::default().route(route));
            let response = app
                .into_endpoint()
                .get_response(request(
                    Method::POST,
                    "/docs/guide?q=1",
                    Body::from_string("body".to_owned()),
                ))
                .await;
            Report {
                sub_app_header: response.headers().contains_key("x-sub-app"),
                page: response.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(
            Report {
                page,
                sub_app_header,
            }: Report,
        ) -> Result<(), String> {
            let expected = format!("<outer>/docs/guide?q=1 guide outer state {PEER} body</outer>");
            if page != expected {
                return Err(format!("expected {expected:?}, got {page:?}"));
            }
            if !sub_app_header {
                return Err("the sub-app's middleware did not wrap the file route".to_owned());
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:routing.unmatched-errors/test]
    #[tokio::test]
    async fn unmatched_urls_reach_the_nearest_boundary() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, String)>,
        }

        fn directory(pattern: &str, name: &'static str) -> FsRoute<String> {
            FsRoute::new(pattern)
                .with_middlewares(middleware_fn(move |mut ctx: Context<String>| async move {
                    ctx.state_mut().push_str(name);
                    ctx.next().await
                }))
                .with_layout(move |inner| format!("<{name}>{inner}</{name}>"))
                .with_error_handler(move |ctx, err| async move {
                    let language = ctx.param("lang").unwrap_or("-");
                    ctx.render_html(format!(
                        "{} {} {language}",
                        err.status().as_u16(),
                        ctx.state()
                    ))
                })
        }

        async fn produce() -> Report {
            let files = || {
                FsRouter::default()
                    .route(FsRoute::new("/blog/:slug").get(|_ctx| async { "post" }))
                    .boundary(directory("/", "root"))
                    .boundary(directory("/blog", "blog"))
                    .boundary(directory("/:lang/docs", "docs"))
            };
            let app = || App::<String>::new().fs_routes(files());
            let mixed = || {
                app()
                    .get("/health", |_ctx| async { "healthy" })
                    .mount_app("/silent", App::<()>::new().get("/", |_ctx| async { "sub" }))
                    .mount_app(
                        "/vocal",
                        App::<()>::new().not_found(|_ctx| async { "vocal 404" }),
                    )
                    .mount_app(
                        "/files",
                        App::<String>::new()
                            .fs_routes(FsRouter::default().boundary(directory("/", "sub"))),
                    )
            };
            let root_mount =
                || app().mount_app("/", App::<()>::new().not_found(|_ctx| async { "site 404" }));
            let with_not_found = app().not_found(|_ctx| async { "app 404" });
            let deep = "/a".repeat(20_000);
            Report {
                answers: vec![
                    ("route", get(app(), "/blog/hello").await),
                    ("root", get(app(), "/missing").await),
                    ("home", get(app(), "/").await),
                    ("nested", get(app(), "/blog/a/b").await),
                    ("directory itself", get(app(), "/blog/").await),
                    ("parameter", get(app(), "/se/docs/a/b").await),
                    ("similar name", get(app(), "/blogs/a").await),
                    ("deep", get(app(), &deep).await),
                    ("beside a route", get(mixed(), "/missing").await),
                    ("registered route", get(mixed(), "/health").await),
                    ("silent mount", get(mixed(), "/silent/missing").await),
                    ("vocal mount", get(mixed(), "/vocal/missing").await),
                    ("mounted boundary", get(mixed(), "/files/missing").await),
                    (
                        "base path",
                        get(app().base_path("/v1"), "/v1/blog/a/b").await,
                    ),
                    ("app not_found", get(with_not_found, "/blog/a/b").await),
                    ("root mount", get(root_mount(), "/missing").await),
                    ("under a root mount", get(root_mount(), "/blog/hello").await),
                ],
            }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            let root = "200 <root>404 root -</root>";
            let blog = "200 <blog>404 blog -</blog>";
            for (label, got) in answers {
                let expected = match label {
                    "route" | "under a root mount" => "200 post",
                    "root mount" => "200 site 404",
                    "nested" | "directory itself" | "base path" => blog,
                    "parameter" => "200 <docs>404 docs se</docs>",
                    "registered route" => "200 healthy",
                    "vocal mount" => "200 vocal 404",
                    "mounted boundary" => "200 <sub>404 sub -</sub>",
                    "app not_found" => "200 app 404",
                    _ => root,
                };
                if got != expected {
                    return Err(format!("{label}: expected {expected:?}, got {got:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
