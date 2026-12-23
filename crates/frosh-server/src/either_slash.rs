use std::cmp::Ordering;

use poem::http::Uri;
use poem::http::uri::PathAndQuery;
use poem::{Endpoint, PathPattern, Request, Response, Route};

use crate::dispatch::{PathOwner, RouteProbe};
use crate::fs_routes::{PatternSegment, compare_patterns, parse_pattern};

/// On a request whose path `trailing_slashes` has settled. Its trailing slash
/// follows from the mode, not from how the route was registered, so it does not
/// count when the path is matched.
#[derive(Clone, Copy)]
pub(crate) struct EitherSlash;

/// The URI of a request that is matched by the other form of its path.
#[derive(Clone)]
pub(crate) struct SentUri(Uri);

impl SentUri {
    /// Gives a handler the URI that middleware and the browser know.
    pub(crate) fn restore(req: &mut Request) {
        if let Some(Self(uri)) = req.extensions_mut().remove() {
            *req.uri_mut() = uri;
        }
    }
}

/// The routes and mounts an app registered itself.
pub(crate) struct RegisteredRoutes(pub(crate) Route);

impl Endpoint for RegisteredRoutes {
    type Output = Response;

    // [spec:frosh:req:app.trailing-slashes+2]
    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        if req.extensions().get::<EitherSlash>().is_some()
            && let Some(other) = other_form(req.uri())
            && let Some(theirs) = self.route_of(&other).await
        {
            let ours = self.route_of(req.uri()).await;
            if ours.is_none_or(|ours| theirs.cmp(&ours).is_lt()) {
                let sent = std::mem::replace(req.uri_mut(), other);
                req.extensions_mut().insert(SentUri(sent));
            }
        }
        self.0.call(req).await
    }
}

impl RegisteredRoutes {
    fn route_of(&self, uri: &Uri) -> impl Future<Output = Option<FoundRoute>> {
        let has_slash = uri.path().ends_with('/');
        let answer = self.0.call(RouteProbe::of_uri(uri.clone()));
        async move {
            let answer = answer.await.ok()?;
            let owner = answer.data::<PathOwner>()?;
            let PathPattern(pattern) = answer.data::<PathPattern>()?;
            (*owner == PathOwner::Route).then(|| FoundRoute {
                pattern: parse_pattern(pattern),
                takes_slash: pattern.ends_with('/') != has_slash,
            })
        }
    }
}

/// The route that one form of a path belongs to.
struct FoundRoute {
    pattern: Vec<PatternSegment>,
    /// Whether the slash differs from the pattern's, and so has ended up in the
    /// parameter of a catch-all.
    takes_slash: bool,
}

impl FoundRoute {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_patterns(&self.pattern, &other.pattern)
            .then(self.takes_slash.cmp(&other.takes_slash))
    }
}

/// The same URI with its trailing slash removed, or one added. `/about//` has no
/// other form: it ends in an empty segment, and middleware that knows `/about/`
/// would not recognise it.
fn other_form(uri: &Uri) -> Option<Uri> {
    let path = uri.path();
    let mut target = match path.strip_suffix('/') {
        Some(bare) if bare.is_empty() || bare.ends_with('/') => return None,
        Some(bare) => bare.to_owned(),
        None => format!("{path}/"),
    };
    if let Some(query) = uri.query() {
        target.push('?');
        target.push_str(query);
    }
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(PathAndQuery::try_from(target).ok()?);
    Uri::from_parts(parts).ok()
}

#[cfg(test)]
mod tests {
    use poem::Endpoint;
    use poem::http::{Method, header};

    use crate::security::received_request;
    use crate::{App, Context, FsRoute, FsRouter, TrailingSlash, trailing_slashes};

    async fn seen(ctx: Context<()>) -> String {
        let id = ctx.param("id").unwrap_or("-");
        format!("{} {id}", ctx.url())
    }

    /// Requests a path, following one redirect as a browser would.
    async fn visit(app: App<()>, method: Method, path: &str) -> String {
        let app = app.into_endpoint();
        let mut target = path.to_owned();
        for _ in 0..2 {
            let head = poem::http::Request::builder();
            let head = head.method(method.clone()).uri(&target);
            let response = app.get_response(received_request(head, None, ())).await;
            let status = response.status().as_u16();
            if let Some(location) = response.headers().get(header::LOCATION) {
                target = location.to_str().unwrap().to_owned();
                continue;
            }
            let body = response.into_body().into_string().await.unwrap();
            return format!("{status} {body}");
        }
        format!("redirected again to {target}")
    }

    // [spec:frosh:req:app.trailing-slashes+2/test]
    #[tokio::test]
    async fn redirect_targets_reach_registered_routes() -> Result<(), String> {
        struct Report {
            cases: Vec<(&'static str, String, String)>,
        }

        fn routes(app: App<()>) -> App<()> {
            app.get("/", |_ctx| async { "home" })
                .get("/about", seen)
                .get("/legal/", seen)
                .get("/users/:id", seen)
                .get("/users/me/", |_ctx| async { "myself" })
                .get("/n/<\\d+>", seen)
                .get("/files/*id", seen)
                .get("/files/new", |_ctx| async { "new file" })
                .get("/files/old/", |_ctx| async { "old file" })
                .post("/save", seen)
        }

        fn app(mode: TrailingSlash) -> App<()> {
            routes(
                App::new().with(
                    trailing_slashes(mode)
                        .skip_files(true)
                        .exclude_prefix("/api"),
                ),
            )
            .get("/api/list", seen)
            .get("/feed.xml", seen)
            .get("/docs/health", seen)
            .mount_app(
                "/docs",
                routes(App::new()).not_found(|_ctx| async { "docs 404" }),
            )
        }

        fn with_files(app: App<()>) -> App<()> {
            app.fs_routes(
                FsRouter::default().route(FsRoute::new("/*rest").get(|_ctx| async { "file" })),
            )
        }

        async fn produce() -> Report {
            let always = [
                ("/about", "200 /about/ -"),
                ("/about/?q=1", "200 /about/?q=1 -"),
                ("/legal", "200 /legal/ -"),
                ("/users/7", "200 /users/7/ 7"),
                ("/users/me", "200 myself"),
                ("/n/42", "200 /n/42/ -"),
                ("/save", "405 "),
                ("/files/a/b", "200 /files/a/b/ a/b"),
                ("/files/new", "200 new file"),
                ("/files/old", "200 old file"),
                ("/docs", "200 home"),
                ("/docs/about", "200 /about/ -"),
                ("/docs/health", "200 /docs/health/ -"),
                ("/docs/none", "200 docs 404"),
                ("/api/list", "200 /api/list -"),
                ("/feed.xml", "200 /feed.xml -"),
            ];
            let never = [
                ("/about/", "200 /about -"),
                ("/legal/?q=1", "200 /legal?q=1 -"),
                ("/users/7/", "200 /users/7 7"),
                ("/users/me/", "200 myself"),
                ("/docs/", "200 home"),
                ("/files/a/b/", "200 /files/a/b a/b"),
                ("/files/new/", "200 new file"),
                ("/files/old/", "200 old file"),
                ("/docs/legal/", "200 /legal -"),
                ("/docs/health/", "200 /docs/health -"),
            ];
            let mut cases = Vec::new();
            for (mode, paths) in [
                (TrailingSlash::Always, &always[..]),
                (TrailingSlash::Never, &never[..]),
            ] {
                for (path, expected) in paths {
                    let got = visit(app(mode), Method::GET, path).await;
                    cases.push((*path, (*expected).to_owned(), got));
                    let got = visit(with_files(app(mode)), Method::GET, path).await;
                    cases.push((*path, (*expected).to_owned(), got));
                }
            }
            let based = || app(TrailingSlash::Always).base_path("/v1");
            let nested = || {
                let site = App::<()>::new().with(trailing_slashes(TrailingSlash::Always));
                site.mount_app("/a", App::<()>::new().mount_app("/b", routes(App::new())))
            };
            let both = || {
                let app = App::<()>::new().with(trailing_slashes(TrailingSlash::Always));
                app.get("/x", |_ctx| async { "bare" })
                    .get("/x/", |_ctx| async { "slash" })
            };
            for (path, expected, app) in [
                ("/v1/about", "200 /about/ -", based()),
                ("/a/b/about", "200 /about/ -", nested()),
                ("/x", "200 slash", both()),
                ("/api/list/", "404 not found", app(TrailingSlash::Always)),
                ("/about//", "404 not found", app(TrailingSlash::Always)),
                ("/legal//", "404 not found", app(TrailingSlash::Always)),
                ("/feed.xml/", "404 not found", app(TrailingSlash::Always)),
                ("/about/", "404 not found", routes(App::new())),
                ("/about/", "200 file", with_files(routes(App::new()))),
            ] {
                let got = visit(app, Method::GET, path).await;
                cases.push((path, expected.to_owned(), got));
            }
            let posted = visit(app(TrailingSlash::Always), Method::POST, "/save").await;
            cases.push(("POST /save", "200 /save/ -".to_owned(), posted));
            Report { cases }
        }

        fn assert_report(Report { cases }: Report) -> Result<(), String> {
            for (path, expected, got) in cases {
                if got != expected {
                    return Err(format!("{path}: expected {expected:?}, got {got:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
