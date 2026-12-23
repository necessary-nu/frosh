pub use dioxus;
pub use frosh_core::*;
/// Makes a component an island, which the browser hydrates.
///
/// `wrapper` names the element that surrounds it in the page, for places where
/// the default `<frosh-island>` is not allowed. It must be the lowercase name
/// of an element that holds markup:
///
/// ```
/// use frosh::prelude::*;
///
/// #[island(wrapper = "tbody")]
/// pub fn Rows(label: String) -> Element {
///     rsx! { tr { td { "{label}" } } }
/// }
/// ```
///
/// ```compile_fail
/// use frosh::prelude::*;
///
/// #[island(wrapper = "div onclick=alert(1)")]
/// pub fn Rows(label: String) -> Element {
///     rsx! { tr { td { "{label}" } } }
/// }
/// ```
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
    LayoutChain, LayoutFn, MethodNotAllowedError, Middleware, MiddlewareGroup, Next, NotFoundError,
    OtelConfig, OtelMiddleware, PageRenderer, PlainResponse, RenderOptions, RouteConfig,
    RouteResult, RsxLayoutChain, RsxLayoutFn, SharedMiddleware, SpanRecord, StaticFilesMiddleware,
    SuspenseCollector, TraceContext, TraceSampler, TrailingSlash, WebSocket, WebSocketStream,
    WsLimits, WsMessage, asset, asset_srcset, content_hash, cors, csp, csrf, ip_filter,
    middleware_fn, mime_from_path, opentelemetry, opentelemetry_with, poem, render_async_page,
    render_element, render_page_response, render_streaming_response, rewrite_img_locks,
    static_files, static_files_embedded, trailing_slashes, with_asset_manifest,
};

// [spec:frosh:req:ssr.markdown.optional+1]
#[cfg(all(not(target_arch = "wasm32"), feature = "markdown"))]
pub use frosh_server::{
    MarkdownError, MarkdownOptions, ParsedMarkdown, TocEntry, extract_toc, markdawn,
    parse_frontmatter, parse_markdown, render_markdown_element, render_markdown_html,
    slugify_heading, split_frontmatter,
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
        JsRenderFramework, JsRuntime, LayoutChain, LayoutFn, MethodNotAllowedError, Middleware,
        MiddlewareGroup, Next, NotFoundError, OtelConfig, OtelMiddleware, PageRenderer,
        PlainResponse, RenderOptions, RouteConfig, RouteResult, RsxLayoutChain, RsxLayoutFn,
        SharedMiddleware, SpanRecord, StaticFilesMiddleware, SuspenseCollector, TraceContext,
        TraceSampler, TrailingSlash, WebSocket, WebSocketStream, WsLimits, WsMessage, asset,
        asset_srcset, content_hash, cors, csp, csrf, ip_filter, middleware_fn, mime_from_path,
        opentelemetry, opentelemetry_with, render_async_page, render_element, render_page_response,
        render_streaming_response, rewrite_img_locks, static_files, static_files_embedded,
        trailing_slashes, with_asset_manifest,
    };

    // [spec:frosh:req:ssr.markdown.optional+1]
    #[cfg(all(not(target_arch = "wasm32"), feature = "markdown"))]
    pub use frosh_server::{
        MarkdownError, MarkdownOptions, ParsedMarkdown, TocEntry, extract_toc, markdawn,
        parse_frontmatter, parse_markdown, render_markdown_element, render_markdown_html,
        slugify_heading, split_frontmatter,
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

    // [spec:frosh:req:ssr.markdown.optional+1/test]
    #[cfg(feature = "markdown")]
    #[test]
    fn the_markdown_feature_exports_the_pipeline() {
        let options = MarkdownOptions::default();
        let html = crate::render_markdown_html("# Hello *frosh*", &options).unwrap();
        assert!(html.contains("<h1"), "{html}");
        assert_eq!(slugify_heading("Hello, frosh!"), "hello-frosh");
        let toc = extract_toc("# One\n\n## Two\n", &options);
        assert_eq!(toc.len(), 1);
        assert_eq!(toc[0].children.len(), 1);
    }
}
