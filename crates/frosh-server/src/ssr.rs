use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use dioxus::dioxus_vdom::CapturedError;
use dioxus::prelude::Element;
use frosh_core::head::{
    HeadElement, PageHead, deduplicate_head_elements, inject_head_into_document, inject_page_head,
};
use frosh_core::html_scan::{ShellEnds, Token, Tokens, shell_ends};
pub use frosh_core::island::render_element;
use frosh_core::island::{
    CollectedRender, FroshPageState, IslandIds, SlotTemplate, append_slot_templates,
    collect_islands, collect_islands_from, format_state_script,
};
use frosh_core::markers::RenderToken;
use frosh_core::partial::parse_partial_regions;
use frosh_core::serde_json::Value;
use poem::error::ResponseError;
use poem::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use poem::{Body, Response};

use crate::active_links::mark_active_links_owned;
pub use crate::boot::ClientBootConfig;
pub(crate) use crate::boot::{PreparedClientBoot, ScriptTiming};
use crate::error::HttpError;
use crate::fingerprint::{AssetManifest, rewrite_img_locks_owned, with_asset_manifest};
use crate::layout::{LayoutChain, RouteConfig};

#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub route_config: RouteConfig,
    pub current_path: Option<String>,
    pub csp_nonce: Option<String>,
    pub client_boot: Option<ClientBootConfig>,
    pub(crate) shared_client_boot: Option<Arc<PreparedClientBoot>>,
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

    /// Marks links as if the browser had asked for `path`, which is what they are
    /// compared with otherwise.
    pub fn current_path(mut self, path: impl Into<String>) -> Self {
        self.current_path = Some(path.into());
        self
    }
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

/// What the islands in a piece of HTML refer to.
#[derive(Default)]
struct IslandRefs {
    islands: HashSet<usize>,
    js_islands: HashSet<usize>,
    signals: HashSet<String>,
    slots: Vec<usize>,
}

impl IslandRefs {
    // [spec:frosh:req:ssr.html-scanning]
    fn scan_html(&mut self, html: &str, state: &FroshPageState) {
        let mut islands = HashSet::new();
        let mut js_islands = HashSet::new();
        for token in Tokens::new(html) {
            let Token::Open(tag) = token else {
                continue;
            };
            for attr in tag.attrs() {
                let ids = match attr.name {
                    "data-frosh-id" => &mut islands,
                    "data-frosh-js-id" => &mut js_islands,
                    _ => continue,
                };
                ids.extend(attr.value.parse::<usize>());
            }
        }
        for island in state.islands.iter().filter(|i| islands.contains(&i.id)) {
            self.scan_props(&island.props, state);
        }
        for island in state
            .js_islands
            .iter()
            .filter(|i| js_islands.contains(&i.id))
        {
            self.scan_props(&island.props, state);
        }
        self.islands.extend(islands);
        self.js_islands.extend(js_islands);
    }

    // [spec:frosh:req:islands.signal-sync+1]
    fn scan_props(&mut self, value: &Value, state: &FroshPageState) {
        match value {
            Value::Object(map) => {
                if let Some(id) = map.get("$frosh_signal").and_then(|v| v.as_str())
                    && self.signals.insert(id.to_owned())
                    && let Some(value) = state.signals.get(id)
                {
                    self.scan_props(value, state);
                }
                if let Some(id) = map.get("$frosh_slot").and_then(|v| v.as_u64()) {
                    self.slots.push(id as usize);
                }
                for value in map.values() {
                    self.scan_props(value, state);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.scan_props(item, state);
                }
            }
            _ => {}
        }
    }
}

/// Keeps the state and the slots that islands in `html` can reach, also through
/// a slot that is still closed.
// [spec:frosh:req:partials.slot-snapshots]
pub(crate) fn scope_to_html(
    html: &str,
    state: FroshPageState,
    slots: Vec<SlotTemplate>,
) -> (FroshPageState, Vec<SlotTemplate>) {
    let mut refs = IslandRefs::default();
    refs.scan_html(html, &state);
    let mut unused: HashMap<usize, SlotTemplate> =
        slots.into_iter().map(|slot| (slot.id, slot)).collect();
    let mut kept = Vec::new();
    while let Some(id) = refs.slots.pop() {
        if let Some(slot) = unused.remove(&id) {
            refs.scan_html(&slot.html, &state);
            kept.push(slot);
        }
    }

    let FroshPageState {
        mut islands,
        mut js_islands,
        mut signals,
    } = state;
    islands.retain(|island| refs.islands.contains(&island.id));
    js_islands.retain(|island| refs.js_islands.contains(&island.id));
    signals.retain(|id, _| refs.signals.contains(id));
    let state = FroshPageState {
        islands,
        js_islands,
        signals,
    };
    (state, kept)
}

pub(crate) fn resolve_client_boot(
    options: &RenderOptions,
    assets: &AssetManifest,
) -> Option<Arc<PreparedClientBoot>> {
    if let Some(config) = &options.client_boot {
        let config = config.clone().served_below(assets.base_path());
        return Some(Arc::new(PreparedClientBoot::new(config)));
    }
    options.shared_client_boot.clone().or_else(|| {
        ClientBootConfig::from_manifest(assets).map(|cfg| Arc::new(PreparedClientBoot::new(cfg)))
    })
}

/// Whether any element turns client navigation on. A page that only turns it
/// off, or that writes about it, needs no runtime.
// [spec:frosh:req:ssr.html-scanning]
pub(crate) fn opts_into_client_nav(html: &str) -> bool {
    Tokens::new(html).any(|token| match token {
        Token::Open(tag) => tag
            .attr("f-client-nav")
            .is_some_and(|attr| attr.value != "false"),
        _ => false,
    })
}

pub(crate) struct ComposedPage {
    pub(crate) html: String,
    pub(crate) state: FroshPageState,
    pub(crate) next_ids: IslandIds,
    pub(crate) has_client_nav: bool,
    /// The head elements of the shell that the page replaced, if client
    /// navigation can leave the page.
    pub(crate) shell_head: String,
    pub(crate) broken: Option<BrokenPage>,
}

/// `late_client_nav` tells whether something that is sent after the page can turn
/// client navigation on.
pub(crate) fn compose_page(
    build: impl FnOnce() -> Element,
    layouts: &LayoutChain,
    assets: &AssetManifest,
    options: &RenderOptions,
    late_client_nav: impl FnOnce() -> bool,
) -> ComposedPage {
    let collected = with_asset_manifest(assets, || collect_islands(|| render_element(build())));
    let broken = BrokenPage::check(&collected, options.current_path.as_deref());
    let with_slots = append_slot_templates(collected.html, &collected.slots);
    let locked = rewrite_img_locks_owned(with_slots, assets);
    let wrapped = layouts.apply(locked, &options.route_config);
    let with_active = match &options.current_path {
        Some(path) => mark_active_links_owned(wrapped, path),
        None => wrapped,
    };
    let has_client_nav = opts_into_client_nav(&with_active);
    let (html, shell_head) = if has_client_nav || late_client_nav() {
        let PageHead { html, replaced } = inject_page_head(with_active, collected.head);
        (html, replaced)
    } else {
        let html = inject_head_into_document(with_active, collected.head);
        (html, String::new())
    };
    ComposedPage {
        has_client_nav,
        shell_head,
        html,
        state: collected.state,
        next_ids: collected.next_ids,
        broken,
    }
}

impl ComposedPage {
    pub(crate) fn into_html(
        self,
        boot: Option<&PreparedClientBoot>,
        options: &RenderOptions,
        timing: ScriptTiming,
    ) -> String {
        let boot_script = boot.and_then(|boot| {
            boot.render_boot_script_for_state(
                &self.state,
                self.has_client_nav,
                &self.shell_head,
                options.csp_nonce.as_deref(),
                timing,
            )
        });
        let preload_links = boot.and_then(|boot| {
            let links = boot.render_preload_links(&self.state, self.has_client_nav)?;
            Some(links + &boot.config.render_island_preloads(&self.html))
        });
        finalize_page_html(
            self.html,
            preload_links.as_deref(),
            format_state_script(&self.state).as_deref(),
            boot_script.as_deref(),
            options.ensure_doctype,
        )
    }
}

pub(crate) fn render_page_fragment(
    element: Element,
    first_ids: IslandIds,
    assets: &AssetManifest,
    current_path: Option<&str>,
) -> CollectedRender {
    let mut collected = with_asset_manifest(assets, || {
        collect_islands_from(first_ids, || render_element(element))
    });
    let finish = |html: &mut String| {
        let locked = rewrite_img_locks_owned(std::mem::take(html), assets);
        *html = match current_path {
            Some(path) => mark_active_links_owned(locked, path),
            None => locked,
        };
    };
    finish(&mut collected.html);
    collected
        .slots
        .iter_mut()
        .for_each(|slot| finish(&mut slot.html));
    collected
}

/// Why a page is not whole. Marks its response, so that a handler which returns
/// it reaches the app's error handler.
#[derive(Clone)]
pub(crate) enum BrokenPage {
    Suspended,
    Failed(CapturedError),
}

impl BrokenPage {
    /// Also logs what each `ErrorBoundary` took, since such a page is whole.
    // [spec:frosh:req:ssr.suspended-components]
    // [spec:frosh:req:ssr.failed-components+1]
    // [spec:frosh:req:ssr.error-boundaries+1]
    pub(crate) fn check(render: &CollectedRender, path: Option<&str>) -> Option<Self> {
        for error in &render.taken_errors {
            tracing::error!(
                path,
                "an `ErrorBoundary` shows its fallback, because a component in it failed: {error:#}"
            );
        }
        let failed = render.error.clone().map(Self::Failed);
        failed.or_else(|| render.suspended.then_some(Self::Suspended))
    }

    /// An error page may show the error, so it does not repeat what Dioxus has
    /// logged about a component, unless the component chose the words.
    pub(crate) fn into_error(self) -> HttpError {
        match self {
            Self::Suspended => HttpError::internal(
                "a component suspended outside an island, and the server does not wait for it: \
                 await its data in the handler, or in a boundary of `ctx.render_stream`",
            ),
            Self::Failed(error) => match error.downcast_ref::<HttpError>() {
                Some(error) => HttpError::new(error.status, error.message.clone()),
                None => HttpError::internal("Internal Server Error"),
            },
        }
    }

    pub(crate) fn into_response(self, options: &RenderOptions) -> Response {
        let error = self.clone().into_error();
        let path = options.current_path.as_deref();
        match self {
            Self::Suspended => tracing::error!(path, "{error}"),
            Self::Failed(_) => tracing::error!(path, "a component failed, and its page with it"),
        }
        let mut response = error.as_response();
        response.extensions_mut().insert(self);
        response
    }
}

pub(crate) fn html_response(options: &RenderOptions, body: impl Into<Body>) -> Response {
    let mut headers = options.headers.clone();
    append_vary_partial(&mut headers);
    let mut builder = Response::builder()
        .status(options.status)
        .content_type("text/html; charset=utf-8");
    for (name, value) in &headers {
        builder = builder.header(name, value);
    }
    builder.body(body)
}

pub fn render_page_with_assets(
    element: Element,
    layouts: &LayoutChain,
    assets: &AssetManifest,
    options: RenderOptions,
) -> Response {
    let boot = resolve_client_boot(&options, assets);
    let page = compose_page(|| element, layouts, assets, &options, || false);
    if let Some(broken) = page.broken {
        return broken.into_response(&options);
    }
    let html = page.into_html(boot.as_deref(), &options, ScriptTiming::AfterDocument);
    html_response(&options, html)
}

// [spec:frosh:req:partials.server-protocol]
pub fn render_partial_response(
    element: Element,
    layouts: &LayoutChain,
    assets: &AssetManifest,
    options: RenderOptions,
) -> Response {
    let collected = with_asset_manifest(assets, || collect_islands(|| render_element(element)));
    if let Some(broken) = BrokenPage::check(&collected, options.current_path.as_deref()) {
        return broken.into_response(&options);
    }
    let html = render_partial_html(collected, layouts, assets, &options);
    html_response(&options, html)
}

// [spec:frosh:req:partials.layout-regions]
// [spec:frosh:req:partials.indicator-and-active-links+2]
pub(crate) fn render_partial_html(
    collected: CollectedRender,
    layouts: &LayoutChain,
    assets: &AssetManifest,
    options: &RenderOptions,
) -> String {
    let CollectedRender {
        mut html,
        state,
        mut slots,
        head,
        ..
    } = collected;
    let slot_htmls = slots.iter_mut().map(|slot| &mut slot.html);
    for html in std::iter::once(&mut html).chain(slot_htmls) {
        *html = rewrite_img_locks_owned(std::mem::take(html), assets);
    }
    let mut wrapped = layouts.apply(html, &options.route_config);
    if let Some(path) = &options.current_path {
        let slot_htmls = slots.iter_mut().map(|slot| &mut slot.html);
        for html in std::iter::once(&mut wrapped).chain(slot_htmls) {
            *html = mark_active_links_owned(std::mem::take(html), path);
        }
    }
    write_partial_body(wrapped, head, state, slots)
}

/// Writes the parts that a client navigation takes from `page`, or all of a
/// page without regions. The end of each part has a number that no HTML in it
/// can know, so the client needs no HTML parser to tell them apart.
// [spec:frosh:req:partials.response-parts]
pub(crate) fn write_partial_body(
    page: String,
    mut head: Vec<HeadElement>,
    state: FroshPageState,
    slots: Vec<SlotTemplate>,
) -> String {
    let part_end = format!("<!--{}-->", RenderToken::default().sign("frosh-part"));
    let mut content = match parse_partial_regions(&page) {
        Ok(regions) if !regions.is_empty() => regions
            .into_iter()
            .flat_map(|region| [region.raw_html, part_end.clone()])
            .collect(),
        _ => page + &part_end,
    };
    let (state, slots) = scope_to_html(&content, state, slots);
    if !slots.is_empty() {
        content = content + &append_slot_templates(String::new(), &slots) + &part_end;
    }
    if let Some(script) = format_state_script(&state) {
        content = content + &script + &part_end;
    }
    // The browser reads what islands have from the islands themselves, because
    // it knows which of them come into the page and which are there already.
    head.retain(|element| !element.is_in_island);
    let head = deduplicate_head_elements(head);
    if head.is_empty() {
        return content;
    }
    let elements: String = head.into_iter().map(|element| element.raw).collect();
    format!("<template data-frosh-head-delta=\"true\">{elements}</template>{part_end}{content}")
}

fn needs_doctype(html: &str) -> bool {
    let html = html.trim_start();
    matches!(Tokens::new(html).next(), Some(Token::Open(tag)) if tag.start == 0 && tag.is("html"))
}

fn finalize_page_html(
    html: String,
    preload_links: Option<&str>,
    state_script: Option<&str>,
    boot_script: Option<&str>,
    ensure_doctype: bool,
) -> String {
    let add_doctype = ensure_doctype && needs_doctype(&html);
    let preload_str = preload_links.unwrap_or("");
    let state_str = state_script.unwrap_or("");
    let boot_str = boot_script.unwrap_or("");
    let ends = if preload_str.is_empty() && state_str.is_empty() && boot_str.is_empty() {
        ShellEnds::default()
    } else {
        shell_ends(&html)
    };
    let head_pos = ends.head.filter(|_| !preload_str.is_empty());
    let body_pos = ends.body;
    if !add_doctype && head_pos.is_none() && state_str.is_empty() && boot_str.is_empty() {
        return html;
    }

    let doctype = if add_doctype { "<!DOCTYPE html>" } else { "" };
    let head_extra = if head_pos.is_some() {
        preload_str.len()
    } else {
        0
    };
    let mut out = String::with_capacity(
        doctype.len() + html.len() + head_extra + state_str.len() + boot_str.len(),
    );
    out.push_str(doctype);

    match (head_pos, body_pos) {
        (Some(hp), Some(bp)) if hp <= bp => {
            out.push_str(&html[..hp]);
            out.push_str(preload_str);
            out.push_str(&html[hp..bp]);
            out.push_str(state_str);
            out.push_str(boot_str);
            out.push_str(&html[bp..]);
        }
        (Some(hp), _) => {
            out.push_str(&html[..hp]);
            out.push_str(preload_str);
            out.push_str(&html[hp..]);
            out.push_str(state_str);
            out.push_str(boot_str);
        }
        (None, Some(bp)) => {
            out.push_str(&html[..bp]);
            out.push_str(state_str);
            out.push_str(boot_str);
            out.push_str(&html[bp..]);
        }
        (None, None) => {
            out.push_str(&html);
            out.push_str(state_str);
            out.push_str(boot_str);
        }
    }
    out
}

/// The parts of a `Frosh-Partial` response, as the client takes it apart.
#[cfg(test)]
pub(crate) fn partial_parts(body: &str) -> Vec<String> {
    let last_end = body.rfind("<!--frosh-part-").expect("no part has an end");
    let parts = body[..last_end].split(&body[last_end..]);
    parts.map(ToOwned::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use std::error::Error as StdError;
    use std::io;

    use dioxus::prelude::*;
    use frosh_core::markers::wrap_html;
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
                        ..RouteConfig::default()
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
    // [spec:frosh:req:ssr.head-dedup+1/test]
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

    // [spec:frosh:req:partials.page-head/test]
    #[tokio::test]
    async fn boot_names_the_head_a_page_replaced() -> Result<(), String> {
        struct Report {
            replaced: String,
            untitled_shell: String,
            without_nav: String,
        }

        async fn produce() -> Report {
            let mut manifest = crate::AssetManifest::default();
            manifest.insert("/_frosh/runtime.js", "rt1");
            let titled = App::<()>::new()
                .asset_manifest(manifest.clone())
                .rsx_app_wrapper(|_ctx, children| {
                    rsx! {
                        frosh_core::Document {
                            head {
                                title { "Shell & Co" }
                                meta { charset: "utf-8" }
                            }
                            body { {children} }
                        }
                    }
                })
                .get("/page", |ctx| async move {
                    ctx.render(rsx! {
                        frosh_core::Head { title { "Page" } }
                        nav { "f-client-nav": "true" }
                    })
                })
                .test_client();
            let untitled = App::<()>::new()
                .asset_manifest(manifest)
                .app_wrapper(|inner| format!("<html><head></head><body>{inner}</body></html>"))
                .get("/page", |ctx| async move {
                    ctx.render(rsx! {
                        frosh_core::Head { title { "Page" } }
                        header { "f-client-nav": "true" }
                    })
                })
                .get("/plain", |ctx| async move {
                    ctx.render(rsx! { frosh_core::Head { title { "Page" } } })
                })
                .test_client();
            let mut pages = Vec::new();
            for (client, path) in [
                (&titled, "/page"),
                (&untitled, "/page"),
                (&untitled, "/plain"),
            ] {
                let page = client.get(path).send().await;
                pages.push(page.0.into_body().into_string().await.unwrap());
            }
            let [replaced, untitled_shell, without_nav] = pages.try_into().unwrap();
            Report {
                replaced,
                untitled_shell,
                without_nav,
            }
        }

        fn assert_report(
            Report {
                replaced,
                untitled_shell,
                without_nav,
            }: Report,
        ) -> Result<(), String> {
            const GLOBAL: &str =
                r#"window.__froshShellHead="\u003ctitle\u003eShell &#38; Co\u003c/title\u003e";"#;
            const HEAD: &str = "<!--frosh-head--><title>Page</title><!--/frosh-head-->";
            if !replaced.contains(GLOBAL) || !replaced.contains(HEAD) {
                return Err(format!("expected {GLOBAL} and {HEAD} in {replaced}"));
            }
            if untitled_shell.contains("window.__froshShellHead=") || !untitled_shell.contains(HEAD)
            {
                return Err(format!(
                    "this shell had nothing to replace: {untitled_shell}"
                ));
            }
            if without_nav.contains("frosh-head") || !without_nav.contains("<title>Page</title>") {
                return Err(format!(
                    "a page that never swaps marks its head: {without_nav}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:islands.client-boot/test]
    #[tokio::test]
    async fn client_boot_injects_module_script_when_needed() {
        let mut manifest = crate::AssetManifest::default();
        manifest.insert("/_frosh/runtime.js", "rt123");
        manifest.insert("/_frosh/client.js", "js456");
        manifest.insert("/_frosh/client_bg.wasm", "ws789");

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
        assert!(nav_html.contains("/_frosh/client.js?__frosh=js456"));
        assert!(nav_html.contains("/_frosh/client_bg.wasm?__frosh=ws789"));
        assert!(nav_html.contains("window.__froshHydrateRoot="));
        assert!(nav_html.contains("installClientNav(window)"));
        assert!(nav_html.contains("import(\"/_frosh/client.js?__frosh=js456\")"));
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
        manifest.insert("/_frosh/client.js", "wasm1");
        manifest.insert("/_frosh/client_bg.wasm", "bg1");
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
        assert!(!only_html.contains("client_bg.wasm"));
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

    // [spec:frosh:req:islands.signal-sync+1/test]
    #[tokio::test]
    async fn partials_send_signals_inside_signals() -> Result<(), String> {
        struct Report {
            partial: String,
        }

        async fn produce() -> Report {
            let client = App::<()>::new()
                .get("/tasks", |ctx| async move {
                    let done = frosh_core::IslandSignal::named("done", true);
                    let tasks = frosh_core::IslandSignal::named("tasks", vec![done]);
                    let other = frosh_core::IslandSignal::named("other", 1);
                    ctx.render(rsx! {
                        frosh_core::Partial { name: "main",
                            frosh_core::JsIsland {
                                module: "Tasks",
                                props: frosh_core::serde_json::json!({ "tasks": tasks }),
                            }
                        }
                        frosh_core::JsIsland {
                            module: "Outside",
                            props: frosh_core::serde_json::json!({ "other": other }),
                        }
                    })
                })
                .test_client();
            let request = client.get("/tasks").header("Frosh-Partial", "true");
            let body = request.send().await.0.into_body();
            Report {
                partial: body.into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { partial }: Report) -> Result<(), String> {
            let signals = r#""signals":{"done":true,"tasks":[{"$frosh_signal":"done"}]}"#;
            if !partial.contains(signals) {
                return Err(format!("expected {signals} in {partial}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[component]
    fn ClosedShell(name: String, body: frosh_core::Slot) -> Element {
        frosh_core::island::render_island_boundary(
            "ClosedShell",
            None,
            None,
            frosh_core::serde_json::json!({ "name": name, "body": body }),
            name,
            |name: String| rsx! { b { "{name}" } },
        )
    }

    // [spec:frosh:req:partials.slot-snapshots/test]
    #[tokio::test]
    async fn partials_carry_slots_their_islands_can_show() -> Result<(), String> {
        struct Report {
            partials: Vec<String>,
            streamed_page: String,
        }

        fn nested_shells(name: &str) -> Element {
            let deep = frosh_core::Slot::from_element(rsx! {
                a { href: "/", "{name} deep" }
            });
            let body = frosh_core::Slot::from_element(rsx! {
                ClosedShell { name: "{name}-nested", body: deep }
            });
            rsx! { ClosedShell { name: "{name}", body } }
        }

        async fn produce() -> Report {
            let client = App::<()>::new()
                .compression(false)
                .get("/page", |ctx| async move {
                    ctx.render(rsx! {
                        {nested_shells("outside")}
                        frosh_core::Partial { name: "main", {nested_shells("inside")} }
                    })
                })
                .get("/stream", |ctx| async move {
                    ctx.render_stream(|suspense| {
                        let late =
                            suspense.boundary(rsx! { "wait" }, async { nested_shells("inside") });
                        rsx! {
                            {nested_shells("outside")}
                            frosh_core::Partial { name: "main", {late} }
                        }
                    })
                })
                .test_client();
            let mut partials = Vec::new();
            for path in ["/page", "/stream"] {
                let request = client.get(path).header("Frosh-Partial", "true");
                let body = request.send().await.0.into_body();
                partials.push(body.into_string().await.unwrap());
            }
            let streamed = client.get("/stream").send().await;
            Report {
                partials,
                streamed_page: streamed.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(
            Report {
                partials,
                streamed_page,
            }: Report,
        ) -> Result<(), String> {
            for html in partials.iter().chain([&streamed_page]) {
                let nested = html.matches(">inside deep</a></template>").count();
                let nested_state = html.contains(r#"inside-nested"#);
                if nested != 1 || !nested_state {
                    return Err(format!("a slot behind a closed slot is missing: {html}"));
                }
            }
            for html in &partials {
                if html.contains("outside")
                    || html.matches("<template data-frosh-slot").count() != 2
                {
                    return Err(format!("the partial leaks slots or islands: {html}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[test]
    fn needs_doctype_handles_multibyte_utf8_prefixes() -> Result<(), String> {
        struct Report {
            emoji: bool,
            bom: bool,
            html: bool,
            doctype: bool,
        }

        fn produce() -> Report {
            Report {
                emoji: super::needs_doctype("🎉🦀"),
                bom: super::needs_doctype("\u{feff}<html></html>"),
                html: super::needs_doctype("  <HTML><body>hi</body></HTML>"),
                doctype: super::needs_doctype("<!DOCTYPE html><html></html>"),
            }
        }

        fn assert_report(
            Report {
                emoji,
                bom,
                html,
                doctype,
            }: Report,
        ) -> Result<(), String> {
            if emoji {
                return Err("emoji prefix should not request doctype".to_owned());
            }
            if bom {
                return Err("bom prefix should not request doctype".to_owned());
            }
            if !html {
                return Err("ascii html prefix should request doctype".to_owned());
            }
            if doctype {
                return Err("existing doctype should not request another".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn noop_ssr_passes_reuse_input_buffer() {
        let html = String::from(concat!(
            "<html><head><title>t</title></head><body><a href=\"/other\">x</a>",
            "<img src=\"/unknown.png\"><p>frosh-partial:, data-frosh-id</p></body></html>",
        ));
        let ptr = html.as_ptr();

        let page = frosh_core::island::collect_islands(|| html);
        assert_eq!(page.html.as_ptr(), ptr);

        let mut manifest = crate::AssetManifest::default();
        manifest.insert("/known.png", "h");
        let after_img = crate::fingerprint::rewrite_img_locks_owned(page.html, &manifest);
        assert_eq!(after_img.as_ptr(), ptr);

        let after_links = crate::active_links::mark_active_links_owned(after_img, "/");
        assert_eq!(after_links.as_ptr(), ptr);

        let after_head = frosh_core::inject_head_into_document(after_links, page.head);
        assert_eq!(after_head.as_ptr(), ptr);
    }

    // [spec:frosh:req:ssr.html-scanning/test]
    #[tokio::test]
    async fn quoted_page_text_never_steers_the_shell() -> Result<(), String> {
        struct Report {
            prose: String,
            refused: String,
            framed: String,
        }

        async fn produce() -> Report {
            let mut manifest = crate::AssetManifest::default();
            manifest.insert("/_frosh/runtime.js", "rt");
            let client = App::<()>::new()
                .asset_manifest(manifest)
                .app_wrapper(|inner| {
                    format!("<html><head></HEAD><body>{inner}</BODY><!-- </body> --></html>")
                })
                .get("/prose", |ctx| async move {
                    ctx.render(rsx! { p { "Set f-client-nav on <body>" } })
                })
                .get("/refused", |ctx| async move {
                    ctx.render(rsx! { p { "f-client-nav": false, "x" } })
                })
                .get("/framed", |ctx| async move {
                    ctx.render(rsx! {
                        div {
                            "f-client-nav": "true",
                            dangerous_inner_html: "<iframe srcdoc='</head></body>'></iframe>",
                        }
                    })
                })
                .test_client();
            let page = async |path: &'static str| {
                let response = client.get(path).send().await;
                response
                    .0
                    .into_body()
                    .into_string()
                    .await
                    .unwrap_or_default()
            };
            Report {
                prose: page("/prose").await,
                refused: page("/refused").await,
                framed: page("/framed").await,
            }
        }

        fn assert_report(
            Report {
                prose,
                refused,
                framed,
            }: Report,
        ) -> Result<(), String> {
            for page in [prose, refused] {
                if page.contains("<script") || page.contains("modulepreload") {
                    return Err(format!("a page without client navigation got: {page}"));
                }
            }
            if !framed
                .contains("<iframe srcdoc='</head></body>'></iframe></div><script type=\"module\">")
            {
                return Err(format!(
                    "the boot script is not at the end of the body: {framed}"
                ));
            }
            if !framed.starts_with("<html><head><link rel=\"modulepreload\"")
                || !framed.ends_with("</script></BODY><!-- </body> --></html>")
            {
                return Err(format!("the shell's own tags were not used: {framed}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:ssr.html-scanning/test]
    #[tokio::test]
    async fn shell_title_comes_from_the_real_head() -> Result<(), String> {
        const SHELLS: [(&str, Option<&str>); 4] = [
            ("<HEAD><title>Shell</title></HEAD><body>", Some("Shell")),
            ("<head><title>Shell</title><body>", Some("Shell")),
            (
                "<head><!-- </head> --><title>Shell</title></head><body>",
                Some("Shell"),
            ),
            ("<body><header>H</header><title>No</title></head>", None),
        ];

        struct Report {
            pages: Vec<(Option<&'static str>, String)>,
        }

        async fn produce() -> Report {
            let mut manifest = crate::AssetManifest::default();
            manifest.insert("/_frosh/runtime.js", "rt1");
            let mut pages = Vec::new();
            for (shell, title) in SHELLS {
                let client = App::<()>::new()
                    .asset_manifest(manifest.clone())
                    .app_wrapper(move |inner| format!("<html>{shell}{inner}</body></html>"))
                    .get("/", |ctx| async move {
                        ctx.render(rsx! {
                            frosh_core::Head { title { "Page" } }
                            nav { "f-client-nav": "true" }
                        })
                    })
                    .test_client();
                let body = client.get("/").send().await.0.into_body();
                pages.push((title, body.into_string().await.unwrap()));
            }
            Report { pages }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            for (title, page) in pages {
                let global = title.map(|title| {
                    format!(r#"__froshShellHead="\u003ctitle\u003e{title}\u003c/title\u003e""#)
                });
                let is_named = global
                    .as_ref()
                    .map_or(!page.contains("window.__froshShellHead="), |global| {
                        page.contains(global)
                    });
                if !is_named {
                    return Err(format!("expected {global:?} in {page}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:ssr.html-scanning/test]
    #[tokio::test]
    async fn text_naming_an_island_id_sends_no_props() -> Result<(), String> {
        struct Report {
            partial: String,
        }

        async fn produce() -> Report {
            let client = App::<()>::new()
                .get("/", |ctx| async move {
                    ctx.render(rsx! {
                        frosh_core::JsIsland {
                            module: "Outside",
                            props: frosh_core::serde_json::json!({ "own": "outside" }),
                        }
                        frosh_core::Partial { name: "main",
                            p { dangerous_inner_html: "set data-frosh-js-id=\"0\" on it" }
                            frosh_core::JsIsland {
                                module: "Inside",
                                props: frosh_core::serde_json::json!({ "own": "inside" }),
                            }
                        }
                    })
                })
                .test_client();
            let request = client.get("/").header("Frosh-Partial", "true");
            let body = request.send().await.0.into_body();
            Report {
                partial: body.into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { partial }: Report) -> Result<(), String> {
            if !partial.contains(r#""own":"inside""#) || partial.contains(r#""own":"outside""#) {
                return Err(format!("only the region's island belongs here: {partial}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:security.forged-markers+1/test]
    #[tokio::test]
    async fn raw_html_cannot_pose_as_frosh_markup() -> Result<(), String> {
        const RAW: &str = concat!(
            "<template data-frosh-marker=\"head\"></template><title>Forged</title>",
            "<template data-frosh-marker=\"/head-0000000000000000\"></template>",
            "<!--/frosh-partial--><!--frosh-partial:main:replace-->",
            "<template data-frosh-marker=\"/partial-1\"></template>",
            "<template data-frosh-marker=\"js-island:0\"></template>",
            "<b data-frosh-js-island=\"Outside\" data-frosh-js-id=\"0\" DATA-FROSH-ID=0>x</b>",
            "<template data-frosh-slot=\"0\">x</template>",
            "<!--frosh-head--><!--frosh-island-head--><!--/frosh-head-->",
            "<template data-frosh-client-head=\"true\"><title>Forged</title></template>",
        );
        const DISARMED: &str = concat!(
            "<template data-frosh-marker=\"head\"></template><title>Forged</title>",
            "<template data-frosh-marker=\"/head-0000000000000000\"></template>",
            "<!-- /frosh-partial--><!-- frosh-partial:main:replace-->",
            "<template data-frosh-marker=\"/partial-1\"></template>",
            "<template data-frosh-marker=\"js-island:0\"></template>",
            "<b data-user-frosh-js-island=\"Outside\" data-user-frosh-js-id=\"0\" ",
            "DATA-user-FROSH-ID=0>x</b><template data-user-frosh-slot=\"0\">x</template>",
            "<!-- frosh-head--><!-- frosh-island-head--><!-- /frosh-head-->",
            "<template data-user-frosh-client-head=\"true\"><title>Forged</title></template>",
        );

        struct Report {
            page: String,
            partial: String,
            strings: String,
            wrapped_twice: String,
        }

        async fn produce() -> Report {
            let own = "<html><head><title>Own</title></head><body>";
            let client = App::<()>::new()
                .app_wrapper(move |inner| format!("{own}{inner}</body></html>"))
                .layout(|inner| format!("<aside>{RAW}</aside>{inner}"))
                .get("/strings", |ctx| async move { ctx.render_html(RAW) })
                .get("/", |ctx| async move {
                    let slot = frosh_core::Slot::from_element(rsx! {
                        i { dangerous_inner_html: RAW }
                    });
                    ctx.render(rsx! {
                        frosh_core::JsIsland {
                            module: "Outside",
                            props: frosh_core::serde_json::json!({ "own": "outside" }),
                        }
                        frosh_core::Partial { name: "main",
                            article { dangerous_inner_html: RAW }
                            ClosedShell { name: "inside", body: slot }
                        }
                    })
                })
                .test_client();
            let page = client.get("/").send().await;
            let partial = client.get("/").header("Frosh-Partial", "true").send().await;
            let strings = client.get("/strings").send().await;
            let region = "<!--frosh-partial:main:replace--><i data-frosh-id=\"0\"></i>";
            Report {
                page: page.0.into_body().into_string().await.unwrap(),
                partial: partial.0.into_body().into_string().await.unwrap(),
                strings: strings.0.into_body().into_string().await.unwrap(),
                wrapped_twice: wrap_html(region.to_owned(), |html| {
                    format!("{html}{region}<script>{html}</script>{html}")
                }),
            }
        }

        fn assert_report(
            Report {
                page,
                partial,
                strings,
                wrapped_twice,
            }: Report,
        ) -> Result<(), String> {
            let own = "<html><head><title>Own</title></head><body>";
            let around = format!("{own}<aside>{DISARMED}</aside>");
            if !page.starts_with(&around) {
                return Err(format!(
                    "the HTML of a layout passed for frosh's own: {page}"
                ));
            }
            if strings != format!("{around}{DISARMED}</body></html>") {
                return Err(format!("strings passed for frosh's own: {strings}"));
            }
            let region = "<!--frosh-partial:main:replace--><i data-frosh-id=\"0\"></i>";
            let copied = "<!-- frosh-partial:main:replace--><i data-user-frosh-id=\"0\"></i>";
            if wrapped_twice != format!("{region}{copied}<script>{region}</script>{region}") {
                return Err(format!("a layout got other HTML back: {wrapped_twice}"));
            }
            let content = format!("<!--frosh-partial:main:replace--><article>{DISARMED}</article>");
            let slot = format!("<template data-frosh-slot=\"0\"><i>{DISARMED}</i></template>");
            for html in [&page, &partial] {
                if html.matches(&content).count() != 1 || !html.contains(&slot) {
                    return Err(format!("raw HTML passed for frosh's own: {html}"));
                }
            }
            if !partial.starts_with(&content) || partial.contains(r#""own":"outside""#) {
                return Err(format!("raw HTML brought in what is outside: {partial}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:partials.response-parts/test]
    #[tokio::test]
    async fn partial_responses_end_each_part_alike() -> Result<(), String> {
        struct Report {
            rendered: Vec<String>,
            strings: Vec<String>,
            varies: bool,
        }

        async fn produce() -> Report {
            let client = App::<()>::new()
                .layout(|inner| format!("<nav></nav>{inner}"))
                .get("/", |ctx| async move {
                    let slot = frosh_core::Slot::from_element(rsx! { "slot" });
                    ctx.render(rsx! {
                        frosh_core::Head { title { "T" } }
                        frosh_core::Partial { name: "all",
                            ClosedShell { name: "shell", body: slot }
                        }
                    })
                })
                .get(
                    "/strings",
                    |ctx| async move { ctx.render_html("<p>text</p>") },
                )
                .test_client();
            let rendered = client.get("/").header("Frosh-Partial", "true").send().await;
            let strings = client
                .get("/strings")
                .header("Frosh-Partial", "true")
                .send();
            let strings = strings.await.0;
            let varies = strings.headers().contains_key(header::VARY);
            let rendered = rendered.0.into_body().into_string().await.unwrap();
            let strings = strings.into_body().into_string().await.unwrap();
            Report {
                rendered: super::partial_parts(&rendered),
                strings: super::partial_parts(&strings),
                varies,
            }
        }

        fn assert_report(
            Report {
                rendered,
                strings,
                varies,
            }: Report,
        ) -> Result<(), String> {
            let starts = [
                "<template data-frosh-head-delta=\"true\"><title>",
                "<!--frosh-partial:all:replace--><frosh-island ",
                "<template data-frosh-slot=\"0\">slot</template>",
                "<script id=\"__FROSH_STATE__\" type=\"application/json\">{",
            ];
            let mut pairs = rendered.iter().zip(starts);
            let in_order = pairs.all(|(part, start)| part.starts_with(start));
            if rendered.len() != starts.len() || !in_order {
                return Err(format!("expected parts {starts:?} in {rendered:?}"));
            }
            if strings != ["<nav></nav><p>text</p>"] || !varies {
                return Err(format!("a page without regions is one part: {strings:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
