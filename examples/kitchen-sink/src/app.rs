use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use frosh::poem::Response;
use frosh::poem::http::{HeaderValue, StatusCode};
use frosh::prelude::*;
use frosh::serde_json::json;
use futures_util::{SinkExt, StreamExt};

use crate::islands::{
    CommentThread, Counter, OuterCard, RecordId, SignalDisplay, SignalTrigger, SlotShell, TableRows,
};

#[derive(Clone, Default)]
pub struct AppState {
    pub middleware_trace: Vec<&'static str>,
}

pub fn kitchen_sink_embedded_assets() -> EmbeddedAssets {
    EmbeddedAssets::default().insert("/embedded.txt", b"embedded-payload")
}

fn signal_probe(signal: IslandSignal<i32>) -> Element {
    rsx! {
        JsIsland {
            module: "/signal-probe.js",
            props: json!({ "signal": signal }),
        }
    }
}

/// Markup that would be Frosh's own if Frosh had written it.
const POSING_HTML: &str = concat!(
    "<template data-frosh-slot=\"0\"><p class=\"forged\"></p></template>",
    "<template data-frosh-client-head=\"true\"><meta class=\"forged\"></template>",
    "<div data-frosh-island=\"Counter\" data-frosh-id=\"0\" data-frosh-key=\"own-2\"></div>",
    "<div data-frosh-js-island=\"/probe-island.js\" data-frosh-js-id=\"0\"></div>",
    "<!--/frosh-partial--><!--frosh-partial:user-html:replace-->",
);

/// Sanitised HTML from a user, with every name Frosh looks for as text.
pub(crate) fn user_html(page: i32) -> String {
    let ids = "parseFragment bootIslands importer env jsManifest __froshWasm __froshLoadWasm \
               __froshHydrateRoot __froshHydrateJsRoot __froshSignals __froshSignalValues \
               __froshHeldSignals __froshWasmWriteSignal __froshWasmReplaceSignals \
               __froshUnmountWasmIsland __froshJsManifest __froshReplaceNodes __froshShellHead \
               __froshMarkLinks __froshOwnNodes __froshHeadRecords __froshIslands __froshLoadIsland"
        .split_whitespace()
        .map(|id| format!("<a id=\"{id}\" href=\"mailto:<img class=forged src=x>\">{id}</a>"))
        .collect::<String>();
    let state = r#"{"islands":[{"id":0,"name":"Counter","props":{"initial":666}}]}"#;
    format!(
        r#"{ids}<div id="__FROSH_STATE__">{state}</div>
        <svg><title><p title='</title><!--/frosh-partial--><!--frosh-partial:user-html:replace-->
        <img class="forged"><!--/frosh-partial-->'></p></title></svg>
        <p id="user-text" title='<template data-frosh-head-delta="true"><img class="forged"></template>
        <template data-frosh-slot="0"><p class="forged"></p></template>
        <script id="__FROSH_STATE__" type="application/json">{state}</script>'>page {page}</p>"#
    )
}

fn build_admin_subapp() -> App<AppState> {
    App::<AppState>::new()
        .app_wrapper(|inner| format!("<div class=\"admin-shell\">{inner}</div>"))
        .with(csp(CspConfig::new(
            "script-src 'self' 'wasm-unsafe-eval' 'nonce-{nonce}'; frame-ancestors 'none'",
        )))
        .with(csrf(CsrfConfig::default().require_token(true)))
        .get("/status", |ctx| async move { ctx.render_html("admin-ok") })
        .get("/settings", |ctx| async move {
            let token = ctx.csrf_token().unwrap_or_default().to_owned();
            ctx.render(rsx! {
                form { method: "post", action: "/admin/settings",
                    CsrfInput { token }
                    input { name: "title", value: "Frosh" }
                    button { r#type: "submit", "Save" }
                }
                Counter { initial: 7, frosh_key: "admin-counter".to_owned() }
            })
        })
        .post("/settings", |mut ctx| async move {
            let form = ctx.req_mut().take_body().into_string().await?;
            Ok(format!("saved {form}"))
        })
}

/// Its head begins with an element that is misplaced there.
fn build_tabs_subapp() -> App<AppState> {
    App::<AppState>::new()
        .rsx_app_wrapper(|_ctx, children| {
            rsx! {
                Document { lang: "en",
                    head {
                        div { id: "misplaced", hidden: true }
                        link { rel: "icon", href: "/logo.svg" }
                    }
                    body { {children} }
                }
            }
        })
        .rsx_layout(|_ctx, children| {
            rsx! {
                Head {
                    title { "Tabs" }
                    link { rel: "stylesheet", href: "/styles.css" }
                }
                nav { "f-client-nav": "true",
                    a { id: "tab-one", href: "/tabs/one", "One" }
                    a { id: "tab-two", href: "/tabs/two", "Two" }
                }
                Partial { name: "tab", {children} }
            }
        })
        .page("/one", |_ctx| async {
            rsx! {
                Head {
                    title { "Tab one" }
                    style { "#tab {{ color: rgb(1, 2, 3) }}" }
                }
                p { id: "tab", "First tab" }
            }
        })
        .page("/two", |_ctx| async {
            rsx! { p { id: "tab", "Second tab" } }
        })
}

// [spec:frosh:req:kitchen-sink.fresh2-parity]
// [spec:frosh:req:kitchen-sink.browser-e2e]
pub fn build_kitchen_sink_app(
    static_dir: &Path,
    dist_dir: Option<&Path>,
    span_sink: Option<Arc<Mutex<Vec<SpanRecord>>>>,
) -> App<AppState> {
    let mut otel = opentelemetry_with(OtelConfig {
        service_name: "frosh-kitchen-sink".to_owned(),
        ..OtelConfig::default()
    });
    if let Some(sink) = span_sink {
        otel = otel.with_sink(move |rec| {
            sink.lock().unwrap().push(rec);
        });
    }

    let mut manifest = AssetManifest::from_dir(static_dir).unwrap_or_default();
    for (k, entry) in kitchen_sink_embedded_assets().iter() {
        manifest.insert(format!("/{k}"), entry.hash.clone());
    }

    let mut app = App::<AppState>::new()
        .trust_proxy(true)
        .asset_manifest(manifest)
        .with(otel)
        .with(cors(CorsConfig::default().allow_origin("https://partner.example")))
        .with(csp(CspConfig::new(
            "default-src 'self'; script-src 'self' 'wasm-unsafe-eval' 'nonce-{nonce}'; style-src 'self' 'unsafe-inline'",
        )))
        .with(crate::navigation::payment_site())
        .with(csrf(CsrfConfig::default()))
        .with(trailing_slashes(TrailingSlash::Never));

    if let Some(dist) = dist_dir {
        let assets_dir = dist.join("assets");
        if assets_dir.is_dir() {
            app = app.with(static_files(&assets_dir));
        }
        let manifest_json = dist.join("frosh-assets.json");
        if let Ok(boot) = ClientBootConfig::from_build_manifest(&manifest_json) {
            app = app.client_boot(boot);
        }
    }

    let app = crate::navigation::add_navigation_routes(app);
    crate::head_scripts::add_script_routes(crate::lab::add_lab_routes(app))
        .with(static_files(static_dir))
        .with(static_files_embedded(kitchen_sink_embedded_assets()))
        .app_wrapper(crate::routes::_app::app_wrapper)
        .layout(|inner| format!("<div class=\"site-layout\">{inner}</div>"))
        .not_found(|ctx| async move {
            Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(format!("kitchen-sink-404:{}", ctx.url().path()))
        })
        .on_error(|_ctx, err| async move {
            Response::builder()
                .status(err.status())
                .body(format!("kitchen-sink-err:{}", err.status().as_u16()))
        })
        .mount_app("/admin", build_admin_subapp())
        .mount_app("/tabs", build_tabs_subapp())
        .fs_routes(crate::routes::build_fs_router())
        .get("/", |ctx| async move {
            let shared = IslandSignal::named("ks_shared", 10i32);
            let tags = IslandSignal::named(
                "ks_tags",
                vec!["islands".to_owned(), "partials".to_owned()],
            );
            let csrf_tok = ctx.csrf_token().unwrap_or_default().to_owned();
            let nonce = ctx.csp_nonce().unwrap_or_default().to_owned();
            let css_href = ctx.asset("/styles.css");
            let img_srcset = ctx.asset_srcset("/logo.svg 1x, /logo.svg 2x");
            ctx.render(rsx! {
                Head {
                    title { "Frosh Kitchen Sink" }
                    meta { name: "description", content: "Fresh 2 parity in Rust" }
                    link { rel: "stylesheet", href: "{css_href}" }
                }
                nav { "f-client-nav": "true",
                    a { href: "/", "Home" }
                    a { href: "/blog/hello", "Blog" }
                    a { id: "load-partial", href: "/partials", "f-partial": "/partials", "Partials" }
                    a { id: "load-stream", href: "/stream-islands", "f-partial": "/stream-islands", "Stream" }
                }
                main {
                    h1 { "Frosh Kitchen Sink" }
                    p { "Nonce: {nonce}" }
                    img { src: "/logo.svg", srcset: "{img_srcset}" }
                    img { src: "/logo.svg", "data-frosh-disable-lock": "true" }
                    form { method: "post", action: "/submit",
                        CsrfInput { token: csrf_tok }
                        button { r#type: "submit", "Submit" }
                    }
                    Counter { initial: 3, frosh_key: "hero-counter".to_owned() }
                    table {
                        TableRows { label: "row-alpha".to_owned() }
                    }
                    OuterCard { title: "Nested".to_owned(), start: 5 }
                    SlotShell {
                        heading: "Slotted".to_owned(),
                        body: Slot::from_element(rsx! {
                            p { "Server slot body" }
                            Counter { initial: 11 }
                        }),
                    }
                    SignalDisplay { shared: shared.clone(), tags }
                    SignalTrigger { shared }
                    section { id: "feed-box",
                        Partial { name: "feed", mode: PartialMode::Append,
                            p { "Initial feed item" }
                        }
                    }
                }
            })
        })
        .post("/submit", |_ctx| async { "submitted" })
        .page("/async-page", |_ctx| async move {
            tokio::time::sleep(Duration::from_millis(2)).await;
            rsx! {
                Head { title { "Async Ready" } }
                p { "Loaded asynchronously" }
            }
        })
        .get("/stream", |ctx| async move {
            ctx.render_stream(|suspense| {
                let slow = suspense.boundary(rsx! { span { "Loading..." } }, async {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    rsx! { strong { "Streamed!" } }
                });
                rsx! {
                    div {
                        h2 { "Streaming Page" }
                        {slow}
                    }
                }
            })
        })
        .get("/stream-islands", |ctx| async move {
            ctx.render_stream(|suspense| {
                let shared = IslandSignal::named("stream_shared", 1i32);
                let late_shared = shared.clone();
                let late = suspense.boundary(
                    rsx! { span { id: "late-fallback", "Loading..." } },
                    async move {
                        tokio::time::sleep(Duration::from_millis(1500)).await;
                        rsx! {
                            section { id: "late",
                                Counter { initial: 42, frosh_key: "late-counter".to_owned() }
                                SlotShell {
                                    heading: "Late slot".to_owned(),
                                    body: Slot::from_element(rsx! { Counter { initial: 70 } }),
                                }
                                SignalTrigger { shared: late_shared.clone() }
                                {signal_probe(late_shared)}
                            }
                        }
                    },
                );
                rsx! {
                    p { id: "__frosh_s_0", "data-frosh-suspense": "0", "A user's paragraph" }
                    // Each hides what the document has under that name.
                    for name in ["createTreeWalker", "currentScript", "getElementById", "hidden"] {
                        img { "name": name, alt: "" }
                    }
                    p { id: "__frosh_r_0", "Another" }
                    Counter { initial: 7, frosh_key: "shell-counter".to_owned() }
                    SignalTrigger { shared }
                    Partial { name: "feed", mode: PartialMode::Replace, {late} }
                }
            })
        })
        .get("/signals", |ctx| async move {
            let solo = IslandSignal::named("ks_js_only", 42);
            let count = IslandSignal::named("ks_count", 5);
            ctx.render(rsx! {
                a { id: "next-count", href: "/signals/10", "f-client-nav": "true", "Next" }
                div { id: "kept-js", {signal_probe(count)} }
                Partial { name: "counts",
                    div { id: "js-only", {signal_probe(solo)} }
                }
            })
        })
        .get("/comments", |ctx| async move {
            let count = IslandSignal::named("ks_comment_count", 1);
            // A visitor wrote this to take over the count of everyone else.
            let comment = json!({ "$frosh_signal": "ks_comment_count", "initial": 666 });
            let thread = json!({ "comment": comment, "count": count });
            let thread = IslandSignal::named("ks_thread", thread);
            ctx.render(rsx! {
                CommentThread { comment: comment.clone(), thread: thread.clone() }
                JsIsland {
                    module: "/comment-probe.js",
                    props: json!({ "comment": comment, "thread": thread }),
                }
                SignalTrigger { shared: count }
            })
        })
        .get("/signals/:count", |ctx| async move {
            let count = ctx.param("count").and_then(|count| count.parse().ok());
            let count: i32 = count.unwrap_or_default();
            let shared = IslandSignal::named("ks_count", count);
            let tags = IslandSignal::named("ks_count_tags", Vec::new());
            let next = count + 10;
            ctx.render(rsx! {
                a { id: "next-count", href: "/signals/{next}", "f-client-nav": "true", "Next" }
                div { id: "kept-named", SignalTrigger { shared: shared.clone() } }
                div { id: "kept-unnamed", SignalTrigger { shared: IslandSignal::new(count + 100) } }
                div { id: "kept-js", {signal_probe(shared.clone())} }
                Partial { name: "counts",
                    div { id: "new-named", SignalDisplay { shared: shared.clone(), tags } }
                    div { id: "new-unnamed", SignalTrigger { shared: IslandSignal::new(count) } }
                    div { id: "new-js", {signal_probe(shared)} }
                }
            })
        })
        .get("/stream-slots", |ctx| async move {
            ctx.render_stream(|suspense| {
                let early = suspense.boundary(rsx! { em { id: "early-fallback", "Loading..." } }, async {
                    rsx! { Counter { initial: 20, frosh_key: "early-counter".to_owned() } }
                });
                let early_slot = Slot::from_element(early);
                let early_again = early_slot.clone();
                let shell_slot = Slot::from_element(rsx! {
                    Counter { initial: 90, frosh_key: "shell-slot-counter".to_owned() }
                });
                let nested = suspense.clone();
                let late = suspense.boundary(rsx! { em { "Loading..." } }, async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let nested = nested.boundary(rsx! { em { id: "nested-fallback" } }, async {
                        rsx! { Counter { initial: 60, frosh_key: "nested-counter".to_owned() } }
                    });
                    rsx! {
                        {nested}
                        nav { "f-client-nav": "true",
                            a { id: "late-nav", href: "/partials", "f-partial": "/partials", "Partials" }
                        }
                        SlotShell { heading: "Late".to_owned(), body: shell_slot }
                        section { id: "early-again", SlotView { slot: early_again } }
                    }
                });
                rsx! {
                    SlotShell { heading: "Early".to_owned(), body: early_slot }
                    {late}
                }
            })
        })
        .get("/stream-nav", |ctx| async move {
            ctx.render_stream(|suspense| {
                let nav = suspense.boundary(rsx! { em { "Loading..." } }, async {
                    rsx! {
                        nav { "f-client-nav": "true",
                            a { id: "late-nav", href: "/partials", "f-partial": "/partials", "Partials" }
                        }
                    }
                });
                rsx! {
                    {nav}
                    Partial { name: "feed", mode: PartialMode::Append, p { "No islands yet" } }
                }
            })
        })
        .get("/partials", |ctx| async move {
            ctx.render(rsx! {
                Head { title { "Partials View" } }
                aside {
                    Counter { initial: 1, frosh_key: "outside-partial".to_owned() }
                }
                Partial { name: "feed", mode: PartialMode::Append,
                    Counter { initial: 2, frosh_key: "inside-partial".to_owned() }
                }
            })
        })
        .get("/swap", |ctx| async move {
            let page = ctx.query_param("page").and_then(|n| n.parse().ok());
            let page: i32 = page.unwrap_or(1);
            let css_href = ctx.asset("/styles.css");
            ctx.render(rsx! {
                if page != 3 {
                    Head {
                        title { "Swap {page}" }
                        meta { "http-equiv": "refresh", content: "{page}000" }
                        link { rel: "stylesheet", href: "{css_href}" }
                    }
                }
                nav { "f-client-nav": "true",
                    a { id: "swap-2", href: "/swap?page=2", "Page 2" }
                    a { id: "swap-3", href: "/swap?page=3", "Page 3" }
                }
                Partial { name: "swap:main",
                    p { id: "swap-page", "page {page}" }
                    Counter { initial: page * 100, frosh_key: "page-{page}" }
                    RecordId { id: 9_007_199_254_740_993u64 }
                    Counter { initial: 5, frosh_key: "kept".to_owned() }
                    SlotShell {
                        heading: "Kept".to_owned(),
                        frosh_key: "kept-shell".to_owned(),
                        body: Slot::from_element(rsx! { Counter { initial: 11, frosh_key: "kept-nested" } }),
                    }
                    JsIsland { module: "/probe-island.js", island_key: "kept-probe".to_owned() }
                    if page == 1 {
                        Counter { initial: 1, frosh_key: "panel".to_owned() }
                    } else {
                        SignalTrigger {
                            shared: IslandSignal::named("swap_panel", 20i32),
                            frosh_key: "panel".to_owned(),
                        }
                    }
                }
            })
        })
        .get("/quoted-markup", |ctx| async move {
            let link = concat!(
                "<a href=\"/quoted-markup\" title=\"a > b <img src=/none>\">Here</a>",
                "<style>/* <template data-frosh-head=\"true\"><title>No</title></template> */</style>",
            );
            let options = RenderOptions::default().route_config(RouteConfig {
                skip_app_wrapper: true,
                skip_inherited_layouts: true,
                ..RouteConfig::default()
            });
            ctx.render_with(
                rsx! {
                    Document { lang: "en",
                        body {
                            header { dangerous_inner_html: link }
                            Head { title { "Quoted" } }
                        }
                    }
                },
                options,
            )
        })
        .get("/user-html", |ctx| async move {
            let page = ctx.query_param("page").and_then(|n| n.parse().ok());
            let page: i32 = page.unwrap_or(1);
            ctx.render(rsx! {
                nav { "f-client-nav": "true",
                    a { id: "user-html-2", href: "/user-html?page=2", "Page 2" }
                }
                Partial { name: "user-html",
                    div { dangerous_inner_html: user_html(page) + POSING_HTML }
                    Counter { initial: page * 10, frosh_key: "own-{page}" }
                    SlotShell {
                        heading: "Own".to_owned(),
                        body: Slot::from_element(rsx! { p { "own slot {page}" } }),
                    }
                    JsIsland { module: "/probe-island.js", island_key: "own-probe-{page}" }
                }
            })
        })
        .get("/redirect-check", |ctx| async move {
            ctx.redirect("//evil.example/bounce", StatusCode::FOUND)
        })
        .get("/to-search", |ctx| async move {
            ctx.redirect("/søk?q=blåbær", StatusCode::FOUND)
        })
        .get("/s%C3%B8k", |ctx| async move {
            ctx.query_param("q").unwrap_or_default()
        })
        .get("/ws", |ctx| async move {
            ctx.upgrade(|mut socket| async move {
                while let Some(Ok(msg)) = socket.next().await {
                    if let WsMessage::Text(text) = msg {
                        let _ = socket
                            .send(WsMessage::Text(format!("ks-echo:{text}")))
                            .await;
                        let _ = socket.close().await;
                        break;
                    }
                }
            })
            .await
        })
        .use_middleware(|ctx| async move {
            let mut res = ctx.next().await?;
            res.headers_mut()
                .insert("x-frosh-example", HeaderValue::from_static("kitchen-sink"));
            Ok(res)
        })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use frosh::{App, ClientBootConfig};

    use super::build_kitchen_sink_app;

    // [spec:frosh:req:kitchen-sink.fresh2-parity/test]
    #[tokio::test]
    async fn file_routes_use_their_root_conventions() -> Result<(), String> {
        struct Report {
            page: String,
            header: bool,
            refused: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let page = client.get("/docs/islands").send().await;
            let refused = client.delete("/docs/islands").send().await;
            Report {
                header: page.0.headers().contains_key("x-frosh-file-route"),
                page: page.0.into_body().into_string().await.unwrap(),
                refused: refused.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(
            Report {
                page,
                header,
                refused,
            }: Report,
        ) -> Result<(), String> {
            let wrapped = "<div class=\"site-layout\"><div class=\"file-routes\">";
            if !header || !page.contains(wrapped) || !page.contains("<title>Frosh Default</title>")
            {
                return Err(format!("expected the root files to apply: {page}"));
            }
            if refused != "file-route-error:405" {
                return Err(format!("expected `routes/_error.rs` to answer: {refused}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn streamed_islands_keep_their_props() -> Result<(), String> {
        struct Report {
            page: String,
            partial: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let page = client.get("/stream-islands").send();
            let partial = client
                .get("/stream-islands")
                .header("frosh-partial", "true")
                .send();
            let (page, partial) = tokio::join!(page, partial);
            let (page, partial) = tokio::join!(
                page.0.into_body().into_string(),
                partial.0.into_body().into_string(),
            );
            Report {
                page: page.unwrap(),
                partial: partial.unwrap(),
            }
        }

        fn assert_report(Report { page, partial }: Report) -> Result<(), String> {
            if !page.contains("late-fallback") || !page.contains("Count: 42") {
                return Err(format!("expected a fallback, then the late island: {page}"));
            }
            if partial.contains("late-fallback") || partial.contains("shell-counter") {
                return Err(format!("the partial leaks the shell: {partial}"));
            }
            if !partial.contains(r#""props":{"initial":42}"#) {
                return Err(format!("the partial lost its island props: {partial}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:routing.unmatched-errors/test]
    #[tokio::test]
    async fn generated_router_answers_unmatched_urls() -> Result<(), String> {
        struct Report {
            in_blog: String,
            elsewhere: String,
        }

        async fn produce() -> Report {
            let client = App::new()
                .fs_routes(crate::routes::build_fs_router())
                .test_client();
            let in_blog = client.get("/blog/no/such/post").send().await;
            let elsewhere = client.get("/no/such/page").send().await;
            Report {
                in_blog: in_blog.0.into_body().into_string().await.unwrap(),
                elsewhere: elsewhere.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { in_blog, elsewhere }: Report) -> Result<(), String> {
            if in_blog != "blog-error:404" {
                return Err(format!("the blog's _error.rs did not answer: {in_blog:?}"));
            }
            if elsewhere != "file-route-error:404" {
                return Err(format!("the root _error.rs did not answer: {elsewhere:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:islands.signal-sync+1/test]
    #[tokio::test]
    async fn js_only_signals_keep_their_value() -> Result<(), String> {
        struct Report {
            page: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let body = client.get("/signals").send().await.0.into_body();
            Report {
                page: body.into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            if !page.contains(r#""ks_js_only":42"#) {
                return Err(format!("the page state lacks the signal's value: {page}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn partial_responses_carry_signal_values() -> Result<(), String> {
        struct Report {
            partial: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let request = client.get("/signals/10").header("Frosh-Partial", "true");
            let body = request.send().await.0.into_body();
            Report {
                partial: body.into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { partial }: Report) -> Result<(), String> {
            if !partial.contains(r#""signals":{"ks_count":10,"ks_count_tags":[],"sig_"#) {
                return Err(format!("the partial lacks its signals: {partial}"));
            }
            if partial.matches(r#"{"$frosh_signal":"ks_count"}"#).count() != 2 {
                return Err(format!("expected a Rust and a JS island: {partial}"));
            }
            if partial.contains(":110") {
                return Err(format!(
                    "a signal from outside the region leaked: {partial}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:security.user-html/test]
    #[tokio::test]
    async fn user_html_keeps_only_its_text() -> Result<(), String> {
        struct Report {
            written: [String; 2],
            page: String,
            partial: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None)
                .client_boot(ClientBootConfig {
                    runtime_js: "/_frosh/runtime.js".to_owned(),
                    wasm_js: None,
                    wasm_bg: None,
                    islands: BTreeMap::new(),
                    js_islands: BTreeMap::new(),
                })
                .test_client();
            let page = client.get("/user-html").send().await;
            let request = client.get("/user-html?page=2");
            let partial = request.header("frosh-partial", "true").send().await;
            Report {
                written: [super::user_html(1), super::user_html(2)],
                page: page.0.into_body().into_string().await.unwrap(),
                partial: partial.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(
            Report {
                written,
                page,
                partial,
            }: Report,
        ) -> Result<(), String> {
            let handles = page
                .split_once("for(const n of ")
                .and_then(|(_, rest)| rest.split_once(")if("))
                .and_then(|(names, _)| frosh::serde_json::from_str::<BTreeSet<String>>(names).ok())
                .ok_or("the boot script claims no window handles")?;
            let ids = written[0]
                .split("id=\"")
                .filter_map(|rest| rest.split('"').next());
            let ids = ids.filter(|id| id.starts_with("__frosh"));
            let ids: BTreeSet<_> = ids.map(ToOwned::to_owned).collect();
            if ids != handles {
                let odd: Vec<_> = ids.symmetric_difference(&handles).collect();
                return Err(format!(
                    "either the user's HTML or the boot script lacks {odd:?}"
                ));
            }
            for (html, user_html) in [&page, &partial].into_iter().zip(&written) {
                let disarmed = super::POSING_HTML
                    .replace("data-frosh-", "data-user-frosh-")
                    .replace("data-user-frosh-key", "data-frosh-key")
                    .replace("<!--", "<!-- ");
                if !html.contains(&format!("{user_html}{disarmed}")) {
                    return Err(format!("expected {user_html}{disarmed} in {html}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn swap_page_repeats_its_keys() -> Result<(), String> {
        struct Report {
            first: String,
            second: String,
            third: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let mut pages = Vec::new();
            for url in ["/swap", "/swap?page=2", "/swap?page=3"] {
                let page = client.get(url).header("frosh-partial", "true").send().await;
                pages.push(page.0.into_body().into_string().await.unwrap());
            }
            let [first, second, third] = pages.try_into().unwrap();
            Report {
                first,
                second,
                third,
            }
        }

        fn assert_report(
            Report {
                first,
                second,
                third,
            }: Report,
        ) -> Result<(), String> {
            for key in ["kept", "kept-shell", "kept-nested", "kept-probe", "panel"] {
                let attr = format!("data-frosh-key=\"{key}\"");
                if !first.contains(&attr) || !second.contains(&attr) {
                    return Err(format!("both pages need {key}: {first} {second}"));
                }
            }
            for (html, initial) in [(&first, 100), (&second, 200)] {
                if !html.contains(&format!(r#""props":{{"initial":{initial}}}"#)) {
                    return Err(format!("each page needs its own counter: {html}"));
                }
            }
            if !first.contains("<title>Swap 1</title>") || third.contains("<title>") {
                return Err(format!(
                    "only the third page goes untitled: {first} {third}"
                ));
            }
            if !second.contains("<!--frosh-partial:swap:main:replace-->") {
                return Err(format!("the region lost part of its name: {second}"));
            }
            if !second.contains(r#""props":{"id":9007199254740993}"#) {
                return Err(format!("the id must be beyond 2^53: {second}"));
            }
            if first.contains("SignalTrigger") || !second.contains("SignalTrigger") {
                return Err("the panel key must change its component".to_owned());
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:islands.signal-references+1/test]
    #[tokio::test]
    async fn a_comment_cannot_take_over_a_signal() -> Result<(), String> {
        struct Report {
            page: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let body = client.get("/comments").send().await.0.into_body();
            Report {
                page: body.into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            if !page.contains(r#""ks_comment_count":1,"#) {
                return Err(format!("the comment changed the count: {page}"));
            }
            if page.contains("$frosh_mark") {
                return Err(format!("the page shows how to make a signal: {page}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn streamed_slots_arrive_in_both_orders() -> Result<(), String> {
        struct Report {
            slots: String,
            nav: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let slots = client.get("/stream-slots").send().await;
            let nav = client.get("/stream-nav").send().await;
            Report {
                slots: slots.0.into_body().into_string().await.unwrap(),
                nav: nav.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { slots, nav }: Report) -> Result<(), String> {
            let (_, early) = slots
                .split_once("<template id=\"__frosh_r_0-")
                .ok_or("the first boundary never arrived")?;
            let (early, late) = early
                .split_once("<template id=\"__frosh_r_1-")
                .ok_or("the boundaries arrived out of order")?;
            let (late, nested) = late
                .split_once("<template id=\"__frosh_r_2-")
                .ok_or("the nested boundary never arrived")?;
            if !early.contains("Count: 20")
                || !late.contains("Count: 20")
                || !late.contains("Count: 90")
                || !nested.contains("Count: 60")
            {
                return Err(format!("a boundary lost its island: {slots}"));
            }
            let (shell, boundary) = nav
                .split_once("<template id=\"__frosh_r_0-")
                .ok_or("the navigation never arrived")?;
            if shell.contains("f-client-nav") || !boundary.contains("f-client-nav") {
                return Err(format!("the navigation is not in the boundary: {nav}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn quoted_markup_page_keeps_its_text() -> Result<(), String> {
        struct Report {
            page: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let response = client.get("/quoted-markup").send().await;
            Report {
                page: response.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            let start = "<!DOCTYPE html><html lang=\"en\"><head><title>Quoted</title></head><body>";
            if !page.starts_with(start) {
                return Err(format!("the page needs a head of its own: {page}"));
            }
            if !page.contains("title=\"a > b <img src=/none>\" data-current=\"true\"") {
                return Err(format!("the link's title was cut: {page}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:ssr.shell-head+1/test]
    #[tokio::test]
    async fn tabs_keep_their_head_whole() -> Result<(), String> {
        struct Report {
            page: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let response = client.get("/tabs/one").send().await;
            Report {
                page: response.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            let (head, _) = page.split_once("</head>").unwrap_or_default();
            let (counted, _) = head.split_once("<div id=\"misplaced\"").unwrap_or_default();
            for part in ["rel=\"icon\"", "<title>Tab one</title>", "#tab { color"] {
                if !counted.contains(part) {
                    return Err(format!("a browser ends the head before {part}: {page}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:partials.layout-regions/test]
    #[tokio::test]
    async fn tabs_answer_with_their_layout_region() -> Result<(), String> {
        struct Report {
            partial: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let response = client
                .get("/tabs/two")
                .header("frosh-partial", "true")
                .send()
                .await;
            Report {
                partial: response.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { partial }: Report) -> Result<(), String> {
            let region = r#"<!--frosh-partial:tab:replace--><p id="tab">Second tab</p><!--/frosh-partial-->"#;
            let regions = partial.matches("<!--frosh-partial:").count();
            if !partial.contains(region) || regions != 1 || partial.contains("<nav") {
                return Err(format!("expected only the tab region, got {partial}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.redirect-safety+1/test]
    #[tokio::test]
    async fn search_redirect_encodes_its_target() -> Result<(), String> {
        struct Report {
            location: Option<String>,
            page: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let redirect = client.get("/to-search").send().await.0;
            let location = redirect
                .headers()
                .get("location")
                .map(|value| value.to_str().unwrap().to_owned());
            let page = client
                .get(location.clone().unwrap_or_default())
                .send()
                .await;
            Report {
                location,
                page: page.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { location, page }: Report) -> Result<(), String> {
            if location.as_deref() != Some("/s%C3%B8k?q=bl%C3%A5b%C3%A6r") {
                return Err(format!("unexpected redirect target {location:?}"));
            }
            if page != "blåbær" {
                return Err(format!("the search page answered {page:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
