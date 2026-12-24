use std::sync::Arc;

use poem::Request;

use crate::request_path::{below, normalized};

/// Written as request paths spell it and without a slash at its end, so that an
/// app at the root has an empty one.
///
/// As an extension of a request, that of the app whose middleware it is in. The
/// path of the request still starts with it there.
#[derive(Clone, Debug, Default)]
pub(crate) struct BasePath(Arc<str>);

impl BasePath {
    pub(crate) fn new(prefix: &str) -> Self {
        let segments = prefix.trim().split('/').filter(|name| !name.is_empty());
        Self(
            segments
                .map(|name| format!("/{}", normalized(name)))
                .collect::<String>()
                .into(),
        )
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The path that a request names within its app, or `None` outside of it.
    // [spec:frosh:req:app.base-path+1]
    pub(crate) fn path_in_app(req: &Request) -> Option<&str> {
        let path = req.uri().path();
        match req.extensions().get::<Self>() {
            Some(base) => below(path, &base.0),
            None => Some(path),
        }
    }

    /// What follows the base path in the path of a URL, whose author may have
    /// left out escapes.
    pub(crate) fn strip<'a>(&self, pathname: &'a str) -> Option<&'a str> {
        let depth = self.0.matches('/').count();
        let slash = pathname.match_indices('/').nth(depth);
        let (start, rest) = pathname.split_at(slash.map_or(pathname.len(), |(at, _)| at));
        (normalized(start) == *self.0).then_some(rest)
    }

    /// Puts the base path in front of a URL of this site, unless it is there.
    // [spec:frosh:req:app.base-path+1]
    pub(crate) fn add_to(&self, url: &str) -> String {
        let pathname = url.split(['?', '#']).next().unwrap_or_default();
        let is_rooted = url.starts_with('/') && !url.starts_with("//");
        if is_rooted && self.strip(pathname).is_none() {
            format!("{}{url}", self.0)
        } else {
            url.to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use dioxus::prelude::*;
    use frosh_core::{Head, JsIsland};
    use poem::http::StatusCode;

    use crate::{
        App, AssetManifest, ClientBootConfig, Context, EmbeddedAssets, FsRoute, FsRouter,
        IntoRouteResult, SharedMiddleware, asset, content_hash, middleware_fn, static_files,
    };

    /// Writes `h1` for the hash of an empty file.
    async fn visit(app: App<()>, paths: &[&'static str]) -> Vec<(&'static str, String)> {
        let client = app.test_client();
        let mut answers = Vec::new();
        for path in paths {
            let response = client.get(*path).send().await.0;
            let status = response.status().as_u16();
            let seen = response.header("x-seen").unwrap_or("-").to_owned();
            let body = response.into_body().into_string().await.unwrap();
            let body = body.replace(&content_hash(b""), "h1");
            answers.push((*path, format!("{status} {seen} {body}")));
        }
        answers
    }

    /// Adds the path that it sees to the response.
    fn notes_path() -> SharedMiddleware<()> {
        middleware_fn(|ctx: Context<()>| async move {
            let path = ctx.url().path().to_owned();
            let mut response = ctx.next().await?;
            let seen = response
                .header("x-seen")
                .map(|inner| format!("{path},{inner}"));
            let seen = seen.unwrap_or(path).parse().unwrap();
            response.headers_mut().insert("x-seen", seen);
            Ok::<_, poem::Error>(response)
        })
    }

    // [spec:frosh:req:app.base-path+1/test]
    #[tokio::test]
    async fn nothing_answers_outside_the_base_path() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, String)>,
            unset: Vec<(&'static str, String)>,
        }

        async fn produce() -> Report {
            let dir = std::env::temp_dir().join(format!("frosh-base-path-{}", std::process::id()));
            for file in ["a.txt", "app/b.txt"] {
                let path = dir.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, file).unwrap();
            }
            let files =
                |dir: &PathBuf| -> SharedMiddleware<()> { std::sync::Arc::new(static_files(dir)) };
            let app = || {
                let shop = App::<()>::new()
                    .base_path("/v1")
                    .with(crate::MiddlewareGroup::new([notes_path(), files(&dir)]))
                    .not_found(|_ctx| async { (StatusCode::NOT_FOUND, "shop 404") })
                    .get("/cart", |_ctx| async { "cart" });
                let file_page = |pattern| FsRoute::<()>::new(pattern).get(|_ctx| async { "page" });
                App::<()>::new()
                    .with(crate::MiddlewareGroup::new([notes_path(), files(&dir)]))
                    .not_found(|_ctx| async { (StatusCode::NOT_FOUND, "app 404") })
                    .get("/", |_ctx| async { "home" })
                    .get("/hello", |ctx| async move { ctx.url().to_string() })
                    .mount_app("/shop", shop)
                    .fs_routes(
                        FsRouter::default()
                            .route(file_page("/shop/help"))
                            .route(file_page("/app/*path").with_middlewares(files(&dir))),
                    )
            };
            let paths = [
                "/",
                "/a.txt",
                "/hello",
                "/application",
                "/app%2Fhello",
                "//app/hello",
                "/app",
                "/app/",
                "/app/a.txt",
                "/%61pp/hello?q=1",
                "/app/missing",
                "/app/app/b.txt",
                "/app/app/a.txt",
                "/app/shop/v1/cart",
                "/app/shop/v1/a.txt",
                "/app/shop/v1/nope",
                "/app/shop/a.txt",
                "/app/shop/help",
                "/app/shop/nope",
                "/shop/v1/cart",
            ];
            let report = Report {
                answers: visit(app().base_path("/app/"), &paths).await,
                unset: visit(
                    app().base_path("/"),
                    &["/a.txt", "/hello", "/shop/v1/a.txt"],
                )
                .await,
            };
            std::fs::remove_dir_all(&dir).unwrap();
            report
        }

        fn assert_report(Report { answers, unset }: Report) -> Result<(), String> {
            for (path, answer) in answers {
                let expected = match path {
                    "/app" => "200 /app home",
                    "/app/" => "200 /app/ home",
                    "/app/a.txt" => "200 /app/a.txt a.txt",
                    "/%61pp/hello?q=1" => "200 /app/hello /hello?q=1",
                    "/app/missing" => "404 /app/missing app 404",
                    "/app/app/b.txt" => "200 /app/app/b.txt app/b.txt",
                    "/app/app/a.txt" => "200 /app/app/a.txt page",
                    "/app/shop/v1/cart" => "200 /app/shop/v1/cart,/v1/cart cart",
                    "/app/shop/v1/a.txt" => "200 /app/shop/v1/a.txt,/v1/a.txt a.txt",
                    "/app/shop/v1/nope" => "404 /app/shop/v1/nope,/v1/nope shop 404",
                    "/app/shop/a.txt" => "404 /app/shop/a.txt app 404",
                    "/app/shop/help" => "200 /app/shop/help page",
                    "/app/shop/nope" => "404 /app/shop/nope app 404",
                    _ => "404 - not found",
                };
                if answer != expected {
                    return Err(format!("{path}: expected {expected:?}, got {answer:?}"));
                }
            }
            let expected = [
                ("/a.txt", "200 /a.txt a.txt"),
                ("/hello", "200 /hello /hello"),
                ("/shop/v1/a.txt", "200 /shop/v1/a.txt,/v1/a.txt a.txt"),
            ];
            if unset != expected.map(|(path, answer)| (path, answer.to_owned())) {
                return Err(format!("without a base path: {unset:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[component]
    fn AssetPage(helper_url: String) -> Element {
        let styles = asset("/styles.css");
        rsx! {
            Head { link { rel: "stylesheet", href: styles } }
            nav { "f-client-nav": "true", "{helper_url}" }
            img { id: "page", src: "/app/logo.png" }
            img { id: "outside", src: "/logo.png" }
            img { id: "relative", src: "logo.png" }
            img { id: "set", srcset: "/app/logo.png 1x, /logo.png 2x" }
            JsIsland { module: "Chart" }
        }
    }

    // [spec:frosh:req:app.base-path+1/test]
    #[tokio::test]
    async fn asset_urls_start_with_the_base_path() -> Result<(), String> {
        struct Report {
            helper: Vec<(&'static str, String)>,
            escaped: [String; 3],
            below: Vec<(&'static str, String)>,
            slash: Vec<(&'static str, String)>,
            unset: Vec<(&'static str, String)>,
        }

        const FILES: [&str; 6] = [
            "styles.css",
            "logo.png",
            "_frosh/runtime.js",
            "_frosh/client.js",
            "_frosh/client_bg.wasm",
            "_frosh/js/Chart.js",
        ];

        fn manifest() -> AssetManifest {
            let files = FILES
                .into_iter()
                .fold(EmbeddedAssets::default(), |files, file| {
                    files.insert(file, b"")
                });
            AssetManifest::from_embedded(&files)
        }

        fn manifest_of_dir() -> AssetManifest {
            let dir = std::env::temp_dir().join(format!("frosh-asset-urls-{}", std::process::id()));
            std::fs::create_dir_all(dir.join("_frosh/js")).unwrap();
            for file in FILES {
                std::fs::write(dir.join(file), "").unwrap();
            }
            let manifest = AssetManifest::from_dir(&dir).unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
            manifest
        }

        /// The page in the app itself and in apps mounted on it: one with files of its
        /// own, and one that only has scripts of its own.
        fn pages(app: App<()>) -> App<()> {
            async fn page(ctx: Context<()>) -> poem::Result<poem::Response> {
                let helper_url = ctx.asset("/logo.png");
                ctx.render(rsx! { AssetPage { helper_url } })
                    .into_route_result()
            }
            let document = |app: App<()>| {
                app.app_wrapper(|inner| format!("<html><head></head><body>{inner}</body></html>"))
                    .get("/page", page)
            };
            let boot = ClientBootConfig::from_manifest(&manifest()).unwrap();
            document(
                app.asset_manifest(manifest_of_dir())
                    .client_boot(boot.clone()),
            )
            .mount_app("/files", document(App::new().asset_manifest(manifest())))
            .mount_app("/scripts", document(App::new().client_boot(boot)))
        }

        async fn ask_helper(base_path: &str, url: &str) -> String {
            let asked = url.to_owned();
            let app = App::<()>::new()
                .asset_manifest(manifest())
                .get("/", move |ctx| {
                    let written = match asked.contains(' ') {
                        true => ctx.asset_srcset(&asked),
                        false => ctx.asset(&asked),
                    };
                    async { written }
                });
            let client = app.base_path(base_path).test_client();
            let response = client.get(base_path).send().await.0;
            let written = response.into_body().into_string().await.unwrap();
            written.replace(&content_hash(b""), "h1")
        }

        async fn produce() -> Report {
            let urls = [
                "/styles.css",
                "/app/styles.css",
                "/styles.css?x=1#top",
                "/missing.css",
                "/app/missing.css",
                "/application.css",
                "logo.png",
                "https://cdn.example/a.css",
                "//cdn.example/a.css",
                "data:,x",
                "/styles.css?__frosh=h1",
                "/logo.png 1x, /app/logo.png 2x, https://cdn.example/a.png 3x",
                "",
                "#top",
            ];
            let mut helper = Vec::new();
            for url in urls {
                helper.push((url, ask_helper("/app", url).await));
            }
            Report {
                helper,
                escaped: [
                    ask_helper("/bær", "/logo.png").await,
                    ask_helper("/bær", "/bær/logo.png").await,
                    ask_helper("/bær", "/b%c3%a6r/missing.png").await,
                ],
                below: visit(
                    pages(App::new().base_path("/app")),
                    &["/app/page", "/app/files/page", "/app/scripts/page"],
                )
                .await,
                slash: visit(pages(App::new().base_path("/")), &["/page", "/files/page"]).await,
                unset: visit(pages(App::new()), &["/page", "/files/page"]).await,
            }
        }

        fn assert_report(
            Report {
                helper,
                escaped,
                below,
                slash,
                unset,
            }: Report,
        ) -> Result<(), String> {
            for (url, written) in helper {
                let expected = match url {
                    "/styles.css" | "/app/styles.css" => "/app/styles.css?__frosh=h1",
                    "/styles.css?x=1#top" => "/app/styles.css?x=1&__frosh=h1#top",
                    "/missing.css" => "/app/missing.css",
                    "/application.css" => "/app/application.css",
                    "logo.png" => "logo.png?__frosh=h1",
                    "/logo.png 1x, /app/logo.png 2x, https://cdn.example/a.png 3x" => {
                        "/app/logo.png?__frosh=h1 1x, /app/logo.png?__frosh=h1 2x, \
                         https://cdn.example/a.png 3x"
                    }
                    unchanged => unchanged,
                };
                if written != expected {
                    return Err(format!(
                        "asset({url:?}): expected {expected:?}, got {written:?}"
                    ));
                }
            }
            let expected = [
                "/b%C3%A6r/logo.png?__frosh=h1",
                "/bær/logo.png?__frosh=h1",
                "/b%c3%a6r/missing.png",
            ];
            if escaped != expected {
                return Err(format!("under a path with escapes: {escaped:?}"));
            }
            for (path, page) in &below {
                let locked = r#"id="page" src="/app/logo.png?__frosh=h1""#;
                for part in [
                    r#"href="/app/styles.css?__frosh=h1""#,
                    ">/app/logo.png?__frosh=h1<",
                    locked,
                    r#"id="outside" src="/logo.png""#,
                    r#"id="relative" src="logo.png?__frosh=h1""#,
                    r#"srcset="/app/logo.png?__frosh=h1 1x, /logo.png 2x""#,
                    r#"modulepreload" href="/app/_frosh/runtime.js?__frosh=h1""#,
                    r#"from"/app/_frosh/runtime.js?__frosh=h1""#,
                    r#"{"Chart":"/app/_frosh/js/Chart.js?__frosh=h1"}"#,
                    r#"import("/app/_frosh/client.js?__frosh=h1")"#,
                    r#"module_or_path:"/app/_frosh/client_bg.wasm?__frosh=h1""#,
                ] {
                    if !page.contains(part) {
                        return Err(format!("{path} lacks {part}: {page}"));
                    }
                }
                if page.contains("/app/app") || page.contains("\"/_frosh") {
                    return Err(format!("{path} doubles or lacks a prefix: {page}"));
                }
            }
            if slash != unset || unset.iter().any(|(_, page)| page.contains("/app/_frosh")) {
                return Err(format!("`/` is no base path: {slash:?} {unset:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
