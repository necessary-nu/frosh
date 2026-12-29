use std::collections::BTreeMap;
use std::fmt::Write;
use std::rc::Rc;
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
#[derive(Clone, Default)]
pub struct Sitemap {
    languages: Option<Languages>,
}

type PathInLanguage = dyn Fn(&str, &str) -> String + Send + Sync;

#[derive(Clone)]
struct Languages {
    tags: Vec<String>,
    path_in: Arc<PathInLanguage>,
}

/// The paths of one page by `hreflang`.
type Alternates = Vec<(String, String)>;

/// Whether `tag` has the form that BCP 47 gives a language, such as `sr-Latn`.
fn is_language_tag(tag: &str) -> bool {
    let fits = |part: &str| (1..=8).contains(&part.len());
    let is_word = |part: &str| part.bytes().all(|b| b.is_ascii_alphanumeric());
    tag.split('-').all(|part| fits(part) && is_word(part))
}

// [spec:frosh:req:app.sitemap]
// [spec:frosh:req:app.sitemap-languages]
impl Sitemap {
    pub fn new() -> Self {
        Self { languages: None }
    }

    /// For a site whose pages have a path per language that is not a route of its
    /// own, such as `/about?lang=sv`: `path_in` makes it from the page's path and the
    /// language. The page's own path is listed for everyone else.
    ///
    /// ```
    /// use frosh_server::Sitemap;
    ///
    /// let sitemap = Sitemap::new()
    ///     .languages(["en", "sv"], |path, language| format!("{path}?lang={language}"));
    /// ```
    ///
    /// # Panics
    ///
    /// If a language is not a BCP 47 tag, such as `sv` or `pt-BR`.
    #[track_caller]
    pub fn languages<I, L, F>(mut self, languages: I, path_in: F) -> Self
    where
        I: IntoIterator<Item = L>,
        L: Into<String>,
        F: Fn(&str, &str) -> String + Send + Sync + 'static,
    {
        let tags: Vec<String> = languages.into_iter().map(Into::into).collect();
        for tag in &tags {
            assert!(
                is_language_tag(tag),
                "sitemap: {tag:?} is not a language tag, such as `sv` or `pt-BR`"
            );
        }
        self.languages = Some(Languages {
            tags,
            path_in: Arc::new(path_in),
        });
        self
    }

    fn alternates(&self, path: &str) -> poem::Result<Alternates> {
        let mut alternates = vec![("x-default".to_owned(), path.to_owned())];
        if let Some(Languages { tags, path_in }) = &self.languages {
            for tag in tags {
                let path = checked_path(&path_in(path, tag), "Sitemap::languages")?;
                alternates.push((tag.clone(), path));
            }
        }
        Ok(alternates)
    }

    fn write(&self, origin: &str, entries: &BTreeMap<String, Rc<Alternates>>) -> String {
        let mut xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                       <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\""
            .to_owned();
        if self.languages.is_some() {
            xml.push_str(" xmlns:xhtml=\"http://www.w3.org/1999/xhtml\"");
        }
        xml.push_str(">\n");
        let url = |path: &str| escaped(&format!("{origin}{path}"));
        for (path, alternates) in entries {
            let _ = write!(xml, "<url><loc>{}</loc>", url(path));
            for (language, path) in alternates.iter().filter(|_| self.languages.is_some()) {
                let _ = write!(
                    xml,
                    "\n<xhtml:link rel=\"alternate\" hreflang=\"{language}\" href=\"{}\"/>",
                    url(path)
                );
            }
            xml.push_str("</url>\n");
        }
        xml.push_str("</urlset>\n");
        xml
    }
}

/// `path` in the form that a URL needs. `source` is what to look at if it is none.
fn checked_path(path: &str, source: &str) -> poem::Result<String> {
    if path.starts_with('/') && !path.starts_with("//") {
        return Ok(encode_uri(path).into_owned());
    }
    tracing::error!(source, path, "the sitemap cannot list what is no path");
    Err(HttpError::internal("the sitemap would list something other than a path").into())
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
                paths.push(checked_path(&path, route)?);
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
        let pages = self.pages.list(ctx).await?;
        let mut entries = BTreeMap::new();
        for page in pages {
            let alternates = self.sitemap.alternates(&page)?.into_iter();
            let mut alternates: Alternates = alternates
                .map(|(language, path)| (language, served_at(path)))
                .collect();
            alternates.retain(|(_, path)| self.admission.admits(path));
            let alternates = Rc::new(alternates);
            for (_, path) in alternates.iter() {
                entries.insert(path.clone(), Rc::clone(&alternates));
            }
        }
        if entries.len() > MAX_URLS {
            let urls = entries.len();
            tracing::warn!(
                urls,
                "search engines read no sitemap of over {MAX_URLS} URLs"
            );
        }
        let xml = self.sitemap.write(&origin, &entries);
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
            let stray = "500 the sitemap would list something other than a path";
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

    // [spec:frosh:req:app.sitemap-languages/test]
    #[tokio::test]
    async fn translations_name_each_other() -> Result<(), String> {
        struct Report {
            by_query: String,
            by_path: Vec<String>,
            stray: String,
        }

        async fn produce() -> Report {
            let app = |sitemap| {
                App::<()>::new()
                    .fs_routes(router([page("/"), page("/about")]))
                    .robots(Robots::allow_all().disallow("/sv/about"))
                    .sitemap(sitemap)
            };
            let query = |path: &str, tag: &str| format!("{path}?a=1&lang={tag}");
            let in_path = |path: &str, tag: &str| match tag {
                "en" => path.to_owned(),
                _ => format!("/{tag}{path}"),
            };
            let by_query = Sitemap::new().languages(["sr-Latn"], query);
            let by_path = Sitemap::new().languages(["en", "sv", "nb"], in_path);
            let stray = Sitemap::new().languages(["sv"], |_path, _tag| "sv".to_owned());
            Report {
                by_query: fetch(app(by_query), "/sitemap.xml").await,
                by_path: urls(app(by_path), "/sitemap.xml").await,
                stray: fetch(app(stray), "/sitemap.xml").await,
            }
        }

        fn assert_report(
            Report {
                by_query,
                by_path,
                stray,
            }: Report,
        ) -> Result<(), String> {
            let site = "http://example.com";
            let mut expected = "200 <?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                                <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\" \
                                xmlns:xhtml=\"http://www.w3.org/1999/xhtml\">\n"
                .to_owned();
            for path in ["/", "/about"] {
                let link = "xhtml:link rel=\"alternate\" hreflang";
                let translated = format!("{path}?a=1&amp;lang=sr-Latn");
                for own in [path, &translated] {
                    expected.push_str(&format!(
                        "<url><loc>{site}{own}</loc>\n\
                         <{link}=\"x-default\" href=\"{site}{path}\"/>\n\
                         <{link}=\"sr-Latn\" href=\"{site}{translated}\"/></url>\n"
                    ));
                }
            }
            expected.push_str("</urlset>\n");
            if by_query != expected {
                return Err(format!("expected {expected}\ngot {by_query}"));
            }
            let paths = ["/", "/about", "/nb/", "/nb/about", "/sv/"];
            if by_path != paths.map(|path| format!("{site}{path}")) {
                return Err(format!("with a language in the path: {by_path:#?}"));
            }
            if !stray.starts_with("500 ") {
                return Err(format!("a language without a path: {stray}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.sitemap-languages/test]
    #[test]
    fn only_language_tags_are_languages() -> Result<(), String> {
        struct Report {
            accepted: Vec<&'static str>,
        }

        fn produce() -> Report {
            let tags = [
                "sv",
                "pt-BR",
                "sr-Latn",
                "zh-Hant-TW",
                "",
                "sv_SE",
                "sv-",
                "svenskaspråket",
                "a b",
                "norwegian",
                "\"",
            ];
            let accepts = |tag: &&str| {
                let tag = tag.to_owned();
                let build = move || Sitemap::new().languages([tag], |path, _| path.to_owned());
                catch_unwind(build).is_ok()
            };
            Report {
                accepted: tags.into_iter().filter(accepts).collect(),
            }
        }

        fn assert_report(Report { accepted }: Report) -> Result<(), String> {
            if accepted != ["sv", "pt-BR", "sr-Latn", "zh-Hant-TW"] {
                return Err(format!("accepted as languages: {accepted:?}"));
            }
            Ok(())
        }

        assert_report(produce())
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
