use std::borrow::Cow;

/// On a request whose path `trailing_slashes` has settled. Its trailing slash
/// follows from the mode, not from how the route was registered, so it does not
/// count when the path is matched.
#[derive(Clone, Copy)]
pub(crate) struct EitherSlash;

/// The same path with its trailing slash removed, or one added. `/about//` has
/// no other form: it ends in an empty segment, and middleware that knows
/// `/about/` would not recognise it.
pub(crate) fn other_form(path: &str) -> Option<Cow<'_, str>> {
    match path.strip_suffix('/') {
        Some(bare) if bare.is_empty() || bare.ends_with('/') => None,
        Some(bare) => Some(Cow::Borrowed(bare)),
        None => Some(Cow::Owned(format!("{path}/"))),
    }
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
