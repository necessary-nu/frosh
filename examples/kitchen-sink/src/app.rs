use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use frosh::poem::Response;
use frosh::poem::http::{HeaderValue, StatusCode};
use frosh::prelude::*;
use futures_util::{SinkExt, StreamExt};

use crate::islands::{Counter, OuterCard, SignalDisplay, SignalTrigger, SlotShell, TableRows};

#[derive(Clone, Default)]
pub struct AppState {
    pub middleware_trace: Vec<&'static str>,
}

pub fn kitchen_sink_embedded_assets() -> EmbeddedAssets {
    EmbeddedAssets::default().insert("/embedded.txt", b"embedded-payload")
}

fn build_admin_subapp() -> App<AppState> {
    App::<AppState>::new()
        .app_wrapper(|inner| format!("<div class=\"admin-shell\">{inner}</div>"))
        .get("/status", |ctx| async move { ctx.render_html("admin-ok") })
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
        .with(cors(CorsConfig::default()))
        .with(csp(CspConfig::new(
            "default-src 'self'; script-src 'self' 'wasm-unsafe-eval' 'nonce-{nonce}'; style-src 'self' 'unsafe-inline'",
        )))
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

    app.with(static_files(static_dir))
        .with(static_files_embedded(kitchen_sink_embedded_assets()))
        .app_wrapper(|inner| {
            format!(
                "<!DOCTYPE html><html><head><link rel=\"icon\" href=\"/logo.svg\"><title>Frosh Default</title><meta name=\"description\" content=\"Default\"></head><body>{inner}</body></html>"
            )
        })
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
        .fs_routes(crate::generated::build_fs_router())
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
        .get("/redirect-check", |ctx| async move {
            ctx.redirect("//evil.example/bounce", StatusCode::FOUND)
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
