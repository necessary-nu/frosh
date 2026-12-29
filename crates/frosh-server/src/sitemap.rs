use std::collections::BTreeSet;
use std::fmt::Write;
use std::sync::Arc;

use poem::{IntoResponse, Request, Response};

use crate::context::{BoxFuture, Context, RouteResult, encode_uri};
use crate::error::HttpError;
use crate::fs_routes::{FsRoute, FsRouter, PatternSegment};
use crate::info::ConnectionInfo;
use crate::layout::{LayoutChain, RsxLayoutChain};
use crate::robots::Admission;
use crate::security::SlashPolicy;

/// Search engines refuse a file with more.
const MAX_URLS: usize = 50_000;

/// `/sitemap.xml`, for [`App::sitemap`](crate::App::sitemap).
#[derive(Clone, Debug, Default)]
pub struct Sitemap {}

impl Sitemap {
    pub fn new() -> Self {
        Self {}
    }

    // [spec:frosh:req:app.sitemap]
    fn write(&self, origin: &str, paths: &BTreeSet<String>) -> String {
        let mut xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                       <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n"
            .to_owned();
        for path in paths {
            let url = escaped(&format!("{origin}{path}"));
            let _ = writeln!(xml, "<url><loc>{url}</loc></url>");
        }
        xml.push_str("</urlset>\n");
        xml
    }
}

/// `encode_uri` has already taken care of `<`, `>` and `"`.
fn escaped(url: &str) -> String {
    url.replace('&', "&amp;").replace('\'', "&apos;")
}

/// What a route file's `sitemap` may return.
pub trait IntoSitemapPaths {
    fn into_sitemap_paths(self) -> poem::Result<Vec<String>>;
}

impl<T: Into<String>> IntoSitemapPaths for Vec<T> {
    fn into_sitemap_paths(self) -> poem::Result<Vec<String>> {
        Ok(self.into_iter().map(Into::into).collect())
    }
}

impl<T: Into<String>, E: Into<poem::Error>> IntoSitemapPaths for Result<Vec<T>, E> {
    fn into_sitemap_paths(self) -> poem::Result<Vec<String>> {
        self.map_err(Into::into)?.into_sitemap_paths()
    }
}

pub(crate) type PathExport<S> =
    Arc<dyn Fn(Context<S>) -> BoxFuture<'static, poem::Result<Vec<String>>> + Send + Sync>;

/// The pages of an app, whose paths leave out its base path.
pub(crate) struct Pages<S> {
    pub(crate) fixed: Vec<String>,
    /// By the pattern of their route.
    pub(crate) exported: Vec<(String, PathExport<S>)>,
    pub(crate) mounted: Vec<MountedPages>,
}

impl<S: Clone + Send + Sync + 'static> FsRoute<S> {
    /// Lists the paths that `paths` returns in the sitemap of the app, in place of
    /// the route's own.
    // [spec:frosh:req:app.sitemap]
    pub fn with_sitemap<F, Fut, R>(mut self, paths: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoSitemapPaths,
    {
        self.sitemap = Some(Arc::new(move |ctx| {
            let paths = paths(ctx);
            Box::pin(async move { paths.await.into_sitemap_paths() })
        }));
        self
    }

    /// The route's path, unless a parameter has to be filled in first.
    fn fixed_path(&self) -> Option<String> {
        let mut path = String::new();
        for segment in &self.segments {
            match segment {
                PatternSegment::Static(text) => path.extend(["/", text]),
                PatternSegment::Optional(_) => {}
                PatternSegment::Dynamic(_) | PatternSegment::CatchAll(_) => return None,
            }
        }
        Some(if path.is_empty() {
            "/".to_owned()
        } else {
            path
        })
    }

    // [spec:frosh:req:app.sitemap]
    fn list_in(&self, pages: &mut Pages<S>) {
        if self.config.skip_sitemap {
            return;
        }
        if let Some(paths) = &self.sitemap {
            let route = self.pattern().to_owned();
            pages.exported.push((route, Arc::clone(paths)));
        } else if self.page_renderer.is_some() && !self.config.skip_app_wrapper {
            pages.fixed.extend(self.fixed_path());
        }
    }
}

impl<S: Clone + Send + Sync + 'static> FsRouter<S> {
    pub(crate) fn list_in(&self, pages: &mut Pages<S>) {
        for route in &self.routes {
            route.list_in(pages);
        }
    }
}

type ListPages =
    dyn Fn(Request, ConnectionInfo) -> BoxFuture<'static, poem::Result<Vec<String>>> + Send + Sync;

/// The pages of a mounted app, whose state may be of another type.
#[derive(Clone)]
pub(crate) struct MountedPages {
    scope: String,
    list: Arc<ListPages>,
}

/// A path below `scope`, whose own root has no slash at its end.
fn below_scope(scope: &str, path: &str) -> String {
    match path {
        "/" if !scope.is_empty() => scope.to_owned(),
        _ => format!("{scope}{path}"),
    }
}

impl<S: Clone + Send + Sync + 'static> Pages<S> {
    pub(crate) fn mounted_at(self, scope: String, state: Arc<S>) -> MountedPages {
        let pages = Arc::new(self);
        let list = move |req: Request, info: ConnectionInfo| -> BoxFuture<'static, _> {
            let pages = Arc::clone(&pages);
            let (layouts, rsx_layouts) = (LayoutChain::default(), RsxLayoutChain::default());
            let state = S::clone(&state);
            let ctx = Context::new_with_rsx(req, state, info, layouts, rsx_layouts);
            Box::pin(async move { pages.list(ctx).await })
        };
        MountedPages {
            scope,
            list: Arc::new(list),
        }
    }

    // [spec:frosh:req:app.sitemap]
    async fn list(&self, ctx: Context<S>) -> poem::Result<Vec<String>> {
        let mut paths = self.fixed.clone();
        for (route, export) in &self.exported {
            for path in export(ctx.clone_for_render()).await? {
                if !path.starts_with('/') || path.starts_with("//") {
                    tracing::error!(route, path, "a route's `sitemap` lists what is no path");
                    let problem = "a route lists something other than a path";
                    return Err(HttpError::internal(problem).into());
                }
                paths.push(encode_uri(&path).into_owned());
            }
        }
        for MountedPages { scope, list } in &self.mounted {
            let (req, _, info, ..) = ctx.clone_for_render().into_parts();
            let found = list(req, info).await?;
            paths.extend(found.iter().map(|path| below_scope(scope, path)));
        }
        Ok(paths)
    }
}

pub(crate) struct SitemapFile<S> {
    pub(crate) sitemap: Sitemap,
    pub(crate) pages: Pages<S>,
    pub(crate) base_path: String,
    pub(crate) admission: Admission,
}

impl<S: Clone + Send + Sync + 'static> SitemapFile<S> {
    // [spec:frosh:req:app.sitemap]
    pub(crate) async fn answer(&self, ctx: Context<S>) -> RouteResult {
        let Some(origin) = ctx.origin() else {
            let problem = "The sitemap needs the address of the site, which this request does not \
                           name. Set it with `App::origin`.";
            return Err(HttpError::bad_request(problem).into());
        };
        let slashes = ctx.req().extensions().get::<SlashPolicy>().cloned();
        let served_at = |path: String| {
            let path = below_scope(&self.base_path, &path);
            match &slashes {
                Some(slashes) => slashes.settle_url(&path),
                None => path,
            }
        };
        let paths = self.pages.list(ctx).await?.into_iter().map(served_at);
        let paths: BTreeSet<String> = paths.filter(|path| self.admission.admits(path)).collect();
        if paths.len() > MAX_URLS {
            let urls = paths.len();
            tracing::warn!(
                urls,
                "search engines read no sitemap of over {MAX_URLS} URLs"
            );
        }
        let xml = self.sitemap.write(&origin, &paths);
        let response: Response = xml
            .with_content_type("application/xml; charset=utf-8")
            .into_response();
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use dioxus::prelude::*;
    use poem::http::{Method, StatusCode, header};

    use crate::{
        App, Context, FsRoute, FsRouter, HttpError, Robots, RouteConfig, Sitemap, TrailingSlash,
        trailing_slashes,
    };

    fn page(pattern: &str) -> FsRoute<()> {
        FsRoute::page(pattern, |_ctx| async {
            rsx! {}
        })
    }

    fn router<const N: usize>(routes: [FsRoute<()>; N]) -> FsRouter<()> {
        routes
            .into_iter()
            .fold(FsRouter::default(), FsRouter::route)
    }

    async fn fetch<S: Clone + Send + Sync + 'static>(app: App<S>, path: &str) -> String {
        let client = app.test_client();
        let response = client.get(path).header("host", "example.com").send().await;
        let status = response.0.status().as_u16();
        let body = response.0.into_body().into_string().await.unwrap();
        format!("{status} {body}")
    }

    /// The URLs of a sitemap, or the whole answer if it is none.
    async fn urls<S: Clone + Send + Sync + 'static>(app: App<S>, path: &str) -> Vec<String> {
        let answer = fetch(app, path).await;
        let locs = answer.split("<loc>").skip(1);
        let urls: Vec<String> = locs
            .filter_map(|rest| Some(rest.split_once("</loc>")?.0.to_owned()))
            .collect();
        if answer.starts_with("200 ") {
            urls
        } else {
            vec![answer]
        }
    }

    // [spec:frosh:req:app.sitemap/test]
    #[tokio::test]
    async fn the_router_lists_its_own_pages() -> Result<(), String> {
        struct Report {
            urls: Vec<String>,
        }

        async fn produce() -> Report {
            let hidden = RouteConfig {
                skip_sitemap: true,
                ..RouteConfig::default()
            };
            let fragment = RouteConfig {
                skip_app_wrapper: true,
                ..RouteConfig::default()
            };
            let unlaid = RouteConfig {
                skip_inherited_layouts: true,
                ..RouteConfig::default()
            };
            let shop =
                App::<u8>::with_state(7)
                    .base_path("/v1")
                    .page("/", |_ctx| async {
                        rsx! {}
                    })
                    .page("/cart", |_ctx| async {
                        rsx! {}
                    })
                    .fs_routes(FsRouter::default().route(
                        FsRoute::<u8>::new("/item/:id").with_sitemap(|ctx| async move {
                            vec![format!("/item/{}", ctx.state())]
                        }),
                    ));
            let app = App::<()>::new()
                .page("/about", |_ctx| async {
                    rsx! {}
                })
                .page("/users/:id", |_ctx| async {
                    rsx! {}
                })
                .get("/registered", |_ctx| async { "" })
                .mount_app("/shop", shop)
                .fs_routes(router([
                    page("/"),
                    page("/about"),
                    page("/blog/:page?"),
                    page("/blog/:year/:slug"),
                    page("/docs/*path"),
                    page("/å"),
                    page("/form").post(|_ctx| async { "" }),
                    page("/unlaid").with_config(unlaid),
                    page("/thanks").with_config(hidden.clone()),
                    page("/tags/:tag")
                        .with_config(hidden)
                        .with_sitemap(|_ctx| async { vec!["/tags/hidden"] }),
                    page("/feed").with_config(fragment),
                    FsRoute::new("/api").get(|_ctx| async { "" }),
                ]))
                .sitemap(Sitemap::new());
            Report {
                urls: urls(app, "/sitemap.xml").await,
            }
        }

        fn assert_report(Report { urls }: Report) -> Result<(), String> {
            let expected = [
                "/",
                "/%C3%A5",
                "/about",
                "/blog",
                "/form",
                "/shop/v1",
                "/shop/v1/cart",
                "/shop/v1/item/7",
                "/unlaid",
            ];
            let expected = expected.map(|path| format!("http://example.com{path}"));
            if urls != expected {
                return Err(format!("expected {expected:#?}, got {urls:#?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.sitemap/test]
    #[tokio::test]
    async fn a_route_lists_what_it_exports() -> Result<(), String> {
        struct Report {
            listed: Vec<String>,
            failures: Vec<Vec<String>>,
        }

        fn app(route: FsRoute<()>) -> App<()> {
            App::new()
                .fs_routes(router([page("/"), route]))
                .sitemap(Sitemap::new())
        }

        async fn produce() -> Report {
            let fragment = RouteConfig {
                skip_app_wrapper: true,
                ..RouteConfig::default()
            };
            let posts = |ctx: Context<()>| async move {
                let host = ctx.origin().unwrap_or_default();
                Ok::<_, HttpError>(vec![
                    "/blog/b?c=1&d='2'".to_owned(),
                    "/blog/å <b>".to_owned(),
                    "/blog/b?c=1&d='2'".to_owned(),
                    format!("/blog/{}", host.len()),
                ])
            };
            let route = || page("/blog/:slug").with_config(fragment.clone());
            let down = |_ctx| async {
                Err::<Vec<String>, _>(HttpError::new(StatusCode::SERVICE_UNAVAILABLE, "down"))
            };
            let mut failures = vec![urls(app(route().with_sitemap(down)), "/sitemap.xml").await];
            for stray in ["blog/a", "//evil.example", "https://example.com/blog/a"] {
                let route = route().with_sitemap(move |_ctx| async move { vec![stray] });
                failures.push(urls(app(route), "/sitemap.xml").await);
            }
            Report {
                listed: urls(app(route().with_sitemap(posts)), "/sitemap.xml").await,
                failures,
            }
        }

        fn assert_report(Report { listed, failures }: Report) -> Result<(), String> {
            let expected = [
                "http://example.com/",
                "http://example.com/blog/%C3%A5%20%3Cb%3E",
                "http://example.com/blog/18",
                "http://example.com/blog/b?c=1&amp;d=&apos;2&apos;",
            ];
            if listed != expected {
                return Err(format!("expected {expected:#?}, got {listed:#?}"));
            }
            let stray = "500 a route lists something other than a path";
            for (failure, expected) in failures.iter().zip(["503 down", stray, stray, stray]) {
                if failure != &[expected] {
                    return Err(format!("expected {expected:?}, got {failure:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.sitemap/test]
    #[tokio::test]
    async fn urls_are_those_the_site_answers_at() -> Result<(), String> {
        struct Report {
            named: Vec<String>,
            slashed: Vec<String>,
            allowed: Vec<String>,
            robots: String,
            unknown: (u16, String),
            head: (u16, String, String),
        }

        async fn produce() -> Report {
            let app = || {
                App::<()>::new()
                    .fs_routes(router([
                        page("/"),
                        page("/about"),
                        page("/admin/help"),
                        page("/admin/users"),
                        page("/feed.xml"),
                    ]))
                    .sitemap(Sitemap::new())
            };
            let named = app().origin("https://example.org").base_path("/app");
            let slashed = app().with(trailing_slashes(TrailingSlash::Always));
            let robots = Robots::allow_all()
                .disallow("/ad*n/")
                .allow("/admin/help$")
                .disallow("/about$")
                .agents(["GPTBot"], |bots| bots.disallow("/"));
            let unknown = app().test_client().get("/sitemap.xml").send().await.0;
            let client = app().test_client();
            let head = client.request(Method::HEAD, "/sitemap.xml");
            let head = head.header("host", "example.com").send().await.0;
            let content_type = head.header(header::CONTENT_TYPE).unwrap_or_default();
            let content_type = content_type.to_owned();
            Report {
                named: urls(named, "/app/sitemap.xml").await,
                slashed: urls(slashed, "/sitemap.xml").await,
                allowed: urls(app().robots(robots.clone()), "/sitemap.xml").await,
                robots: fetch(app().robots(robots), "/robots.txt").await,
                unknown: (
                    unknown.status().as_u16(),
                    unknown.into_body().into_string().await.unwrap(),
                ),
                head: (
                    head.status().as_u16(),
                    content_type,
                    head.into_body().into_string().await.unwrap(),
                ),
            }
        }

        fn assert_report(
            Report {
                named,
                slashed,
                allowed,
                robots,
                unknown,
                head,
            }: Report,
        ) -> Result<(), String> {
            let paths = ["", "/about", "/admin/help", "/admin/users", "/feed.xml"];
            let expected = paths.map(|path| format!("https://example.org/app{path}"));
            if named != expected {
                return Err(format!("below a base path: {named:#?}"));
            }
            let paths = ["/", "/about/", "/admin/help/", "/admin/users/", "/feed.xml"];
            if slashed != paths.map(|path| format!("http://example.com{path}")) {
                return Err(format!("with trailing slashes: {slashed:#?}"));
            }
            let paths = ["/", "/admin/help", "/feed.xml"];
            if allowed != paths.map(|path| format!("http://example.com{path}")) {
                return Err(format!("what robots may fetch: {allowed:#?}"));
            }
            if !robots.ends_with("\n\nSitemap: http://example.com/sitemap.xml\n") {
                return Err(format!("the robots do not name the sitemap: {robots}"));
            }
            if unknown.0 != 400 || !unknown.1.contains("App::origin") {
                return Err(format!("without an address: {unknown:?}"));
            }
            if head
                != (
                    200,
                    "application/xml; charset=utf-8".to_owned(),
                    String::new(),
                )
            {
                return Err(format!("HEAD answered {head:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.sitemap/test]
    #[test]
    fn a_sitemap_nobody_reads_is_refused() -> Result<(), String> {
        struct Report {
            refusals: Vec<(&'static str, bool)>,
        }

        fn produce() -> Report {
            let app = || App::<()>::new().sitemap(Sitemap::new());
            let refuses = |app: App<()>| {
                let start = AssertUnwindSafe(|| app.into_endpoint());
                catch_unwind(start).is_err()
            };
            Report {
                refusals: vec![
                    ("a mount", refuses(App::new().mount_app("/shop", app()))),
                    (
                        "a second route",
                        refuses(app().get("/sitemap.xml", |_ctx| async { "mine" })),
                    ),
                ],
            }
        }

        fn assert_report(Report { refusals }: Report) -> Result<(), String> {
            match refusals.iter().find(|(_, refused)| !refused) {
                Some((case, _)) => Err(format!("{case} was accepted")),
                None => Ok(()),
            }
        }

        assert_report(produce())
    }
}
