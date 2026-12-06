use dioxus::prelude::Element;
use frosh_core::head::inject_head_into_document;
use frosh_core::island::{collect_islands, inject_state_script};
use poem::Response;
use poem::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};

use crate::fingerprint::{AssetManifest, rewrite_img_locks, with_asset_manifest};
use crate::layout::{LayoutChain, RouteConfig};

#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub route_config: RouteConfig,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            route_config: RouteConfig::default(),
        }
    }
}

impl RenderOptions {
    pub fn status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }

    pub fn header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.headers.append(name, value);
        self
    }

    pub fn route_config(mut self, config: RouteConfig) -> Self {
        self.route_config = config;
        self
    }
}

// [spec:frosh:req:ssr.render-html]
pub fn render_element(element: Element) -> String {
    let mut renderer = dioxus_ssr::Renderer::new();
    renderer.pre_render = false;
    renderer.render_element(element)
}

// [spec:frosh:req:ssr.shell-and-layouts]
pub fn render_page_response(
    element: Element,
    layouts: &LayoutChain,
    options: RenderOptions,
) -> Response {
    render_page_with_assets(element, layouts, &AssetManifest::default(), options)
}

pub fn render_page_with_assets(
    element: Element,
    layouts: &LayoutChain,
    assets: &AssetManifest,
    options: RenderOptions,
) -> Response {
    let collected = with_asset_manifest(assets, || collect_islands(|| render_element(element)));
    let locked = rewrite_img_locks(&collected.html, assets);
    let wrapped = layouts.apply(locked, &options.route_config);
    let with_head = inject_head_into_document(wrapped);
    let full_html = inject_state_script(with_head, &collected.state);
    let mut builder = Response::builder()
        .status(options.status)
        .content_type("text/html; charset=utf-8");
    for (name, value) in &options.headers {
        builder = builder.header(name, value);
    }
    builder.body(full_html)
}

#[cfg(test)]
mod tests {
    use std::error::Error as StdError;
    use std::io;

    use dioxus::prelude::*;
    use poem::error::ResponseError;
    use poem::http::{HeaderName, HeaderValue, StatusCode, header};

    use crate::{App, HttpError, MethodNotAllowedError, NotFoundError, RenderOptions, RouteConfig};

    // [spec:frosh:def:ssr.http-errors/test]
    #[test]
    fn http_error_types_expose_status_message_and_source() {
        let io_err = io::Error::other("disk full");
        let err = HttpError::with_source(StatusCode::SERVICE_UNAVAILABLE, "unavailable", io_err);
        assert_eq!(err.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.to_string(), "unavailable");
        assert!(err.source().is_some());
        assert_eq!(err.as_response().status(), StatusCode::SERVICE_UNAVAILABLE);

        let nf = NotFoundError::new("no such page");
        assert_eq!(nf.status(), StatusCode::NOT_FOUND);
        assert_eq!(nf.to_string(), "no such page");

        let mna = MethodNotAllowedError::new(vec!["GET".into(), "HEAD".into()]);
        assert_eq!(mna.status(), StatusCode::METHOD_NOT_ALLOWED);
        let resp = mna.as_response();
        assert_eq!(resp.headers().get(header::ALLOW).unwrap(), "GET, HEAD");
    }

    // [spec:frosh:req:ssr.render-html/test]
    #[tokio::test]
    async fn context_render_outputs_clean_html_with_no_scripts() {
        let client = App::<()>::new()
            .get("/hello", |ctx| async move {
                ctx.render(rsx! {
                    main {
                        h1 { "Hello Frosh" }
                        p { "Zero JS by default" }
                    }
                })
            })
            .get("/custom", |ctx| async move {
                ctx.render_with(
                    rsx! { span { "Created" } },
                    RenderOptions::default().status(StatusCode::CREATED).header(
                        HeaderName::from_static("x-rendered"),
                        HeaderValue::from_static("ssr"),
                    ),
                )
            })
            .test_client();

        let res = client.get("/hello").send().await;
        res.assert_status_is_ok();
        res.assert_header(header::CONTENT_TYPE, "text/html; charset=utf-8");
        let html = res.0.into_body().into_string().await.unwrap();
        assert!(html.contains("<h1>Hello Frosh</h1>"));
        assert!(!html.contains("<script"));
        assert!(!html.contains(".wasm"));
        assert!(!html.contains("data-node-hydration"));

        let custom = client.get("/custom").send().await;
        custom.assert_status(StatusCode::CREATED);
        custom.assert_header("x-rendered", "ssr");
        custom.assert_text("<span>Created</span>").await;
    }

    // [spec:frosh:req:ssr.shell-and-layouts/test]
    #[tokio::test]
    async fn ssr_composes_shell_layouts_opt_outs_and_errors() {
        let client = App::<()>::new()
            .app_wrapper(|inner| format!("<!doctype html><html><body>{inner}</body></html>"))
            .layout(|inner| format!("<div class=\"outer\">{inner}</div>"))
            .layout(|inner| format!("<div class=\"inner\">{inner}</div>"))
            .on_error(|ctx, err| async move {
                let msg = err.to_string();
                ctx.render_error(&err, rsx! { p { class: "err", "{msg}" } })
            })
            .get("/page", |ctx| async move {
                ctx.render(rsx! { article { "Body" } })
            })
            .get("/bare", |ctx| async move {
                ctx.render_with(
                    rsx! { article { "Bare" } },
                    RenderOptions::default().route_config(RouteConfig {
                        skip_app_wrapper: true,
                        skip_inherited_layouts: true,
                    }),
                )
            })
            .get("/teapot", |_ctx| async {
                Err::<poem::Response, poem::Error>(
                    HttpError::new(StatusCode::IM_A_TEAPOT, "short and stout").into(),
                )
            })
            .test_client();

        let page = client.get("/page").send().await;
        page.assert_status_is_ok();
        page.assert_text(
            "<!doctype html><html><body><div class=\"outer\"><div class=\"inner\"><article>Body</article></div></div></body></html>",
        )
        .await;

        let bare = client.get("/bare").send().await;
        bare.assert_status_is_ok();
        bare.assert_text("<article>Bare</article>").await;

        let err = client.get("/teapot").send().await;
        err.assert_status(StatusCode::IM_A_TEAPOT);
        err.assert_header(header::CONTENT_TYPE, "text/html; charset=utf-8");
        let body = err.0.into_body().into_string().await.unwrap();
        assert!(body.contains("<p class=\"err\">short and stout</p>"));
        assert!(body.starts_with("<!doctype html>"));
    }

    // [spec:frosh:def:ssr.head-component/test]
    // [spec:frosh:req:ssr.head-dedup/test]
    #[tokio::test]
    async fn head_component_injects_and_deduplicates_into_app_shell() {
        let client = App::<()>::new()
            .app_wrapper(|inner| {
                format!(
                    "<!doctype html><html><head><title>Default</title><meta name=\"description\" content=\"base\"></head><body>{inner}</body></html>"
                )
            })
            .get("/post", |ctx| async move {
                ctx.render(rsx! {
                    frosh_core::Head {
                        title { "Post Title" }
                        meta { name: "description", content: "post summary" }
                        link { rel: "canonical", href: "https://frosh.dev/post" }
                    }
                    article { "Post Body" }
                })
            })
            .test_client();

        let res = client.get("/post").send().await;
        res.assert_status_is_ok();
        let html = res.0.into_body().into_string().await.unwrap();
        assert!(html.contains("<head><title>Post Title</title>"));
        assert!(!html.contains("<title>Default</title>"));
        assert!(html.contains("content=\"post summary\""));
        assert!(!html.contains("content=\"base\""));
        assert!(html.contains("rel=\"canonical\""));
        assert!(html.contains("<body><article>Post Body</article></body>"));
    }
}
