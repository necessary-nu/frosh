#![cfg(not(target_arch = "wasm32"))]

use frosh::poem::Response;
use frosh::poem::http::header;
use frosh::prelude::*;

// [spec:frosh:req:routing.route-exports/test]
#[tokio::test]
async fn head_patch_and_config_reach_a_route() -> Result<(), String> {
    struct Report {
        head: Option<String>,
        patches: [String; 2],
        allow: Option<String>,
        bare: String,
        unwrapped: String,
    }

    async fn produce() -> Report {
        let route = |config| {
            FsRoute::new("/post")
                .with_config(config)
                .with_layout(|inner| format!("<layout>{inner}</layout>"))
                .with_rsx_app_wrapper(|_ctx, children| rsx! { section { {children} } })
                .get(|ctx| async move { ctx.render(rsx! { "post" }) })
                .head(|_ctx| async { Response::builder().header("x-handler", "head").finish() })
                .patch(|_ctx| async { "patched" })
        };
        let app = |config| {
            App::<()>::new()
                .layout(|inner| format!("<outer>{inner}</outer>"))
                .patch("/registered", |_ctx| async { "patched" })
                .fs_routes(FsRouter::default().route(route(config)))
                .test_client()
        };
        let bare = app(RouteConfig {
            skip_app_wrapper: true,
            skip_inherited_layouts: true,
            ..RouteConfig::default()
        });
        let unwrapped = app(RouteConfig {
            skip_app_wrapper: true,
            ..RouteConfig::default()
        });
        let text = async |request: frosh::poem::test::TestRequestBuilder<'_, _>| {
            let answer = request.send().await.0;
            answer.into_body().into_string().await.unwrap_or_default()
        };
        let head = bare.head("/post").send().await.0;
        let refused = bare.delete("/post").send().await.0;
        Report {
            head: head.header("x-handler").map(ToOwned::to_owned),
            patches: [
                text(bare.patch("/post")).await,
                text(bare.patch("/registered")).await,
            ],
            allow: refused.header(header::ALLOW).map(ToOwned::to_owned),
            bare: text(bare.get("/post")).await,
            unwrapped: text(unwrapped.get("/post")).await,
        }
    }

    fn assert_report(
        Report {
            head,
            patches,
            allow,
            bare,
            unwrapped,
        }: Report,
    ) -> Result<(), String> {
        if head.as_deref() != Some("head") || patches != ["patched", "patched"] {
            return Err(format!("a handler was not called: {head:?} {patches:?}"));
        }
        if allow.as_deref() != Some("GET, HEAD, PATCH") {
            return Err(format!("expected every method to be listed: {allow:?}"));
        }
        if bare.contains("<layout>") || bare.contains("<outer>") || bare.contains("<section>") {
            return Err(format!("the route opted out of every wrapper: {bare}"));
        }
        if !unwrapped.contains("<outer><layout>post</layout></outer>") {
            return Err(format!(
                "only the app wrapper was opted out of: {unwrapped}"
            ));
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:routing.catch-all-suffix/test]
#[tokio::test]
async fn segments_after_a_catch_all_match() -> Result<(), String> {
    struct Report {
        answers: Vec<(&'static str, String)>,
    }

    async fn produce() -> Report {
        let patterns = [
            "/docs/*path",
            "/docs/*path/edit",
            "/docs/*path/history/:revision",
            "/wiki/*page/edit",
            "/files/*path/raw/:name?",
            "/diff/*from/to/*into",
        ];
        let router = patterns
            .into_iter()
            .fold(FsRouter::default(), |router, pattern| {
                router.route(FsRoute::new(pattern).get(move |ctx| async move {
                    let named = |name| ctx.param(name).unwrap_or("-").to_owned();
                    let names = ["path", "page", "revision", "name", "from", "into"];
                    format!("{pattern} {}", names.map(named).join(" "))
                }))
            });
        let client = App::<()>::new().fs_routes(router).test_client();
        let mut answers = Vec::new();
        for path in [
            "/docs/a/b",
            "/docs/a/b/edit",
            "/docs/edit",
            "/docs/edit/edit",
            "/docs/a/history/7",
            "/wiki/a/b",
            "/wiki/edit",
            "/files/a/raw",
            "/files/a/raw/b",
            "/diff/a/to/b/to/c",
        ] {
            let answer = client.get(path).send().await.0;
            answers.push((path, answer.into_body().into_string().await.unwrap()));
        }
        Report { answers }
    }

    fn assert_report(Report { answers }: Report) -> Result<(), String> {
        let expected = [
            "/docs/*path a/b - - - - -",
            "/docs/*path/edit a/b - - - - -",
            "/docs/*path edit - - - - -",
            "/docs/*path/edit edit - - - - -",
            "/docs/*path/history/:revision a - 7 - - -",
            "not found",
            "not found",
            "/files/*path/raw/:name? a - - - - -",
            "/files/*path/raw/:name? a - - b - -",
            "/diff/*from/to/*into - - - - a b/to/c",
        ];
        for ((path, body), expected) in answers.iter().zip(expected) {
            if body != expected {
                return Err(format!("{path}: expected {expected:?}, got {body:?}"));
            }
        }
        Ok(())
    }

    assert_report(produce().await)
}
