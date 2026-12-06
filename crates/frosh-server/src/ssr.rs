use std::collections::HashSet;

use dioxus::prelude::Element;
use frosh_core::head::{
    deduplicate_head_elements, extract_head_templates, inject_head_into_document,
};
use frosh_core::island::{FroshPageState, collect_islands, inject_state_script};
use frosh_core::partial::{materialize_partial_markers, parse_partial_regions};
use poem::Response;
use poem::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};

use crate::active_links::mark_active_links;
use crate::fingerprint::{AssetManifest, rewrite_img_locks, with_asset_manifest};
use crate::layout::{LayoutChain, RouteConfig};

#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub route_config: RouteConfig,
    pub current_path: Option<String>,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            route_config: RouteConfig::default(),
            current_path: None,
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

    pub fn current_path(mut self, path: impl Into<String>) -> Self {
        self.current_path = Some(path.into());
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

fn append_vary_partial(headers: &mut HeaderMap) {
    match headers.get(header::VARY).and_then(|v| v.to_str().ok()) {
        Some(existing) if existing.to_ascii_lowercase().contains("frosh-partial") => {}
        Some(existing) => {
            if let Ok(val) = HeaderValue::from_str(&format!("{existing}, Frosh-Partial")) {
                headers.insert(header::VARY, val);
            }
        }
        None => {
            headers.insert(header::VARY, HeaderValue::from_static("Frosh-Partial"));
        }
    }
}

fn filter_state_to_html(html: &str, state: &FroshPageState) -> FroshPageState {
    let mut active_ids = HashSet::new();
    let needle = "data-frosh-id=\"";
    let mut pos = 0;
    while let Some(rel) = html[pos..].find(needle) {
        let start = pos + rel + needle.len();
        if let Some(end) = html[start..].find('"')
            && let Ok(id) = html[start..start + end].parse::<usize>()
        {
            active_ids.insert(id);
        }
        pos = start;
    }

    let islands: Vec<_> = state
        .islands
        .iter()
        .filter(|i| active_ids.contains(&i.id))
        .cloned()
        .collect();
    let mut referenced_signals = HashSet::new();
    for isl in &islands {
        collect_signal_refs(&isl.props, &mut referenced_signals);
    }
    let signals = state
        .signals
        .iter()
        .filter(|(k, _)| referenced_signals.contains(*k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    FroshPageState { islands, signals }
}

fn collect_signal_refs(val: &frosh_core::serde_json::Value, out: &mut HashSet<String>) {
    match val {
        frosh_core::serde_json::Value::Object(map) => {
            if let Some(id) = map.get("$frosh_signal").and_then(|v| v.as_str()) {
                out.insert(id.to_owned());
            }
            for v in map.values() {
                collect_signal_refs(v, out);
            }
        }
        frosh_core::serde_json::Value::Array(arr) => {
            for v in arr {
                collect_signal_refs(v, out);
            }
        }
        _ => {}
    }
}

pub fn render_page_with_assets(
    element: Element,
    layouts: &LayoutChain,
    assets: &AssetManifest,
    mut options: RenderOptions,
) -> Response {
    let collected = with_asset_manifest(assets, || collect_islands(|| render_element(element)));
    let locked = rewrite_img_locks(&collected.html, assets);
    let with_partials = materialize_partial_markers(&locked);
    let wrapped = layouts.apply(with_partials, &options.route_config);
    let with_active = match &options.current_path {
        Some(path) => mark_active_links(&wrapped, path),
        None => wrapped,
    };
    let with_head = inject_head_into_document(with_active);
    let full_html = inject_state_script(with_head, &collected.state);
    append_vary_partial(&mut options.headers);
    let mut builder = Response::builder()
        .status(options.status)
        .content_type("text/html; charset=utf-8");
    for (name, value) in &options.headers {
        builder = builder.header(name, value);
    }
    builder.body(full_html)
}

// [spec:frosh:req:partials.server-protocol]
pub fn render_partial_response(
    element: Element,
    layouts: &LayoutChain,
    assets: &AssetManifest,
    mut options: RenderOptions,
) -> Response {
    let collected = with_asset_manifest(assets, || collect_islands(|| render_element(element)));
    let locked = rewrite_img_locks(&collected.html, assets);
    let materialized = materialize_partial_markers(&locked);
    let (stripped, head_elements) = extract_head_templates(&materialized);
    let deduped_head = deduplicate_head_elements(head_elements);

    let regions_html = match parse_partial_regions(&stripped) {
        Ok(regions) if !regions.is_empty() => regions
            .into_iter()
            .map(|r| r.raw_html)
            .collect::<Vec<_>>()
            .join(""),
        _ => layouts.apply(stripped, &options.route_config),
    };

    let scoped_state = filter_state_to_html(&regions_html, &collected.state);
    let mut out = String::new();
    if !deduped_head.is_empty() {
        out.push_str("<template data-frosh-head-delta=\"true\">");
        for elem in deduped_head {
            out.push_str(&elem.raw);
        }
        out.push_str("</template>");
    }
    out.push_str(&regions_html);
    let final_html = inject_state_script(out, &scoped_state);

    append_vary_partial(&mut options.headers);
    let mut builder = Response::builder()
        .status(options.status)
        .content_type("text/html; charset=utf-8");
    for (name, value) in &options.headers {
        builder = builder.header(name, value);
    }
    builder.body(final_html)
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
