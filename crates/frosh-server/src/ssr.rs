use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;

use dioxus::prelude::Element;
use frosh_core::head::{
    deduplicate_head_elements, extract_head_templates, inject_head_into_document,
};
use frosh_core::island::{
    FroshPageState, collect_islands, format_state_script, inject_state_script,
};
use frosh_core::partial::{materialize_partial_markers, parse_partial_regions};
use poem::Response;
use poem::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};

use crate::active_links::mark_active_links;
use crate::fingerprint::{AssetManifest, rewrite_img_locks, with_asset_manifest};
use crate::layout::{LayoutChain, RouteConfig};

// [spec:frosh:req:islands.client-boot]
// [spec:frosh:req:islands.js-island]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientBootConfig {
    pub runtime_js: String,
    pub wasm_js: Option<String>,
    pub wasm_bg: Option<String>,
    pub js_islands: BTreeMap<String, String>,
}

fn parse_js_island_asset_name(url_path: &str) -> Option<String> {
    let rest = url_path.strip_prefix("/_frosh/js/")?;
    if rest
        .rsplit('/')
        .next()
        .is_some_and(|file| file.starts_with("chunk-"))
    {
        return None;
    }
    let stem = rest
        .strip_suffix(".js")
        .or_else(|| rest.strip_suffix(".mjs"))?;
    if stem.is_empty() {
        return None;
    }
    Some(stem.to_owned())
}

impl ClientBootConfig {
    pub fn from_manifest(assets: &AssetManifest) -> Option<Self> {
        let mut runtime_js = None;
        let mut wasm_js = None;
        let mut wasm_bg = None;
        let mut js_islands = BTreeMap::new();
        let mut keys: Vec<&String> = assets.iter().map(|(k, _)| k).collect();
        keys.sort();
        for key in keys {
            if key == "/_frosh/runtime.js" {
                runtime_js = Some(assets.asset(key));
            } else if let Some(name) = parse_js_island_asset_name(key) {
                js_islands.insert(name, assets.asset(key));
            } else if let Some(rest) = key.strip_prefix("/_frosh/")
                && !rest.contains('/')
            {
                if rest.ends_with("_bg.wasm") {
                    wasm_bg = Some(assets.asset(key));
                } else if rest.ends_with(".js") {
                    wasm_js = Some(assets.asset(key));
                }
            }
        }
        if runtime_js.is_none() && wasm_js.is_none() && js_islands.is_empty() {
            return None;
        }
        Some(Self {
            runtime_js: runtime_js.unwrap_or_else(|| "/_frosh/runtime.js".to_owned()),
            wasm_js,
            wasm_bg,
            js_islands,
        })
    }

    pub fn from_build_manifest(path: &Path) -> io::Result<Self> {
        let raw = fs::read_to_string(path)?;
        let json: frosh_core::serde_json::Value =
            frosh_core::serde_json::from_str(&raw).map_err(io::Error::other)?;
        let entries = json
            .get("entries")
            .and_then(|v| v.as_object())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing entries object"))?;

        let mut runtime_js = "/_frosh/runtime.js".to_owned();
        let mut wasm_js = None;
        let mut wasm_bg = None;
        let mut js_islands = BTreeMap::new();
        for (url_path, entry) in entries {
            let Some(hashed) = entry.get("hashed_path").and_then(|v| v.as_str()) else {
                continue;
            };
            if url_path == "/_frosh/runtime.js" {
                runtime_js = hashed.to_owned();
            } else if let Some(name) = parse_js_island_asset_name(url_path) {
                js_islands.insert(name, hashed.to_owned());
            } else if let Some(rest) = url_path.strip_prefix("/_frosh/")
                && !rest.contains('/')
            {
                if rest.ends_with("_bg.wasm") {
                    wasm_bg = Some(hashed.to_owned());
                } else if rest.ends_with(".js") {
                    wasm_js = Some(hashed.to_owned());
                }
            }
        }
        Ok(Self {
            runtime_js,
            wasm_js,
            wasm_bg,
            js_islands,
        })
    }

    pub fn render_boot_script(
        &self,
        has_islands: bool,
        has_client_nav: bool,
        csp_nonce: Option<&str>,
    ) -> Option<String> {
        self.render_boot_script_parts(has_islands, &[], has_client_nav, csp_nonce)
    }

    // [spec:frosh:req:islands.js-island]
    pub fn render_boot_script_for_state(
        &self,
        state: &FroshPageState,
        has_client_nav: bool,
        csp_nonce: Option<&str>,
    ) -> Option<String> {
        let has_rust_islands = !state.islands.is_empty();
        let js_modules: Vec<&str> = state.js_islands.iter().map(|i| i.module.as_str()).collect();
        self.render_boot_script_parts(has_rust_islands, &js_modules, has_client_nav, csp_nonce)
    }

    fn render_boot_script_parts(
        &self,
        has_rust_islands: bool,
        js_modules: &[&str],
        has_client_nav: bool,
        csp_nonce: Option<&str>,
    ) -> Option<String> {
        let has_js_islands = !js_modules.is_empty();
        if !has_rust_islands && !has_js_islands && !has_client_nav {
            return None;
        }
        let mut body = String::new();

        let need_js_runtime = has_js_islands || (has_client_nav && !self.js_islands.is_empty());
        let mut runtime_imports = Vec::new();
        if has_client_nav {
            runtime_imports.push("installClientNav");
        }
        if need_js_runtime {
            runtime_imports.push("hydrateJsIslands");
        }
        if !runtime_imports.is_empty() {
            body.push_str(&format!(
                "import{{{}}}from\"{}\";",
                runtime_imports.join(","),
                self.runtime_js
            ));
        }

        if need_js_runtime {
            let mut active_map: BTreeMap<&str, &str> = BTreeMap::new();
            if has_client_nav {
                for (name, url) in &self.js_islands {
                    active_map.insert(name.as_str(), url.as_str());
                }
            } else {
                for module in js_modules {
                    if let Some(url) = self.js_islands.get(*module) {
                        active_map.insert(*module, url.as_str());
                    }
                }
            }
            let manifest_json =
                frosh_core::serde_json::to_string(&active_map).unwrap_or_else(|_| "{}".to_owned());
            let safe_manifest = frosh_core::island::escape_json_for_script(&manifest_json);
            body.push_str(&format!(
                "window.__froshJsManifest=Object.assign(window.__froshJsManifest||{{}},{safe_manifest});"
            ));
        }

        if has_client_nav {
            body.push_str("installClientNav(window);");
        }

        if has_rust_islands && let Some(ref wasm_js) = self.wasm_js {
            body.push_str(&format!(
                "import init,{{frosh_hydrate_document,frosh_hydrate_root}}from\"{wasm_js}\";"
            ));
            if let Some(ref wasm_bg) = self.wasm_bg {
                body.push_str(&format!("await init({{module_or_path:\"{wasm_bg}\"}});"));
            } else {
                body.push_str("await init();");
            }
            body.push_str("window.__froshHydrateRoot=(r,s)=>frosh_hydrate_root(r,s);");
            body.push_str("frosh_hydrate_document();");
        } else if has_client_nav && let Some(ref wasm_js) = self.wasm_js {
            let init_arg = match self.wasm_bg {
                Some(ref wasm_bg) => format!("{{module_or_path:\"{wasm_bg}\"}}"),
                None => String::new(),
            };
            body.push_str(&format!(
                "let __w;window.__froshHydrateRoot=async(r,s)=>{{if(!__w)__w=import(\"{wasm_js}\").then(async m=>{{await m.default({init_arg});m.frosh_hydrate_document();return m;}});return(await __w).frosh_hydrate_root(r,s);}};"
            ));
        }

        if has_js_islands {
            body.push_str("await hydrateJsIslands(document,null,window.__froshJsManifest);");
        }

        if body.is_empty() {
            return None;
        }
        let nonce_attr = match csp_nonce {
            Some(n) if !n.is_empty() => format!(" nonce=\"{n}\""),
            _ => String::new(),
        };
        Some(format!(
            "<script type=\"module\"{nonce_attr}>{body}</script>"
        ))
    }
}

#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub route_config: RouteConfig,
    pub current_path: Option<String>,
    pub csp_nonce: Option<String>,
    pub client_boot: Option<ClientBootConfig>,
    pub(crate) shared_client_boot: Option<Arc<ClientBootConfig>>,
    pub ensure_doctype: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            route_config: RouteConfig::default(),
            current_path: None,
            csp_nonce: None,
            client_boot: None,
            shared_client_boot: None,
            ensure_doctype: false,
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

// [spec:frosh:req:ssr.render-html+1]
pub fn render_element(element: Element) -> String {
    dioxus_ssr::render_element(element)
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

fn extract_usize_attrs(html: &str, needle: &str) -> HashSet<usize> {
    let mut ids = HashSet::new();
    let mut pos = 0;
    while let Some(rel) = html[pos..].find(needle) {
        let start = pos + rel + needle.len();
        if let Some(end) = html[start..].find('"')
            && let Ok(id) = html[start..start + end].parse::<usize>()
        {
            ids.insert(id);
        }
        pos = start;
    }
    ids
}

fn filter_state_to_html(html: &str, state: &FroshPageState) -> FroshPageState {
    let active_ids = extract_usize_attrs(html, "data-frosh-id=\"");
    let active_js_ids = extract_usize_attrs(html, "data-frosh-js-id=\"");

    let islands: Vec<_> = state
        .islands
        .iter()
        .filter(|i| active_ids.contains(&i.id))
        .cloned()
        .collect();
    let js_islands: Vec<_> = state
        .js_islands
        .iter()
        .filter(|i| active_js_ids.contains(&i.id))
        .cloned()
        .collect();
    let mut referenced_signals = HashSet::new();
    for isl in &islands {
        collect_signal_refs(&isl.props, &mut referenced_signals);
    }
    for js_isl in &js_islands {
        collect_signal_refs(&js_isl.props, &mut referenced_signals);
    }
    let signals = state
        .signals
        .iter()
        .filter(|(k, _)| referenced_signals.contains(*k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    FroshPageState {
        islands,
        js_islands,
        signals,
    }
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
    let with_doc = frosh_core::unwrap_document_element(locked);
    let with_partials = materialize_partial_markers(&with_doc);
    let wrapped = layouts.apply(with_partials, &options.route_config);
    let with_active = match &options.current_path {
        Some(path) => mark_active_links(&wrapped, path),
        None => wrapped,
    };
    let with_head = inject_head_into_document(with_active);
    let has_client_nav = with_head.contains("f-client-nav");
    let fallback_boot;
    let effective_boot = if let Some(ref cfg) = options.client_boot {
        Some(cfg)
    } else if let Some(ref cfg) = options.shared_client_boot {
        Some(cfg.as_ref())
    } else {
        fallback_boot = ClientBootConfig::from_manifest(assets);
        fallback_boot.as_ref()
    };
    let state_script = format_state_script(&collected.state);
    let boot_script = effective_boot.and_then(|cfg| {
        cfg.render_boot_script_for_state(
            &collected.state,
            has_client_nav,
            options.csp_nonce.as_deref(),
        )
    });
    let full_html = finalize_page_html(
        with_head,
        state_script.as_deref(),
        boot_script.as_deref(),
        options.ensure_doctype,
    );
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

fn needs_doctype(html: &str) -> bool {
    let trimmed = html.trim_start();
    trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case("<html") && !trimmed.starts_with("<!")
}

fn finalize_page_html(
    html: String,
    state_script: Option<&str>,
    boot_script: Option<&str>,
    ensure_doctype: bool,
) -> String {
    let add_doctype = ensure_doctype && needs_doctype(&html);
    let state_str = state_script.unwrap_or("");
    let boot_str = boot_script.unwrap_or("");
    if !add_doctype && state_str.is_empty() && boot_str.is_empty() {
        return html;
    }

    let doctype = if add_doctype { "<!DOCTYPE html>" } else { "" };
    let mut out =
        String::with_capacity(doctype.len() + html.len() + state_str.len() + boot_str.len());
    out.push_str(doctype);

    if (!state_str.is_empty() || !boot_str.is_empty())
        && let Some(pos) = html.rfind("</body>")
    {
        out.push_str(&html[..pos]);
        out.push_str(state_str);
        out.push_str(boot_str);
        out.push_str(&html[pos..]);
    } else {
        out.push_str(&html);
        out.push_str(state_str);
        out.push_str(boot_str);
    }
    out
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

    // [spec:frosh:req:ssr.render-html+1/test]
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

    // [spec:frosh:req:islands.client-boot/test]
    #[tokio::test]
    async fn client_boot_injects_module_script_when_needed() {
        let mut manifest = crate::AssetManifest::default();
        manifest.insert("/_frosh/runtime.js", "rt123");
        manifest.insert("/_frosh/app.js", "js456");
        manifest.insert("/_frosh/app_bg.wasm", "ws789");

        let client = App::<()>::new()
            .asset_manifest(manifest)
            .with(crate::csp(crate::CspConfig::new("default-src 'self'")))
            .app_wrapper(|inner| format!("<html><body>{inner}</body></html>"))
            .get("/static", |ctx| async move {
                ctx.render(rsx! { p { "No scripts" } })
            })
            .get("/nav", |ctx| async move {
                ctx.render(rsx! {
                    nav { "f-client-nav": "true",
                        a { href: "/static", "Go" }
                    }
                })
            })
            .test_client();

        let plain = client.get("/static").send().await;
        plain.assert_status_is_ok();
        let plain_html = plain.0.into_body().into_string().await.unwrap();
        assert!(!plain_html.contains("<script"));

        let nav = client.get("/nav").send().await;
        nav.assert_status_is_ok();
        let nav_html = nav.0.into_body().into_string().await.unwrap();
        assert!(nav_html.contains("<script type=\"module\" nonce=\""));
        assert!(nav_html.contains("/_frosh/runtime.js?__frosh=rt123"));
        assert!(nav_html.contains("/_frosh/app.js?__frosh=js456"));
        assert!(nav_html.contains("/_frosh/app_bg.wasm?__frosh=ws789"));
        assert!(nav_html.contains("window.__froshHydrateRoot="));
        assert!(nav_html.contains("installClientNav(window)"));
        assert!(nav_html.contains("import(\"/_frosh/app.js?__frosh=js456\")"));
        assert!(!nav_html.contains("import init,"));
    }

    // [spec:frosh:req:ssr.context-layouts/test]
    #[tokio::test]
    async fn rsx_layouts_pair_get_page_and_wrap_errors() {
        #[derive(Clone, Default)]
        struct SiteState {
            lang: String,
            resource_title: Option<String>,
        }

        let router = crate::FsRouter::<SiteState>::default().route(
            crate::FsRoute::new("/:lang?/resource/:id")
                .with_middlewares(crate::middleware_fn(
                    |mut ctx: crate::Context<SiteState>| async move {
                        let lang = ctx.param("lang").unwrap_or("en").to_owned();
                        ctx.state_mut().lang = lang;
                        ctx.next().await
                    },
                ))
                .with_rsx_app_wrapper(|ctx, children| {
                    let lang = ctx.state().lang.clone();
                    let dir = if lang == "yi" { "rtl" } else { "ltr" };
                    let path = ctx.url().path().to_owned();
                    rsx! {
                        frosh_core::Document { lang: "{lang}", dir: "{dir}",
                            head {
                                title { "Site Default" }
                                link { rel: "canonical", href: "https://borealium.org{path}" }
                            }
                            body { {children} }
                        }
                    }
                })
                .with_rsx_layout(|ctx, children| {
                    let lang = ctx.state().lang.clone();
                    let q = ctx.query_param("q").unwrap_or_default();
                    rsx! {
                        div { class: "wrapper",
                            header {
                                span { class: "lang-badge", "{lang}" }
                                input { value: "{q}" }
                            }
                            main { {children} }
                        }
                    }
                })
                .with_page(|ctx| async move {
                    let title = ctx
                        .state()
                        .resource_title
                        .clone()
                        .unwrap_or_else(|| "Untitled".to_owned());
                    rsx! {
                        frosh_core::Head {
                            title { "{title} | Borealium" }
                        }
                        h1 { "{title}" }
                    }
                })
                .get(|mut ctx| async move {
                    let id = ctx.param("id").unwrap_or("").to_owned();
                    if id == "missing" {
                        return Err(crate::HttpError::not_found("no such resource").into());
                    }
                    ctx.state_mut().resource_title = Some(format!("Tool:{id}"));
                    ctx.page().await
                })
                .with_error_handler(|ctx, err| async move {
                    let lang = ctx.state().lang.clone();
                    let status = err.status().as_u16();
                    ctx.render_error(
                        &err,
                        rsx! {
                            frosh_core::Head {
                                title { "Error {status}" }
                            }
                            p { class: "err", "{lang}:{status}:{err}" }
                        },
                    )
                }),
        );

        let client = App::<SiteState>::new().fs_routes(router).test_client();

        let ok = client.get("/yi/resource/kbd?q=sami+voice").send().await;
        ok.assert_status_is_ok();
        let html = ok.0.into_body().into_string().await.unwrap();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<html lang=\"yi\" dir=\"rtl\">"));
        assert!(html.contains("<title>Tool:kbd | Borealium</title>"));
        assert!(!html.contains("<title>Site Default</title>"));
        assert!(html.contains("https://borealium.org/yi/resource/kbd"));
        assert!(html.contains("<span class=\"lang-badge\">yi</span>"));
        assert!(html.contains("value=\"sami voice\""));
        assert!(html.contains("<h1>Tool:kbd</h1>"));

        let nf = client.get("/se/resource/missing").send().await;
        nf.assert_status(StatusCode::NOT_FOUND);
        let err_html = nf.0.into_body().into_string().await.unwrap();
        assert!(err_html.starts_with("<!DOCTYPE html>"));
        assert!(err_html.contains("<html lang=\"se\" dir=\"ltr\">"));
        assert!(err_html.contains("<title>Error 404</title>"));
        assert!(err_html.contains("<span class=\"lang-badge\">se</span>"));
        assert!(err_html.contains("se:404:no such resource"));
    }

    // [spec:frosh:req:islands.js-island/test]
    #[tokio::test]
    async fn js_island_boot_omits_wasm_and_scopes_partials() {
        let mut manifest = crate::AssetManifest::default();
        manifest.insert("/_frosh/runtime.js", "rt1");
        manifest.insert("/_frosh/app.js", "wasm1");
        manifest.insert("/_frosh/app_bg.wasm", "bg1");
        manifest.insert("/_frosh/js/KeyboardPicker.js", "kp1");
        manifest.insert("/_frosh/js/UnusedChart.js", "uc1");

        let client = App::<()>::new()
            .asset_manifest(manifest)
            .with(crate::csp(crate::CspConfig::new("default-src 'self'")))
            .app_wrapper(|inner| format!("<html><body>{inner}</body></html>"))
            .get("/kbd", |ctx| async move {
                let sig = frosh_core::IslandSignal::named("kbd_layer", "default".to_owned());
                ctx.render(rsx! {
                    frosh_core::Partial { name: "main",
                        frosh_core::JsIsland {
                            module: "KeyboardPicker",
                            props: frosh_core::serde_json::json!({ "kbd": "sme", "layer": sig }),
                            ssr_html: Some("<div class=\"kbd\">SSR</div>".to_owned()),
                        }
                    }
                    frosh_core::JsIsland {
                        module: "UnusedChart",
                        props: frosh_core::serde_json::json!({}),
                    }
                })
            })
            .get("/kbd-only", |ctx| async move {
                ctx.render(rsx! {
                    frosh_core::JsIsland {
                        module: "KeyboardPicker",
                        props: frosh_core::serde_json::json!({ "kbd": "sme" }),
                    }
                })
            })
            .test_client();

        let only = client.get("/kbd-only").send().await;
        only.assert_status_is_ok();
        let only_html = only.0.into_body().into_string().await.unwrap();
        assert!(only_html.contains("hydrateJsIslands"));
        assert!(only_html.contains("/_frosh/js/KeyboardPicker.js?__frosh=kp1"));
        assert!(!only_html.contains("UnusedChart"));
        assert!(!only_html.contains("app_bg.wasm"));
        assert!(!only_html.contains("frosh_hydrate_document"));
        assert!(only_html.contains("<script type=\"module\" nonce=\""));

        let partial = client
            .get("/kbd")
            .header("Frosh-Partial", "true")
            .send()
            .await;
        partial.assert_status_is_ok();
        let partial_html = partial.0.into_body().into_string().await.unwrap();
        assert!(partial_html.contains("\"KeyboardPicker\""));
        assert!(!partial_html.contains("\"UnusedChart\""));
        assert!(partial_html.contains("\"kbd_layer\""));
    }
}
