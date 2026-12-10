pub use dioxus;
pub use frosh_core::*;
pub use frosh_macros::island;

// [spec:frosh:req:cli.generated-cfgs]
#[macro_export]
macro_rules! include_islands {
    () => {
        pub mod generated {
            #![allow(dead_code, unused_imports)]
            include!(concat!(env!("OUT_DIR"), "/frosh_generated.rs"));
        }

        #[cfg(browser)]
        pub use generated::{build_island_registry, frosh_hydrate_document, frosh_hydrate_root};
    };
}

#[cfg(target_arch = "wasm32")]
pub use frosh_client::{
    HeadMutation, IslandRegistry, apply_head_mutations_html, extract_slot_templates,
    hydrate_document_global, hydrate_root_with_json, init_client_head_hook,
    install_global_registry, parse_frosh_state, plan_head_mutations, revive_slots_in_element,
    sync_document_head, wasm_bindgen, web_sys,
};

#[cfg(not(target_arch = "wasm32"))]
pub use frosh_server::{
    App, AssetManifest, ClientBootConfig, ConnectionInfo, Context, CorsConfig, CspConfig, CspNonce,
    CsrfConfig, CsrfToken, EmbeddedAsset, EmbeddedAssets, ErrorHandler, FallibleResponse,
    FromParams, FsRoute, FsRouter, Handler, HttpError, IntoMiddlewareStack, IntoRouteResult,
    IpFilterConfig, IpNet, JsBridge, JsBridgeConfig, JsBridgeError, JsRenderFramework, JsRuntime,
    LayoutChain, LayoutFn, MarkdownError, MarkdownOptions, MethodNotAllowedError, Middleware,
    MiddlewareGroup, Next, NotFoundError, OtelConfig, OtelMiddleware, PageRenderer, ParsedMarkdown,
    PlainResponse, RenderOptions, RouteConfig, RouteResult, RsxLayoutChain, RsxLayoutFn,
    SharedMiddleware, SpanRecord, StaticFilesMiddleware, SuspenseCollector, TocEntry, TraceContext,
    TraceSampler, TrailingSlash, WebSocket, WebSocketStream, WsMessage, asset, asset_srcset,
    content_hash, cors, csp, csrf, extract_toc, ip_filter, markdawn, middleware_fn, mime_from_path,
    opentelemetry, opentelemetry_with, parse_frontmatter, parse_markdown, poem, render_async_page,
    render_element, render_markdown_element, render_markdown_html, render_page_response,
    render_streaming_response, rewrite_img_locks, slugify_heading, split_frontmatter, static_files,
    static_files_embedded, trailing_slashes, with_asset_manifest,
};

pub mod prelude {
    pub use dioxus::prelude::*;
    pub use frosh_core::{
        CsrfInput, Document, Each, Head, IS_BROWSER, If, IslandSignal, JsIsland, JsIslandInstance,
        Partial, PartialMode, Slot, SlotView,
    };
    pub use frosh_macros::island;

    #[cfg(not(target_arch = "wasm32"))]
    pub use frosh_server::{
        App, AssetManifest, ClientBootConfig, ConnectionInfo, Context, CorsConfig, CspConfig,
        CspNonce, CsrfConfig, CsrfToken, EmbeddedAsset, EmbeddedAssets, ErrorHandler,
        FallibleResponse, FromParams, FsRoute, FsRouter, Handler, HttpError, IntoMiddlewareStack,
        IntoRouteResult, IpFilterConfig, IpNet, JsBridge, JsBridgeConfig, JsBridgeError,
        JsRenderFramework, JsRuntime, LayoutChain, LayoutFn, MarkdownError, MarkdownOptions,
        MethodNotAllowedError, Middleware, MiddlewareGroup, Next, NotFoundError, OtelConfig,
        OtelMiddleware, PageRenderer, ParsedMarkdown, PlainResponse, RenderOptions, RouteConfig,
        RouteResult, RsxLayoutChain, RsxLayoutFn, SharedMiddleware, SpanRecord,
        StaticFilesMiddleware, SuspenseCollector, TocEntry, TraceContext, TraceSampler,
        TrailingSlash, WebSocket, WebSocketStream, WsMessage, asset, asset_srcset, content_hash,
        cors, csp, csrf, extract_toc, ip_filter, markdawn, middleware_fn, mime_from_path,
        opentelemetry, opentelemetry_with, parse_frontmatter, parse_markdown, render_async_page,
        render_element, render_markdown_element, render_markdown_html, render_page_response,
        render_streaming_response, rewrite_img_locks, slugify_heading, split_frontmatter,
        static_files, static_files_embedded, trailing_slashes, with_asset_manifest,
    };
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use crate::prelude::*;

    #[tokio::test]
    async fn prelude_exposes_app_builder_and_is_browser() {
        const { assert!(!IS_BROWSER) };
        let client = App::<()>::new()
            .get("/ping", |_ctx| async { "pong" })
            .test_client();
        let res = client.get("/ping").send().await;
        res.assert_status_is_ok();
        res.assert_text("pong").await;
    }
}
