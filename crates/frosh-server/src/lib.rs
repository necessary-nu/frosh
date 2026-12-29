pub mod active_links;
mod app;
pub mod assets;
mod base_path;
mod boot;
mod byte_range;
mod chain;
mod client_build;
mod compression;
mod context;
mod dev;
mod disk_files;
mod dispatch;
mod either_slash;
mod error;
pub mod fingerprint;
mod fs_routes;
mod info;
mod island_preloads;
pub mod js_bridge;
mod layout;
mod layout_export;
// [spec:frosh:req:ssr.markdown.optional+1]
#[cfg(feature = "markdown")]
pub mod markdown;
mod middleware_list;
mod origin;
pub mod otel;
mod panics;
mod partial_redirects;
mod registered;
mod request_path;
mod robots;
mod route_name;
mod route_pattern;
mod runtime_js;
pub mod security;
mod sitemap;
pub mod ssr;
#[cfg(test)]
mod static_paths;
pub mod streaming;
pub mod ws;

pub use active_links::mark_active_links;
pub use app::App;
pub use assets::{
    EmbeddedAsset, EmbeddedAssets, StaticFilesMiddleware, content_hash, mime_from_path,
    static_files, static_files_embedded,
};
#[doc(hidden)]
pub use boot::CLIENT_NAME;
pub use client_build::{island_files, source_fingerprint};
pub use compression::{ContentEncoding, accepted_encodings, is_compressible_content_type};
pub use context::{
    Context, ErrorHandler, FallibleResponse, Handler, IntoRouteResult, Middleware, Next,
    PageRenderer, PlainResponse, RouteResult,
};
pub use dev::PAGE_VERSION_FILE_ENV;
pub use error::{HttpError, MethodNotAllowedError, NotFoundError};
pub use fingerprint::{AssetManifest, asset, asset_srcset, rewrite_img_locks, with_asset_manifest};
pub use frosh_core::CsrfInput;
pub use fs_routes::{FromParams, FsRoute, FsRouter};
pub use info::ConnectionInfo;
pub use js_bridge::{
    BRIDGE_WORKER_JS, JsBridge, JsBridgeConfig, JsBridgeError, JsRenderFramework, JsRuntime,
    resolve_js_runtime,
};
pub use layout::{LayoutChain, LayoutFn, RouteConfig, RsxLayoutChain, RsxLayoutFn};
pub use layout_export::{HtmlLayout, LayoutExport, RsxLayout};
// [spec:frosh:req:ssr.markdown.optional+1]
#[cfg(feature = "markdown")]
pub use markdawn;
#[cfg(feature = "markdown")]
pub use markdown::{
    MarkdownError, MarkdownOptions, ParsedMarkdown, TocEntry, extract_toc, parse_frontmatter,
    parse_markdown, render_markdown_element, render_markdown_html, slugify_heading,
    split_frontmatter,
};
pub use middleware_list::{IntoMiddlewareStack, MiddlewareGroup, SharedMiddleware, middleware_fn};
pub use otel::{
    OtelConfig, OtelMiddleware, SpanRecord, TraceContext, TraceSampler, opentelemetry,
    opentelemetry_with,
};
pub use poem;
pub use robots::{Robots, RobotsRules};
pub use runtime_js::client_runtime_js;
pub use security::{
    CorsConfig, CspConfig, CspNonce, CsrfConfig, CsrfToken, IpFilterConfig, IpNet, TrailingSlash,
    cors, csp, csrf, ip_filter, trailing_slashes,
};
pub use sitemap::{IntoSitemapPaths, Sitemap};
pub use ssr::{ClientBootConfig, RenderOptions, render_element, render_page_response};
pub use streaming::{SuspenseCollector, render_async_page, render_streaming_response};
pub use ws::{SinkExt, StreamExt, WebSocket, WebSocketStream, WsLimits, WsMessage};

#[cfg(test)]
mod tests {
    use poem::Response;
    use poem::http::{HeaderValue, StatusCode, header};

    use crate::{App, RouteConfig};

    // [spec:frosh:def:app.builder/test]
    // [spec:frosh:req:app.method-routing/test]
    #[tokio::test]
    async fn method_routing_head_fallback_and_405() {
        let client = App::<()>::new()
            .get("/items", |_ctx| async {
                Response::builder()
                    .status(StatusCode::OK)
                    .header("x-source", "get")
                    .body("item-list")
            })
            .post("/items", |_ctx| async { "created" })
            .put("/items", |_ctx| async { "updated" })
            .delete("/items", |_ctx| async { "deleted" })
            .head("/explicit-head", |_ctx| async {
                Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .header("x-source", "explicit-head")
                    .finish()
            })
            .all("/any", |ctx| async move { ctx.req().method().to_string() })
            .test_client();

        let res = client.get("/items").send().await;
        res.assert_status_is_ok();
        res.assert_text("item-list").await;

        let res = client.post("/items").send().await;
        res.assert_status_is_ok();
        res.assert_text("created").await;

        let res = client.put("/items").send().await;
        res.assert_status_is_ok();
        res.assert_text("updated").await;

        let res = client.delete("/items").send().await;
        res.assert_status_is_ok();
        res.assert_text("deleted").await;

        let res = client.head("/items").send().await;
        res.assert_status_is_ok();
        res.assert_header("x-source", "get");
        res.assert_text("").await;

        let res = client.head("/explicit-head").send().await;
        res.assert_status(StatusCode::NO_CONTENT);
        res.assert_header("x-source", "explicit-head");

        let res = client.patch("/items").send().await;
        res.assert_status(StatusCode::METHOD_NOT_ALLOWED);
        res.assert_header("allow", "GET, HEAD, POST, PUT, DELETE");

        let res = client.patch("/any").send().await;
        res.assert_status_is_ok();
        res.assert_text("PATCH").await;
    }

    // [spec:frosh:req:app.middleware-chain/test]
    #[tokio::test]
    async fn middleware_chain_order_and_short_circuit() {
        #[derive(Clone, Default)]
        struct ReqState {
            log: Vec<&'static str>,
        }

        let client = App::<ReqState>::new()
            .use_middleware(|mut ctx| async move {
                if ctx.url().path() == "/blocked" {
                    return Ok(Response::builder()
                        .status(StatusCode::UNAUTHORIZED)
                        .body("blocked"));
                }
                ctx.state_mut().log.push("mw1-before");
                let mut res = ctx.next().await?;
                res.headers_mut()
                    .insert("x-mw1", HeaderValue::from_static("after"));
                Ok(res)
            })
            .use_middleware(|mut ctx| async move {
                ctx.state_mut().log.push("mw2-before");
                let mut res = ctx.next().await?;
                res.headers_mut()
                    .insert("x-mw2", HeaderValue::from_static("after"));
                Ok(res)
            })
            .get("/trace", |ctx| async move { ctx.state().log.join(",") })
            .get("/blocked", |_ctx| async { "unreachable" })
            .test_client();

        let res = client.get("/trace").send().await;
        res.assert_status_is_ok();
        res.assert_header("x-mw1", "after");
        res.assert_header("x-mw2", "after");
        res.assert_text("mw1-before,mw2-before").await;

        let res = client.get("/blocked").send().await;
        res.assert_status(StatusCode::UNAUTHORIZED);
        res.assert_header_is_not_exist("x-mw2");
        res.assert_text("blocked").await;
    }

    // [spec:frosh:req:app.redirect-safety+1/test]
    #[tokio::test]
    async fn redirect_location_and_open_redirect_guard() {
        let client = App::<()>::new()
            .get("/normal", |ctx| async move {
                ctx.redirect("/dashboard", StatusCode::FOUND)
            })
            .get("/evil", |ctx| async move {
                ctx.redirect("//evil.example/phish", StatusCode::SEE_OTHER)
            })
            .get("/triple", |ctx| async move {
                ctx.redirect("///evil.example", StatusCode::TEMPORARY_REDIRECT)
            })
            .test_client();

        let res = client.get("/normal").send().await;
        res.assert_status(StatusCode::FOUND);
        res.assert_header(header::LOCATION, "/dashboard");

        let res = client.get("/evil").send().await;
        res.assert_status(StatusCode::SEE_OTHER);
        res.assert_header(header::LOCATION, "/");

        let res = client.get("/triple").send().await;
        res.assert_status(StatusCode::TEMPORARY_REDIRECT);
        res.assert_header(header::LOCATION, "/");
    }

    // [spec:frosh:req:app.base-path+1/test]
    #[tokio::test]
    async fn base_path_prefixes_routes_and_rejects_outside() {
        let sub = App::<()>::new().get("/stats", |_ctx| async { "stats" });
        let client = App::<()>::new()
            .base_path("/portal/")
            .get("/home", |_ctx| async { "home" })
            .mount_app("/admin", sub)
            .test_client();

        let res = client.get("/portal/home").send().await;
        res.assert_status_is_ok();
        res.assert_text("home").await;

        let res = client.get("/portal/admin/stats").send().await;
        res.assert_status_is_ok();
        res.assert_text("stats").await;

        let res = client.get("/home").send().await;
        res.assert_status(StatusCode::NOT_FOUND);
    }

    // [spec:frosh:req:app.trust-proxy+2/test]
    #[tokio::test]
    async fn trust_proxy_controls_forwarded_header_resolution() {
        let untrusted = App::<()>::new()
            .get("/info", |ctx| async move {
                format!("{:?}|{}", ctx.info().remote_addr, ctx.info().scheme)
            })
            .test_client();

        let res = untrusted
            .get("/info")
            .header("x-forwarded-for", "203.0.113.10, 10.0.0.1")
            .header("x-forwarded-proto", "https")
            .send()
            .await;
        res.assert_status_is_ok();
        res.assert_text("None|http").await;

        let trusted = App::<()>::new()
            .trust_proxy(true)
            .get("/info", |ctx| async move {
                format!("{:?}|{}", ctx.info().remote_addr, ctx.info().scheme)
            })
            .test_client();

        let res = trusted
            .get("/info")
            .header("x-forwarded-for", "203.0.113.10, 10.0.0.1")
            .header("x-forwarded-proto", "https")
            .send()
            .await;
        res.assert_status_is_ok();
        res.assert_text("Some(\"203.0.113.10\")|https").await;

        let res = trusted
            .get("/info")
            .header("forwarded", "for=\"[2001:db8::1]:443\";proto=https")
            .send()
            .await;
        res.assert_status_is_ok();
        res.assert_text("Some(\"2001:db8::1\")|https").await;
    }

    // [spec:frosh:req:app.mount-app/test]
    #[tokio::test]
    async fn mount_app_runs_parent_middleware_and_isolates_subapp() {
        let sub = App::<()>::new()
            .app_wrapper(|inner| format!("<sub-app>{inner}</sub-app>"))
            .use_middleware(|ctx| async move {
                let mut res = ctx.next().await?;
                res.headers_mut()
                    .insert("x-sub", HeaderValue::from_static("yes"));
                Ok(res)
            })
            .on_error(|_ctx, err| async move {
                Response::builder().status(err.status()).body("sub-error")
            })
            .get("/page", |ctx| async move { ctx.render_html("sub-body") })
            .get("/boom", |_ctx| async {
                Err::<String, poem::Error>(poem::Error::from_status(StatusCode::BAD_GATEWAY))
            });

        let client = App::<()>::new()
            .app_wrapper(|inner| format!("<root-app>{inner}</root-app>"))
            .use_middleware(|ctx| async move {
                let mut res = ctx.next().await?;
                res.headers_mut()
                    .insert("x-parent", HeaderValue::from_static("yes"));
                Ok(res)
            })
            .mount_app("/sub", sub)
            .get("/root", |ctx| async move { ctx.render_html("root-body") })
            .test_client();

        let res = client.get("/sub/page").send().await;
        res.assert_status_is_ok();
        res.assert_header("x-parent", "yes");
        res.assert_header("x-sub", "yes");
        res.assert_text("<sub-app>sub-body</sub-app>").await;

        let res = client.get("/sub/boom").send().await;
        res.assert_status(StatusCode::BAD_GATEWAY);
        res.assert_header("x-parent", "yes");
        res.assert_text("sub-error").await;

        let res = client.get("/root").send().await;
        res.assert_status_is_ok();
        res.assert_header_is_not_exist("x-sub");
        res.assert_text("<root-app>root-body</root-app>").await;
    }

    // [spec:frosh:req:app.error-and-not-found+1/test]
    #[tokio::test]
    async fn error_and_not_found_hooks_intercept_failures() {
        let client = App::<()>::new()
            .not_found(|ctx| async move {
                Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(format!("missing:{}", ctx.url().path()))
            })
            .on_error(|_ctx, err| async move {
                Response::builder()
                    .status(err.status())
                    .body(format!("err:{}", err.status().as_u16()))
            })
            .get("/fail", |_ctx| async {
                Err::<String, poem::Error>(poem::Error::from_status(
                    StatusCode::INTERNAL_SERVER_ERROR,
                ))
            })
            .test_client();

        let res = client.get("/nope").send().await;
        res.assert_status(StatusCode::NOT_FOUND);
        res.assert_text("missing:/nope").await;

        let res = client.get("/fail").send().await;
        res.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
        res.assert_text("err:500").await;
    }

    // [spec:frosh:sem:app.layout-hooks/test]
    #[tokio::test]
    async fn layout_hooks_wrap_order_and_opt_outs() {
        let client = App::<()>::new()
            .app_wrapper(|inner| format!("<html>{inner}</html>"))
            .layout(|inner| format!("<outer>{inner}</outer>"))
            .layout(|inner| format!("<inner>{inner}</inner>"))
            .get("/full", |ctx| async move { ctx.render_html("page") })
            .get("/no-layouts", |ctx| async move {
                ctx.render_html_with(
                    "page",
                    &RouteConfig {
                        skip_inherited_layouts: true,
                        ..RouteConfig::default()
                    },
                )
            })
            .get("/bare", |ctx| async move {
                ctx.render_html_with(
                    "page",
                    &RouteConfig {
                        skip_inherited_layouts: true,
                        skip_app_wrapper: true,
                        ..RouteConfig::default()
                    },
                )
            })
            .test_client();

        let res = client.get("/full").send().await;
        res.assert_status_is_ok();
        res.assert_text("<html><outer><inner>page</inner></outer></html>")
            .await;

        let res = client.get("/no-layouts").send().await;
        res.assert_status_is_ok();
        res.assert_text("<html>page</html>").await;

        let res = client.get("/bare").send().await;
        res.assert_status_is_ok();
        res.assert_text("page").await;
    }

    #[test]
    fn redirect_guard_blocks_backslash_and_scheme_bypasses() -> Result<(), String> {
        struct Report {
            backslash: String,
            leading_backslash: String,
            leading_space: String,
            javascript: String,
            control_char: String,
            safe_path: String,
        }

        fn produce() -> Report {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let client = App::<()>::new()
                    .get("/bs", |ctx| async move {
                        ctx.redirect("/\\evil.example", StatusCode::FOUND)
                    })
                    .get("/lbs", |ctx| async move {
                        ctx.redirect("\\/evil.example", StatusCode::FOUND)
                    })
                    .get("/sp", |ctx| async move {
                        ctx.redirect(" //evil.example", StatusCode::FOUND)
                    })
                    .get("/js", |ctx| async move {
                        ctx.redirect("JaVaScRiPt:alert(1)", StatusCode::FOUND)
                    })
                    .get("/ctl", |ctx| async move {
                        ctx.redirect("/ok\r\nX-Injected: 1", StatusCode::FOUND)
                    })
                    .get("/ok", |ctx| async move {
                        ctx.redirect("/users/a:b", StatusCode::FOUND)
                    })
                    .test_client();

                let loc = |res: poem::test::TestResponse| {
                    res.0
                        .headers()
                        .get(header::LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_owned()
                };

                Report {
                    backslash: loc(client.get("/bs").send().await),
                    leading_backslash: loc(client.get("/lbs").send().await),
                    leading_space: loc(client.get("/sp").send().await),
                    javascript: loc(client.get("/js").send().await),
                    control_char: loc(client.get("/ctl").send().await),
                    safe_path: loc(client.get("/ok").send().await),
                }
            })
        }

        fn assert_report(
            Report {
                backslash,
                leading_backslash,
                leading_space,
                javascript,
                control_char,
                safe_path,
            }: Report,
        ) -> Result<(), String> {
            for (label, got) in [
                ("backslash", backslash),
                ("leading_backslash", leading_backslash),
                ("leading_space", leading_space),
                ("javascript", javascript),
                ("control_char", control_char),
            ] {
                if got != "/" {
                    return Err(format!("{label} redirect should sanitize to /, got {got}"));
                }
            }
            if safe_path != "/users/a:b" {
                return Err(format!("expected /users/a:b, got {safe_path}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:app.redirect-safety+1/test]
    #[tokio::test]
    async fn redirect_encodes_targets_and_rejects_malformed_urls() -> Result<(), String> {
        struct Report {
            locations: Vec<(String, u16, Option<String>)>,
        }

        async fn produce() -> Report {
            let client = App::<()>::new()
                .get("/go", |ctx| async move {
                    let target = ctx.req().headers()["x-target"].as_bytes().to_vec();
                    ctx.redirect(&String::from_utf8(target).unwrap(), StatusCode::FOUND)
                })
                .test_client();
            let mut locations = Vec::new();
            for target in [
                "/søk?q=blåbær",
                "/a b\"<c>",
                "/done%20already#top",
                "?tab=a:b",
                "https://partner.example/x?y=1",
                "HTTP://partner.example:8080",
                "https://münchen.example/ü",
                "https:evil.example",
                "https:/evil.example",
                "https:///evil.example",
                "https:\\\\evil.example",
                "https://\\evil.example",
                "https://good.example\\@evil.example",
                "https://good.example @evil.example",
                "https://",
                "https://:443/",
                "https://user@/",
                "ftp://evil.example",
            ] {
                let header = HeaderValue::from_bytes(target.as_bytes()).unwrap();
                let response = client.get("/go").header("x-target", header).send().await.0;
                let location = response.headers().get(header::LOCATION);
                locations.push((
                    target.to_owned(),
                    response.status().as_u16(),
                    location.map(|value| value.to_str().unwrap().to_owned()),
                ));
            }
            Report { locations }
        }

        fn assert_report(Report { locations }: Report) -> Result<(), String> {
            for (target, status, location) in locations {
                let expected = match target.as_str() {
                    "/søk?q=blåbær" => "/s%C3%B8k?q=bl%C3%A5b%C3%A6r",
                    "/a b\"<c>" => "/a%20b%22%3Cc%3E",
                    "https://münchen.example/ü" => "https://m%C3%BCnchen.example/%C3%BC",
                    unchanged @ ("/done%20already#top"
                    | "?tab=a:b"
                    | "https://partner.example/x?y=1"
                    | "HTTP://partner.example:8080") => unchanged,
                    _ => "/",
                };
                if status != 302 || location.as_deref() != Some(expected) {
                    return Err(format!(
                        "{target}: expected a redirect to {expected}, got {status} to {location:?}"
                    ));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
