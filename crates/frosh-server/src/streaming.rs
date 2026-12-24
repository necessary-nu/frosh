use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use dioxus::prelude::*;
use frosh_core::html_scan::{Edits, Tag, Token, Tokens, shell_ends};
use frosh_core::island::{
    CollectedRender, FroshPageState, IslandIds, append_slot_templates, collect_islands,
};
use frosh_core::markers::RenderToken;
use poem::{Body, Response};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_stream::wrappers::ReceiverStream;

use crate::context::BoxFuture;
use crate::fingerprint::{AssetManifest, with_asset_manifest};
use crate::layout::LayoutChain;
use crate::panics::{self, Panicked};
use crate::ssr::{
    BrokenPage, PreparedClientBoot, RenderOptions, ScriptTiming, compose_page, html_response,
    opts_into_client_nav, render_element, render_page_fragment, render_page_with_assets,
    render_partial_html, resolve_client_boot, scope_to_html,
};

struct PendingBoundary {
    id: usize,
    future: BoxFuture<'static, Element>,
}

#[derive(Default)]
struct Boundaries {
    next_id: usize,
    pending: Vec<PendingBoundary>,
    is_closed: bool,
}

/// The start tag of a boundary's placeholder, and the boundary's id.
fn read_placeholder<'a>(page: RenderToken, token: &Token<'a>) -> Option<(Tag<'a>, usize)> {
    let Token::Open(tag) = token else {
        return None;
    };
    let name = tag.attr("data-frosh-suspense")?.value;
    Some((*tag, page.read(name)?.parse().ok()?))
}

/// Creates a page's boundaries. A boundary's future may use a clone of it to
/// create further ones in the content it resolves to.
#[derive(Clone, Default)]
pub struct SuspenseCollector {
    boundaries: Arc<Mutex<Boundaries>>,
    token: RenderToken,
}

impl SuspenseCollector {
    // [spec:frosh:req:ssr.streaming-suspense]
    // [spec:frosh:req:ssr.nested-boundaries+1]
    pub fn boundary<Fut>(&self, fallback: Element, task: Fut) -> Element
    where
        Fut: Future<Output = Element> + Send + 'static,
    {
        let mut boundaries = self.lock();
        let id = boundaries.next_id;
        boundaries.next_id += 1;
        if boundaries.is_closed {
            tracing::error!(
                "a boundary was created after its page was sent, so it keeps its fallback"
            );
        } else {
            boundaries.pending.push(PendingBoundary {
                id,
                future: Box::pin(task),
            });
        }
        drop(boundaries);

        let name = self.token.sign(id);
        rsx! {
            div {
                id: "__frosh_s_{name}",
                "data-frosh-suspense": "{name}",
                {fallback}
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, Boundaries> {
        self.boundaries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes the boundaries that have a placeholder in `html`. The others wait
    /// for the content that will hold theirs.
    // [spec:frosh:req:ssr.html-scanning]
    fn take_placed<'a>(&self, html: impl IntoIterator<Item = &'a str>) -> Vec<PendingBoundary> {
        let mut boundaries = self.lock();
        if boundaries.pending.is_empty() {
            return Vec::new();
        }
        let placed_ids: HashSet<usize> = html
            .into_iter()
            .flat_map(Tokens::new)
            .filter_map(|token| read_placeholder(self.token, &token))
            .map(|(_, id)| id)
            .collect();
        let (placed, waiting) = std::mem::take(&mut boundaries.pending)
            .into_iter()
            .partition(|boundary| placed_ids.contains(&boundary.id));
        boundaries.pending = waiting;
        placed
    }

    fn has_pending(&self) -> bool {
        !self.lock().pending.is_empty()
    }

    /// Refuses further boundaries and drops the pending ones, whose futures
    /// can own a clone of this collector and so keep each other alive.
    fn close(&self) {
        let mut boundaries = self.lock();
        boundaries.is_closed = true;
        let pending = std::mem::take(&mut boundaries.pending);
        drop(boundaries);
        drop(pending);
    }
}

// [spec:frosh:req:ssr.async-pages]
pub async fn render_async_page<Fut>(
    page: Fut,
    layouts: &LayoutChain,
    assets: &AssetManifest,
    options: RenderOptions,
) -> Response
where
    Fut: Future<Output = Element>,
{
    let element = page.await;
    render_page_with_assets(element, layouts, assets, options)
}

/// Resolves a page's boundaries concurrently, in completion order. Those in a
/// boundary's content follow it. Dropping it aborts the ones still running.
struct BoundaryRenders {
    collector: SuspenseCollector,
    tasks: JoinSet<(usize, Result<CollectedRender, Panicked>)>,
    next_ids: Arc<Mutex<IslandIds>>,
    assets: AssetManifest,
    current_path: Option<String>,
}

impl Drop for BoundaryRenders {
    fn drop(&mut self) {
        self.collector.close();
    }
}

impl BoundaryRenders {
    fn new(assets: &AssetManifest, current_path: Option<&str>) -> Self {
        Self {
            collector: SuspenseCollector::default(),
            tasks: JoinSet::new(),
            next_ids: Arc::default(),
            assets: assets.clone(),
            current_path: current_path.map(ToOwned::to_owned),
        }
    }

    fn start<'a>(&mut self, shell: impl IntoIterator<Item = &'a str>, first_ids: IslandIds) {
        self.next_ids = Arc::new(Mutex::new(first_ids));
        self.start_placed(shell);
    }

    // [spec:frosh:req:ssr.nested-boundaries+1]
    fn start_placed<'a>(&mut self, html: impl IntoIterator<Item = &'a str>) {
        for boundary in self.collector.take_placed(html) {
            let next_ids = Arc::clone(&self.next_ids);
            let assets = self.assets.clone();
            let current_path = self.current_path.clone();
            self.tasks.spawn(async move {
                let rendered = panics::catch(async {
                    let element = boundary.future.await;
                    let mut next_ids = next_ids.lock().unwrap_or_else(|e| e.into_inner());
                    let rendered =
                        render_page_fragment(element, *next_ids, &assets, current_path.as_deref());
                    *next_ids = rendered.next_ids;
                    rendered
                });
                (boundary.id, rendered.await)
            });
        }
    }

    // [spec:frosh:req:app.panics]
    // [spec:frosh:req:ssr.suspended-components]
    // [spec:frosh:req:ssr.failed-components+1]
    async fn next(&mut self) -> Option<(usize, CollectedRender)> {
        loop {
            let Ok((id, rendered)) = self.tasks.join_next().await? else {
                continue;
            };
            let rendered = match rendered {
                Ok(rendered) => rendered,
                Err(Panicked { hint }) => {
                    tracing::error!(hint, "a streamed boundary panicked, and keeps its fallback");
                    continue;
                }
            };
            match BrokenPage::check(&rendered, self.current_path.as_deref()) {
                Some(BrokenPage::Suspended) => tracing::error!(
                    "a component in a streamed boundary suspended, so the boundary keeps its \
                     fallback: await the data in the boundary's future"
                ),
                Some(BrokenPage::Failed(_)) => tracing::error!(
                    "a component in a streamed boundary failed, so the boundary keeps its fallback"
                ),
                None => {
                    self.start_placed(html_parts(&rendered));
                    return Some((id, rendered));
                }
            }
        }
    }
}

/// The content of a render and of the slots in it, which it keeps apart.
fn html_parts(rendered: &CollectedRender) -> impl Iterator<Item = &str> {
    let slots = rendered.slots.iter().map(|slot| slot.html.as_str());
    std::iter::once(rendered.html.as_str()).chain(slots)
}

/// What becomes of the placeholder of a boundary without content.
#[derive(Clone, Copy)]
enum Unresolved {
    /// The browser puts the content there once it arrives.
    Keep,
    /// None will arrive, and the page that gets this may have the same ids.
    ShowFallback,
}

/// Boundary contents to put in place of their placeholders.
struct Fill<'a> {
    token: RenderToken,
    resolved: &'a HashMap<usize, String>,
    unresolved: Unresolved,
}

impl Fill<'_> {
    /// Fills the placeholders in `html`, also where one boundary's content holds
    /// another's. `None` when nothing changes.
    // [spec:frosh:req:ssr.streaming-late-content]
    // [spec:frosh:req:ssr.nested-boundaries+1]
    // [spec:frosh:req:ssr.html-scanning]
    fn apply(&self, html: &str) -> Option<String> {
        self.apply_within(html, &mut Vec::new())
    }

    /// `around` are the boundaries whose content `html` is in. One of them
    /// inside its own content counts as unresolved, or this would never end.
    fn apply_within(&self, html: &str, around: &mut Vec<usize>) -> Option<String> {
        let mut edits = Edits::new(html);
        let mut tokens = Tokens::new(html);
        while let Some(token) = tokens.next() {
            let Some((open, id)) = read_placeholder(self.token, &token) else {
                continue;
            };
            let content = self.resolved.get(&id).filter(|_| !around.contains(&id));
            match (content, self.unresolved) {
                (Some(content), _) => {
                    if let Some(close) = tokens.close_of(open) {
                        around.push(id);
                        let filled = self.apply_within(content, around);
                        around.pop();
                        edits
                            .replace(open.start..close.end)
                            .push_str(filled.as_ref().unwrap_or(content));
                    }
                }
                (None, Unresolved::ShowFallback) => {
                    edits.replace(open.start..open.end).push_str("<div>");
                }
                (None, Unresolved::Keep) => {}
            }
        }
        edits.finish()
    }
}

fn extend_state(page: &mut FroshPageState, part: FroshPageState) {
    page.islands.extend(part.islands);
    page.js_islands.extend(part.js_islands);
    page.signals.extend(part.signals);
}

fn split_before_body_close(mut html: String) -> (String, String) {
    if let Some(pos) = shell_ends(&html).body {
        let tail = html.split_off(pos);
        (html, tail)
    } else {
        (html, String::new())
    }
}

// [spec:frosh:req:ssr.streaming-late-content]
// [spec:frosh:req:security.inserted-html+1]
fn format_boundary_chunk(name: &str, resolved_html: &str, csp_nonce: Option<&str>) -> String {
    let nonce_attr = match csp_nonce {
        Some(n) if !n.is_empty() => {
            let escaped = n
                .replace('&', "&amp;")
                .replace('"', "&quot;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            format!(" nonce=\"{escaped}\"")
        }
        _ => String::new(),
    };
    // An island that hydrates later copies its slots from their templates, so
    // the content goes there as well as into the page. js/own_markup.js tells what
    // the set of nodes is for, and js/runtime.js what is in the map of islands. No
    // page has them before frosh has started, but any element can have their names.
    // An image with a name can also be, say, `document.getElementById`.
    format!(
        "<template id=\"__frosh_r_{name}\">{resolved_html}</template><script{nonce_attr}>(function(d,D){{\
         var t=D.getElementById.call(d,\"__frosh_r_{name}\");if(!t)return;\
         function all(r,q){{return(r===d?D:r).querySelectorAll.call(r,q);}}\
         (function swap(r){{all(r,\"#__frosh_s_{name}\").forEach(function(s){{\
         s.querySelectorAll(\"[data-frosh-island],[data-frosh-js-island]\").forEach(function(e){{\
         var i=window.__froshIslands,m=i instanceof WeakMap&&i.get(e);if(m)m.cleanup();}});\
         var c=t.content.cloneNode(true),o=window.__froshOwnNodes;\
         if(o instanceof WeakSet)for(var w=D.createTreeWalker.call(d,c,129);w.nextNode();)o.add(w.currentNode);\
         s.replaceWith(c);}});\
         all(r,\"template[data-frosh-slot]\").forEach(function(p){{swap(p.content);}});\
         }})(d);t.remove();}})(document,Document.prototype);</script>"
    )
}

// [spec:frosh:req:ssr.streaming-suspense]
// [spec:frosh:req:ssr.streaming-pipeline]
// [spec:frosh:req:ssr.streaming-islands]
pub fn render_streaming_response<F>(
    build_shell: F,
    layouts: &LayoutChain,
    assets: &AssetManifest,
    options: RenderOptions,
) -> Response
where
    F: FnOnce(&SuspenseCollector) -> Element,
{
    let boot = resolve_client_boot(&options, assets);
    let mut renders = BoundaryRenders::new(assets, options.current_path.as_deref());
    let collector = &renders.collector;
    let mut shell = compose_page(
        || build_shell(collector),
        layouts,
        assets,
        &options,
        || collector.has_pending(),
    );
    if let Some(broken) = shell.broken {
        return broken.into_response(&options);
    }
    renders.start([shell.html.as_str()], shell.next_ids);
    let shell_head = (!shell.has_client_nav).then(|| std::mem::take(&mut shell.shell_head));
    if renders.tasks.is_empty() {
        let html = shell.into_html(boot.as_deref(), &options, ScriptTiming::AfterDocument);
        return html_response(&options, html);
    }

    let has_islands = !shell.state.islands.is_empty();
    let shell_html = shell.into_html(boot.as_deref(), &options, ScriptTiming::Immediate);
    let (tx, rx) = mpsc::channel::<Result<Vec<u8>, io::Error>>(16);
    tokio::spawn(send_streamed_page(
        tx,
        shell_html,
        renders,
        boot,
        has_islands,
        shell_head,
        options.csp_nonce.clone(),
    ));
    html_response(&options, Body::from_bytes_stream(ReceiverStream::new(rx)))
}

/// `shell_head` waits for a boundary that turns client navigation on.
async fn send_streamed_page(
    tx: mpsc::Sender<Result<Vec<u8>, io::Error>>,
    shell_html: String,
    mut renders: BoundaryRenders,
    boot: Option<Arc<PreparedClientBoot>>,
    mut has_islands: bool,
    mut shell_head: Option<String>,
    csp_nonce: Option<String>,
) {
    let (head_chunk, tail_chunk) = split_before_body_close(shell_html);
    if tx.send(Ok(head_chunk.into_bytes())).await.is_err() {
        return;
    }
    let token = renders.collector.token;
    let mut sent = HashMap::new();
    let mut sent_state = FroshPageState::default();
    loop {
        let rendered = tokio::select! {
            biased;
            _ = tx.closed() => return,
            next = renders.next() => next,
        };
        let Some((id, rendered)) = rendered else {
            break;
        };
        let mut html = append_slot_templates(rendered.html.clone(), &rendered.slots);
        let mut state = rendered.state.clone();
        // A slot can show a boundary again whose content was sent before, and
        // the browser fills only the placeholders it has at that time.
        let fill = Fill {
            token,
            resolved: &sent,
            unresolved: Unresolved::Keep,
        };
        if let Some(filled) = fill.apply(&html) {
            let (shown_again, _) = scope_to_html(&filled, sent_state.clone(), Vec::new());
            extend_state(&mut state, shown_again);
            html = filled;
        }
        sent.insert(id, rendered.html);
        extend_state(&mut sent_state, rendered.state);
        let shell_head = shell_head.take_if(|_| opts_into_client_nav(&html));
        let mut chunk = format_boundary_chunk(&token.sign(id), &html, csp_nonce.as_deref());
        let script = boot.as_ref().and_then(|boot| {
            boot.render_boundary_script(
                &state,
                has_islands,
                shell_head.as_deref(),
                csp_nonce.as_deref(),
            )
        });
        has_islands |= !state.islands.is_empty();
        chunk.push_str(script.as_deref().unwrap_or_default());
        if tx.send(Ok(chunk.into_bytes())).await.is_err() {
            return;
        }
    }
    if !tail_chunk.is_empty() {
        let _ = tx.send(Ok(tail_chunk.into_bytes())).await;
    }
}

/// The body of a `Frosh-Partial` response, still to be rendered. The response
/// has it as an extension too, so that the status can wait for it.
#[derive(Clone)]
pub(crate) struct PendingPartial(Arc<Mutex<Option<BoxFuture<'static, String>>>>);

impl PendingPartial {
    /// The body, unless it was read from the response before.
    pub(crate) async fn render(self) -> Option<String> {
        let render = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        Some(render?.await)
    }
}

/// Answers a `Frosh-Partial` request for a streamed page. The client swaps
/// whole regions, so the body is held until every boundary is in place.
// [spec:frosh:req:ssr.streaming-pipeline]
pub(crate) fn render_streamed_partial_response<F>(
    build_shell: F,
    layouts: &LayoutChain,
    assets: &AssetManifest,
    options: RenderOptions,
) -> Response
where
    F: FnOnce(&SuspenseCollector) -> Element,
{
    // The links of the whole response are marked at its end.
    let mut renders = BoundaryRenders::new(assets, None);
    let shell = with_asset_manifest(assets, || {
        collect_islands(|| render_element(build_shell(&renders.collector)))
    });
    if let Some(broken) = BrokenPage::check(&shell, options.current_path.as_deref()) {
        return broken.into_response(&options);
    }
    renders.start(html_parts(&shell), shell.next_ids);
    let layouts = layouts.clone();
    let assets = assets.clone();
    let body_options = options.clone();
    let body = async move {
        let mut page = shell;
        let mut resolved = HashMap::new();
        // By number, since their order of completion changes with every request.
        let mut heads = BTreeMap::new();
        while let Some((id, rendered)) = renders.next().await {
            extend_state(&mut page.state, rendered.state);
            page.slots.extend(rendered.slots);
            heads.insert(id, rendered.head);
            resolved.insert(id, rendered.html);
        }
        page.head.extend(heads.into_values().flatten());
        let fill = Fill {
            token: renders.collector.token,
            resolved: &resolved,
            unresolved: Unresolved::ShowFallback,
        };
        let slots = page.slots.iter_mut().map(|slot| &mut slot.html);
        for html in std::iter::once(&mut page.html).chain(slots) {
            if let Some(filled) = fill.apply(html) {
                *html = filled;
            }
        }
        render_partial_html(page, &layouts, &assets, &body_options)
    };
    let pending = PendingPartial(Arc::new(Mutex::new(Some(Box::pin(body)))));
    let read_early = pending.clone();
    let stream = futures_util::stream::once(async {
        Ok::<_, io::Error>(read_early.render().await.unwrap_or_default())
    });
    let mut response = html_response(&options, Body::from_bytes_stream(stream));
    response.extensions_mut().insert(pending);
    response
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use dioxus::prelude::*;
    use frosh_core::JsIsland;
    use frosh_core::serde_json::json;
    use futures_util::StreamExt;
    use poem::http::header;
    use tokio::sync::Notify;

    use super::SuspenseCollector;
    use crate::App;
    use crate::ssr::partial_parts;

    // [spec:frosh:req:ssr.async-pages/test]
    #[tokio::test]
    async fn async_page_awaits_server_data_before_rendering() {
        let client = App::<()>::new()
            .app_wrapper(|inner| format!("<html><body>{inner}</body></html>"))
            .page("/user", |_ctx| async {
                tokio::time::sleep(Duration::from_millis(5)).await;
                let username = "Ada Lovelace";
                rsx! { h1 { "Welcome {username}" } }
            })
            .test_client();

        let res = client.get("/user").send().await;
        res.assert_status_is_ok();
        res.assert_header(header::CONTENT_TYPE, "text/html; charset=utf-8");
        res.assert_text("<html><body><h1>Welcome Ada Lovelace</h1></body></html>")
            .await;
    }

    // [spec:frosh:req:ssr.streaming-suspense/test]
    #[tokio::test]
    async fn streaming_ssr_flushes_shell_and_boundaries() {
        let client = App::<()>::new()
            .app_wrapper(|inner| format!("<!doctype html><html><body>{inner}</body></html>"))
            .get("/stream", |ctx| async move {
                ctx.render_stream(|suspense| {
                    let slow = suspense.boundary(rsx! { span { "loading-slow" } }, async {
                        tokio::time::sleep(Duration::from_millis(45)).await;
                        rsx! { p { "SLOW-DONE" } }
                    });
                    let fast = suspense.boundary(rsx! { span { "loading-fast" } }, async {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        rsx! { p { "FAST-DONE" } }
                    });
                    rsx! {
                        main {
                            h1 { "Shell" }
                            {slow}
                            {fast}
                        }
                    }
                })
            })
            .test_client();

        let res = client.get("/stream").send().await;
        res.assert_status_is_ok();
        res.assert_header(header::CONTENT_TYPE, "text/html; charset=utf-8");
        let html = res.0.into_body().into_string().await.unwrap();

        let shell_pos = html.find("<h1>Shell</h1>").unwrap();
        let fast_pos = html.find("FAST-DONE").unwrap();
        let slow_pos = html.find("SLOW-DONE").unwrap();
        let close_pos = html.rfind("</body></html>").unwrap();

        assert!(html.contains("loading-slow"));
        assert!(html.contains("loading-fast"));
        assert!(shell_pos < fast_pos);
        assert!(fast_pos < slow_pos);
        assert!(slow_pos < close_pos);
    }

    #[tokio::test]
    async fn streaming_fast_paths_empty_and_aborts_on_drop() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let direct = App::<()>::new()
            .app_wrapper(|inner| format!("<html><body>{inner}</body></html>"))
            .get("/plain", |ctx| async move {
                ctx.render_stream(|_suspense| rsx! { p { "NoBoundaries" } })
            })
            .test_client();
        direct
            .get("/plain")
            .send()
            .await
            .assert_text("<html><body><p>NoBoundaries</p></body></html>")
            .await;

        struct DropSignal(Arc<AtomicBool>, Arc<Notify>);
        impl Drop for DropSignal {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
                self.1.notify_one();
            }
        }

        let started = Arc::new(Notify::new());
        let cancelled = Arc::new(AtomicBool::new(false));
        let notified = Arc::new(Notify::new());
        let started_clone = Arc::clone(&started);
        let cancelled_clone = Arc::clone(&cancelled);
        let notified_clone = Arc::clone(&notified);

        let app = App::<()>::new()
            .compression(false)
            .app_wrapper(|inner| format!("<html><body>{inner}</body></html>"))
            .get("/abort", move |ctx| {
                let s = Arc::clone(&started_clone);
                let c = Arc::clone(&cancelled_clone);
                let n = Arc::clone(&notified_clone);
                async move {
                    ctx.render_stream(|suspense| {
                        let slow = suspense.boundary(rsx! { span { "wait" } }, async move {
                            let _guard = DropSignal(c, n);
                            s.notify_one();
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            rsx! { p { "never" } }
                        });
                        rsx! { main { {slow} } }
                    })
                }
            })
            .test_client();

        let res = app.get("/abort").send().await;
        res.assert_status_is_ok();
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .expect("boundary future should start");
        drop(res);

        tokio::time::timeout(Duration::from_secs(2), notified.notified())
            .await
            .expect("boundary future should abort promptly when response drops");
        assert!(cancelled.load(Ordering::SeqCst));
    }

    #[component]
    fn ProbeIsland(label: String, slot: Option<frosh_core::Slot>) -> Element {
        frosh_core::island::render_island_boundary(
            "Probe",
            None,
            None,
            json!({ "label": label }),
            slot,
            |slot: Option<frosh_core::Slot>| {
                let slot = slot.map(|slot| rsx! { frosh_core::SlotView { slot } });
                rsx! { b { {slot} } }
            },
        )
    }

    fn boot_manifest() -> crate::AssetManifest {
        let mut manifest = crate::AssetManifest::default();
        manifest.insert("/_frosh/runtime.js", "rt1");
        manifest.insert("/_frosh/client.js", "js1");
        manifest.insert("/_frosh/client_bg.wasm", "bg1");
        manifest.insert("/_frosh/js/Chart.js", "ch1");
        manifest.insert("/styles.css", "css1");
        manifest
    }

    // [spec:frosh:req:ssr.streaming-islands/test]
    #[tokio::test]
    async fn streamed_islands_boot_early_with_own_props() -> Result<(), String> {
        struct Report {
            shell: String,
            boundary: String,
        }

        async fn produce() -> Report {
            let gate = Arc::new(Notify::new());
            let opened = Arc::clone(&gate);
            let client = App::<()>::new()
                .compression(false)
                .asset_manifest(boot_manifest())
                .with(crate::csp(crate::CspConfig::new(
                    "script-src 'nonce-{nonce}'",
                )))
                .app_wrapper(|inner| format!("<html><body>{inner}</body></html>"))
                .get("/stream", move |ctx| {
                    let opened = Arc::clone(&opened);
                    async move {
                        ctx.render_stream(|suspense| {
                            let late = suspense.boundary(rsx! { i { "wait" } }, async move {
                                opened.notified().await;
                                let slot = frosh_core::Slot::from_element(rsx! {
                                    ProbeIsland { label: "late slot" }
                                });
                                rsx! {
                                    ProbeIsland { label: "late", slot }
                                    frosh_core::JsIsland { module: "Chart", props: json!({}) }
                                }
                            });
                            rsx! {
                                ProbeIsland { label: "shell" }
                                {late}
                            }
                        })
                    }
                })
                .test_client();
            let response = client.get("/stream").send().await;
            let mut chunks = response.0.into_body().into_bytes_stream();
            let shell = chunks.next().await.unwrap().unwrap();
            gate.notify_one();
            let boundary = chunks.next().await.unwrap().unwrap();
            Report {
                shell: String::from_utf8(shell.to_vec()).unwrap(),
                boundary: String::from_utf8(boundary.to_vec()).unwrap(),
            }
        }

        fn assert_report(Report { shell, boundary }: Report) -> Result<(), String> {
            for expected in [
                "data-frosh-id=\"0\"",
                r#"{"id":0,"name":"Probe","props":{"label":"shell"}}"#,
                "<script type=\"module\" async nonce=",
                "frosh_hydrate_document();",
            ] {
                if !shell.contains(expected) {
                    return Err(format!("the shell lacks {expected}: {shell}"));
                }
            }
            for expected in [
                "data-frosh-id=\"1\"",
                "data-frosh-id=\"2\"",
                "o.add(w.currentNode)",
                r#"{\"id\":1,\"name\":\"Probe\",\"props\":{\"label\":\"late slot\"}}"#,
                r#"{\"id\":2,\"name\":\"Probe\",\"props\":{\"label\":\"late\"}}"#,
                "<script type=\"module\" async nonce=",
                "frosh_hydrate_root(document,",
                "await hydrateJsIslands(document,JSON.parse(",
                "/_frosh/js/Chart.js?__frosh=ch1",
            ] {
                if !boundary.contains(expected) {
                    return Err(format!("the boundary lacks {expected}: {boundary}"));
                }
            }
            if boundary.contains("data-frosh-id=\"0\"") {
                return Err(format!(
                    "the boundary reuses the shell's island id: {boundary}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:ssr.streaming-late-content/test]
    #[tokio::test]
    async fn boundary_state_covers_slots_from_the_shell() -> Result<(), String> {
        struct Report {
            boundary: String,
        }

        async fn produce() -> Report {
            let gate = Arc::new(Notify::new());
            let opened = Arc::clone(&gate);
            let client = App::<()>::new()
                .compression(false)
                .asset_manifest(boot_manifest())
                .get("/stream", move |ctx| {
                    let opened = Arc::clone(&opened);
                    async move {
                        ctx.render_stream(|suspense| {
                            let slot = frosh_core::Slot::from_element(rsx! {
                                ProbeIsland { label: "nested" }
                                frosh_core::JsIsland { module: "Chart", props: json!({}) }
                            });
                            let late = suspense.boundary(rsx! { i { "wait" } }, async move {
                                opened.notified().await;
                                rsx! { ProbeIsland { label: "wrapper", slot } }
                            });
                            rsx! {
                                ProbeIsland { label: "shell" }
                                {late}
                            }
                        })
                    }
                })
                .test_client();
            let response = client.get("/stream").send().await;
            let mut chunks = response.0.into_body().into_bytes_stream();
            chunks.next().await.unwrap().unwrap();
            gate.notify_one();
            let boundary = chunks.next().await.unwrap().unwrap();
            Report {
                boundary: String::from_utf8(boundary.to_vec()).unwrap(),
            }
        }

        fn assert_report(Report { boundary }: Report) -> Result<(), String> {
            for expected in [
                r#"\"props\":{\"label\":\"nested\"}"#,
                r#"\"props\":{\"label\":\"wrapper\"}"#,
                "/_frosh/js/Chart.js?__frosh=ch1",
            ] {
                if !boundary.contains(expected) {
                    return Err(format!("the boundary lacks {expected}: {boundary}"));
                }
            }
            if boundary.contains(r#"\"label\":\"shell\""#) {
                return Err(format!(
                    "the boundary repeats the shell's state: {boundary}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:ssr.streaming-late-content/test]
    #[tokio::test]
    async fn failed_boundaries_keep_their_fallback_in_partials() -> Result<(), String> {
        struct Report {
            partial: String,
        }

        async fn produce() -> Report {
            let client = App::<()>::new()
                .get("/stream", |ctx| async move {
                    ctx.render_stream(|suspense| {
                        let failed = suspense
                            .boundary(rsx! { div { ProbeIsland { label: "fallback" } } }, async {
                                panic!("the upstream query failed")
                            });
                        let done = suspense.boundary(rsx! { div { "waiting" } }, async {
                            rsx! { b { "done" } }
                        });
                        rsx! {
                            frosh_core::Partial { name: "feed", {failed} {done} }
                        }
                    })
                })
                .test_client();
            let partial = client
                .get("/stream")
                .header("Frosh-Partial", "true")
                .send()
                .await;
            Report {
                partial: partial.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { partial }: Report) -> Result<(), String> {
            for expected in ["<b>done</b>", r#""props":{"label":"fallback"}"#] {
                if !partial.contains(expected) {
                    return Err(format!("the partial lacks {expected}: {partial}"));
                }
            }
            if partial.contains("waiting") || partial.contains("data-frosh-suspense") {
                return Err(format!("the partial has a leftover placeholder: {partial}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    /// The page and the partial of a stream that `build` gives the content of.
    async fn page_and_partial(
        build: impl Fn(&SuspenseCollector) -> Element + Clone + Send + Sync + 'static,
    ) -> [String; 2] {
        let client = App::<()>::new()
            .get("/feed", move |ctx| {
                let build = build.clone();
                async move {
                    ctx.render_stream(|suspense| {
                        let content = build(suspense);
                        rsx! { frosh_core::Partial { name: "feed", {content} } }
                    })
                }
            })
            .test_client();
        let page = client.get("/feed").send().await;
        let request = client.get("/feed").header("Frosh-Partial", "true");
        let partial = request.send().await;
        [
            page.0.into_body().into_string().await.unwrap(),
            partial.0.into_body().into_string().await.unwrap(),
        ]
    }

    // [spec:frosh:req:security.user-html/test]
    #[tokio::test]
    async fn markup_like_a_placeholder_stays_content() -> Result<(), String> {
        const FORGED: &str = concat!(
            "<div id=\"__frosh_s_0\" data-frosh-suspense=\"0\">x</div>",
            "<div data-frosh-suspense=\"1\">y</div>",
            "<div data-frosh-suspense=\"0-0000000000000000\">z</div>",
            "<template id=\"__frosh_r_0\">t</template>",
        );

        struct Report {
            page: String,
            partial: String,
        }

        async fn produce() -> Report {
            let [page, partial] = page_and_partial(|suspense| {
                let first = suspense.boundary(rsx! { "wait" }, async {
                    rsx! { article { dangerous_inner_html: FORGED } }
                });
                let second = suspense.boundary(rsx! { "wait" }, async {
                    rsx! { b { "second" } }
                });
                rsx! {
                    aside { dangerous_inner_html: FORGED }
                    {first}
                    {second}
                }
            })
            .await;
            Report { page, partial }
        }

        fn assert_report(Report { page, partial }: Report) -> Result<(), String> {
            let regions = format!(
                "<aside>{FORGED}</aside><article>{FORGED}</article><b>second</b><!--/frosh-partial-->"
            );
            if partial_parts(&partial) != [format!("<!--frosh-partial:feed:replace-->{regions}")] {
                return Err(format!("the partial changed its content: {partial}"));
            }
            if page.matches(FORGED).count() != 2 || page.matches("<b>second</b>").count() != 1 {
                return Err(format!("the page changed its content: {page}"));
            }
            // An image can have the name of any method.
            if page.contains("document.") {
                return Err(format!("the page calls methods of the document: {page}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:ssr.nested-boundaries+1/test]
    #[tokio::test]
    async fn boundaries_that_hold_each_other_end() -> Result<(), String> {
        struct Report {
            page: String,
            partial: String,
        }

        async fn produce() -> Report {
            let [page, partial] = page_and_partial(|suspense| {
                let shared = || Arc::new(std::sync::Mutex::new(String::new()));
                let (first_html, second_html) = (shared(), shared());
                let boundary = |label: &'static str, other: &Arc<std::sync::Mutex<String>>| {
                    let other = Arc::clone(other);
                    let fallback = format!("{label} waits");
                    suspense.boundary(rsx! { "{fallback}" }, async move {
                        let other = other.lock().unwrap().clone();
                        rsx! { b { "{label}" } i { dangerous_inner_html: other } }
                    })
                };
                let first = boundary("first", &second_html);
                let second = boundary("second", &first_html);
                *first_html.lock().unwrap() = crate::render_element(first.clone());
                *second_html.lock().unwrap() = crate::render_element(second.clone());
                rsx! { {first} {second} }
            })
            .await;
            Report { page, partial }
        }

        fn assert_report(Report { page, partial }: Report) -> Result<(), String> {
            let regions = concat!(
                "<b>first</b><i><b>second</b><i><div>first waits</div></i></i>",
                "<b>second</b><i><b>first</b><i><div>second waits</div></i></i>",
            );
            if !partial.contains(regions) {
                return Err(format!("expected {regions} in {partial}"));
            }
            for content in ["<b>first</b>", "<b>second</b>"] {
                if !page.contains(content) {
                    return Err(format!("{content} never arrived: {page}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:ssr.streaming-pipeline/test]
    #[tokio::test]
    async fn streamed_pages_match_the_page_pipeline() -> Result<(), String> {
        struct Report {
            page: String,
            partial: String,
            awaited: String,
        }

        async fn produce() -> Report {
            let route = crate::FsRoute::new("/news")
                .with_rsx_app_wrapper(|_ctx, children| {
                    rsx! { frosh_core::Document { lang: "se", body { {children} } } }
                })
                .with_rsx_layout(|_ctx, children| rsx! { main { {children} } })
                .get(|ctx| async move {
                    ctx.render_stream(|suspense| {
                        let late = suspense.boundary(rsx! { i { "wait" } }, async {
                            rsx! {
                                a { href: "/news", "late link" }
                                img { src: "/styles.css" }
                                ProbeIsland { label: "late" }
                            }
                        });
                        rsx! {
                            header { "outside" }
                            frosh_core::Partial { name: "feed", {late} }
                        }
                    })
                });
            let boot = crate::ClientBootConfig::from_manifest(&boot_manifest()).unwrap();
            let mut assets = crate::AssetManifest::default();
            assets.insert("/styles.css", "css1");
            let client = App::<()>::new()
                .asset_manifest(assets)
                .client_boot(boot)
                .get("/awaited", |ctx| async move {
                    ctx.render_async(async {
                        rsx! { ProbeIsland { label: "awaited" } }
                    })
                    .await
                })
                .fs_routes(crate::FsRouter::default().route(route))
                .test_client();
            let page = client.get("/news").send().await;
            let partial = client
                .get("/news")
                .header("Frosh-Partial", "true")
                .send()
                .await;
            let awaited = client.get("/awaited").send().await;
            Report {
                page: page.0.into_body().into_string().await.unwrap(),
                partial: partial.0.into_body().into_string().await.unwrap(),
                awaited: awaited.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(
            Report {
                page,
                partial,
                awaited,
            }: Report,
        ) -> Result<(), String> {
            if !page.starts_with("<!DOCTYPE html><html lang=\"se\"><body><main>") {
                return Err(format!("a streamed page skipped its layouts: {page}"));
            }
            for expected in [
                "<!--frosh-partial:feed:replace--><div id=\"__frosh_s_0-",
                "aria-current=\"page\"",
                "/styles.css?__frosh=css1",
            ] {
                if !page.contains(expected) {
                    return Err(format!("the streamed page lacks {expected}: {page}"));
                }
            }
            if !partial.starts_with("<!--frosh-partial:feed:replace--><a href=\"/news\"") {
                return Err(format!(
                    "the partial lacks its resolved boundary: {partial}"
                ));
            }
            if !partial.contains(r#""props":{"label":"late"}"#) || partial.contains("outside") {
                return Err(format!("the partial has the wrong scope: {partial}"));
            }
            if !awaited.contains("frosh_hydrate_document();") {
                return Err(format!("an awaited page lacks its boot script: {awaited}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:partials.page-head/test]
    // [spec:frosh:req:ssr.streaming-late-content/test]
    #[tokio::test]
    async fn late_client_nav_knows_the_head() -> Result<(), String> {
        struct Report {
            pages: Vec<(bool, String)>,
        }

        async fn produce() -> Report {
            let shell =
                |page| format!("<html><head><title>Shell</title></head><body>{page}</body></html>");
            let client = App::<()>::new()
                .asset_manifest(boot_manifest())
                .app_wrapper(shell)
                .get("/:nav", |ctx| async move {
                    let nav = ctx.param("nav").unwrap_or_default().to_owned();
                    ctx.render_stream(|suspense| {
                        let links = suspense.boundary(rsx! { "..." }, async {
                            rsx! { nav { "f-client-nav": nav, "links" } }
                        });
                        rsx! {
                            frosh_core::Head { title { "Page" } }
                            {links}
                        }
                    })
                })
                .test_client();
            let mut pages = Vec::new();
            for navigates in [true, false] {
                let page = client.get(format!("/{navigates}")).send().await.0;
                pages.push((navigates, page.into_body().into_string().await.unwrap()));
            }
            Report { pages }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            let marked = "<head><!--frosh-head--><title>Page</title><!--/frosh-head--></head>";
            let replaced = "window.__froshShellHead=\"\\u003ctitle\\u003eShell";
            for (navigates, page) in pages {
                let (shell, boundary) = page.split_once("<template id=").unwrap_or_default();
                if !shell.contains(marked) || shell.contains(replaced) {
                    return Err(format!("the shell must mark the page's head: {shell}"));
                }
                if boundary.contains(replaced) != navigates {
                    return Err(format!("navigates: {navigates}, but it got {boundary}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:ssr.nested-boundaries+1/test]
    #[tokio::test]
    async fn boundaries_inside_boundaries_resolve() -> Result<(), String> {
        struct Report {
            page: String,
            partial: String,
        }

        async fn produce() -> Report {
            let client = App::<()>::new()
                .compression(false)
                .asset_manifest(boot_manifest())
                .get("/stream", |ctx| async move {
                    ctx.render_stream(|suspense| {
                        let nested = suspense.clone();
                        let outer = suspense.boundary(rsx! { i { "outer wait" } }, async move {
                            let fallback = rsx! { ProbeIsland { label: "inner wait" } };
                            let shared = frosh_core::Slot::from_element(rsx! {
                                ProbeIsland { label: "shared" }
                            });
                            let inner_slot = shared.clone();
                            let deeper = nested.clone();
                            let inner = nested.boundary(fallback, async move {
                                let deepest =
                                    deeper.boundary(rsx! { i { "deepest wait" } }, async {
                                        rsx! { ProbeIsland { label: "deepest" } }
                                    });
                                rsx! { ProbeIsland { label: "inner", slot: inner_slot } {deepest} }
                            });
                            let slot = frosh_core::Slot::from_element(inner);
                            // `sibling` ends while this boundary holds the
                            // placeholder of the one it has made.
                            tokio::time::sleep(Duration::from_millis(60)).await;
                            rsx! { b { "outer" } frosh_core::SlotView { slot }
                            frosh_core::SlotView { slot: shared } }
                        });
                        let sibling = suspense.boundary(rsx! { i { "sibling wait" } }, async {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            rsx! { b { "sibling" } }
                        });
                        rsx! {
                            ProbeIsland { label: "shell" }
                            frosh_core::Partial { name: "feed", {outer} {sibling} }
                        }
                    })
                })
                .test_client();
            let page = client.get("/stream").send().await;
            let partial = client
                .get("/stream")
                .header("Frosh-Partial", "true")
                .send()
                .await;
            Report {
                page: page.0.into_body().into_string().await.unwrap(),
                partial: partial.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { page, partial }: Report) -> Result<(), String> {
            let mut rest = page.as_str();
            for content in ["<b>sibling</b>", "<b>outer</b>", "inner", "deepest"] {
                let label = format!(r#"\"label\":\"{content}\""#);
                let content = if content.contains('<') {
                    content
                } else {
                    &label
                };
                let Some((_, after)) = rest.split_once(content) else {
                    return Err(format!("{content} is missing or out of order: {page}"));
                };
                rest = after;
            }
            for id in 0..4 {
                let placeholder = format!("id=\"__frosh_s_{id}-");
                let content = format!("<template id=\"__frosh_r_{id}-");
                match (page.find(&placeholder), page.find(&content)) {
                    (Some(placeholder), Some(content)) if placeholder < content => {}
                    found => return Err(format!("boundary {id} is misplaced {found:?}: {page}")),
                }
            }
            // Both parts that show the shared slot have to list its island.
            for (label, parts) in [
                ("shell", 1),
                ("inner wait", 1),
                ("inner", 1),
                ("deepest", 1),
                ("shared", 2),
            ] {
                let props = [
                    format!(r#""props":{{"label":"{label}"}}"#),
                    format!(r#"\"props\":{{\"label\":\"{label}\"}}"#),
                ];
                let listed: usize = props.iter().map(|props| page.matches(props).count()).sum();
                if listed != parts {
                    return Err(format!(
                        "the {label} island is listed {listed} times: {page}"
                    ));
                }
            }
            for expected in ["<b>outer</b>", "<b>sibling</b>", r#"{"label":"inner"}"#] {
                if !partial.contains(expected) {
                    return Err(format!("the partial lacks {expected}: {partial}"));
                }
            }
            if !partial.contains(r#"{"label":"deepest"}"#) || partial.contains("wait") {
                return Err(format!("the partial has an unresolved boundary: {partial}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:ssr.nested-boundaries+1/test]
    // [spec:frosh:req:ssr.streaming-late-content/test]
    #[tokio::test]
    async fn resolved_boundaries_reappear_with_their_content() -> Result<(), String> {
        struct Report {
            page: String,
        }

        async fn produce() -> Report {
            let client = App::<()>::new()
                .asset_manifest(boot_manifest())
                .get("/stream", |ctx| async move {
                    ctx.render_stream(|suspense| {
                        let first = suspense.boundary(rsx! { i { "first wait" } }, async {
                            rsx! { ProbeIsland { label: "first" } }
                        });
                        let slot = frosh_core::Slot::from_element(first);
                        let shown_first = slot.clone();
                        let pending = suspense.boundary(rsx! { i { "pending wait" } }, async {
                            tokio::time::sleep(Duration::from_millis(80)).await;
                            rsx! { b { "pending" } }
                        });
                        let pending = frosh_core::Slot::from_element(pending);
                        let shown_pending = pending.clone();
                        let later = suspense.boundary(rsx! { i { "later wait" } }, async move {
                            tokio::time::sleep(Duration::from_millis(40)).await;
                            rsx! {
                                section { div { frosh_core::SlotView { slot } } "after" }
                                frosh_core::SlotView { slot: pending }
                            }
                        });
                        rsx! {
                            frosh_core::SlotView { slot: shown_first }
                            frosh_core::SlotView { slot: shown_pending }
                            {later}
                        }
                    })
                })
                .test_client();
            let page = client.get("/stream").send().await;
            Report {
                page: page.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            let (_, later) = page
                .split_once("<template id=\"__frosh_r_2-")
                .ok_or("the later boundary never arrived")?;
            let (later, _) = later
                .split_once("<template id=\"__frosh_r_1-")
                .ok_or("the pending boundary never arrived")?;
            for expected in [
                r#"data-frosh-island="Probe""#,
                r#"\"label\":\"first\""#,
                "after</section>",
                "<i>pending wait</i>",
            ] {
                if !later.contains(expected) {
                    return Err(format!("the later boundary lacks {expected}: {later}"));
                }
            }
            if later.contains("first wait") {
                return Err(format!("a resolved boundary shows its fallback: {later}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:ssr.nested-boundaries+1/test]
    #[tokio::test]
    async fn boundaries_without_a_place_are_dropped() -> Result<(), String> {
        struct Report {
            late: String,
            still_owned: usize,
        }

        async fn produce() -> Report {
            let kept = Arc::new(std::sync::Mutex::new(None));
            let owner = Arc::new(());
            let (page_kept, page_owner) = (Arc::clone(&kept), Arc::clone(&owner));
            let client = App::<()>::new()
                .get("/stream", move |ctx| {
                    let (kept, owner) = (Arc::clone(&page_kept), Arc::clone(&page_owner));
                    async move {
                        ctx.render_stream(move |suspense| {
                            *kept.lock().unwrap() = Some(suspense.clone());
                            // This future owns the collector that holds it.
                            let unplaced = (suspense.clone(), owner);
                            let _ = suspense.boundary(rsx! {}, async move {
                                drop(unplaced);
                                rsx! {}
                            });
                            let placed = suspense.boundary(rsx! { i { "wait" } }, async {
                                rsx! { b { "done" } }
                            });
                            rsx! { main { {placed} } }
                        })
                    }
                })
                .test_client();
            let page = client.get("/stream").send().await;
            page.0.into_body().into_string().await.unwrap();
            drop(client);
            let late_owner = Arc::clone(&owner);
            let suspense = kept.lock().unwrap().take().unwrap();
            let late = suspense.boundary(rsx! { i { "late" } }, async move {
                drop(late_owner);
                rsx! {}
            });
            Report {
                late: crate::ssr::render_element(late),
                still_owned: Arc::strong_count(&owner) - 1,
            }
        }

        fn assert_report(Report { late, still_owned }: Report) -> Result<(), String> {
            if !late.contains("<i>late</i>") {
                return Err(format!("a late boundary lost its fallback: {late}"));
            }
            if still_owned != 0 {
                return Err(format!("{still_owned} futures outlive the page"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[component]
    fn SuspendsForGood() -> Element {
        let _query = use_resource(std::future::pending::<()>).suspend()?;
        rsx! { p { "loaded" } }
    }

    #[component]
    fn SuspendedWidget() -> Element {
        rsx! {
            SuspenseBoundary {
                fallback: |_| rsx! { i { "loading" } },
                SuspendsForGood {}
            }
        }
    }

    #[component]
    fn LoadingIsland() -> Element {
        frosh_core::island::render_island_boundary(
            "Loading",
            None,
            None,
            json!({}),
            (),
            |_: ()| rsx! { SuspendedWidget {} },
        )
    }

    // [spec:frosh:req:ssr.suspended-components/test]
    #[tokio::test]
    async fn suspended_server_components_fail_the_page() -> Result<(), String> {
        struct Report {
            failures: Vec<(&'static str, String)>,
            island: String,
            boundary: String,
            boundary_partial: String,
        }

        async fn produce() -> Report {
            let client = App::<()>::new()
                .on_error(|_ctx, err| async move { (err.status(), format!("error page: {err}")) })
                .get("/page", |ctx| async move {
                    ctx.render(rsx! { main { SuspendedWidget {} } })
                })
                .get("/slot", |ctx| async move {
                    let slot = frosh_core::Slot::from_element(rsx! { SuspendedWidget {} });
                    ctx.render(rsx! { ProbeIsland { label: "outer", slot } })
                })
                .get("/js-island", |ctx| async move {
                    ctx.render(rsx! {
                        JsIsland { module: "Chart", SuspendedWidget {} }
                    })
                })
                .get("/shell", |ctx| async move {
                    ctx.render_stream(|suspense| {
                        let part = suspense.boundary(rsx! { i { "wait" } }, async {
                            rsx! { p { "done" } }
                        });
                        rsx! { SuspendedWidget {} {part} }
                    })
                })
                .get("/island", |ctx| async move {
                    ctx.render(rsx! { LoadingIsland {} })
                })
                .get("/boundary", |ctx| async move {
                    ctx.render_stream(|suspense| {
                        suspense.boundary(rsx! { i { "wait" } }, async {
                            rsx! { SuspendedWidget {} }
                        })
                    })
                })
                .test_client();
            let mut failures = Vec::new();
            for (path, partial) in [
                ("/page", false),
                ("/page", true),
                ("/slot", false),
                ("/js-island", false),
                ("/shell", false),
                ("/shell", true),
            ] {
                let mut request = client.get(path);
                if partial {
                    request = request.header("Frosh-Partial", "true");
                }
                let response = request.send().await.0;
                let status = response.status();
                let body = response.into_body().into_string().await.unwrap();
                failures.push((path, format!("{status} {body}")));
            }
            let island = client.get("/island").send().await;
            let boundary = client.get("/boundary").send().await;
            let boundary_partial = client
                .get("/boundary")
                .header("Frosh-Partial", "true")
                .send()
                .await;
            Report {
                failures,
                island: island.0.into_body().into_string().await.unwrap(),
                boundary: boundary.0.into_body().into_string().await.unwrap(),
                boundary_partial: boundary_partial.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(
            Report {
                failures,
                island,
                boundary,
                boundary_partial,
            }: Report,
        ) -> Result<(), String> {
            for (path, response) in failures {
                if !response.starts_with("500 Internal Server Error error page: ")
                    || !response.contains("render_stream")
                {
                    return Err(format!("{path} hides that it never settles: {response}"));
                }
            }
            if !island.contains("<i>loading</i>") {
                return Err(format!("an island lost its loading state: {island}"));
            }
            for html in [boundary, boundary_partial] {
                if !html.contains("<i>wait</i>") || html.contains("loading") {
                    return Err(format!("the boundary lost its own fallback: {html}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:partials.form-field-names+2/test]
    #[test]
    fn boundary_scripts_check_what_they_share() -> Result<(), String> {
        struct Report {
            script: String,
        }

        fn produce() -> Report {
            let chunk = super::format_boundary_chunk("0", "<p>ok</p>", None);
            let (_, script) = chunk.split_once("<script>").unwrap();
            Report {
                script: script.to_owned(),
            }
        }

        fn assert_report(Report { script }: Report) -> Result<(), String> {
            let shared: Vec<_> = script
                .match_indices("__frosh")
                .filter(|(at, name)| !script[at + name.len()..].starts_with('_'))
                .map(|(at, _)| &script[at..])
                .collect();
            for (found, holds) in shared.iter().zip(["WeakMap", "WeakSet"]) {
                let before = &script[..script.len() - found.len()];
                let is_checked = found.contains(&format!(" instanceof {holds}"));
                if !before.ends_with("=window.") || !is_checked {
                    return Err(format!("a field or an element can pass for {found}"));
                }
            }
            match shared.len() {
                2 => Ok(()),
                count => Err(format!("{count} shared names in {script}")),
            }
        }

        assert_report(produce())
    }

    #[test]
    fn streaming_suspense_scripts_include_csp_nonce() -> Result<(), String> {
        struct Report {
            direct_chunk: String,
            stream_has_matching_nonce: bool,
            async_ok: bool,
        }

        fn produce() -> Report {
            let direct_chunk = super::format_boundary_chunk("0", "<p>ok</p>", Some("n123"));
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let client = App::<()>::new()
                    .with(crate::csp(crate::CspConfig::new(
                        "default-src 'self'; script-src 'nonce-{nonce}'",
                    )))
                    .app_wrapper(|inner| format!("<html><body>{inner}</body></html>"))
                    .get("/stream", |ctx| async move {
                        ctx.render_stream(|suspense| {
                            let part = suspense.boundary(rsx! { span { "loading" } }, async {
                                rsx! { p { "done" } }
                            });
                            rsx! { main { {part} } }
                        })
                    })
                    .get("/async", |ctx| async move {
                        ctx.render_async(async {
                            rsx! { p { "ready" } }
                        })
                        .await
                    })
                    .test_client();

                let res = client.get("/stream").send().await;
                let csp_hdr = res
                    .0
                    .headers()
                    .get(header::CONTENT_SECURITY_POLICY)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                let body = res.0.into_body().into_string().await.unwrap_or_default();
                let nonce = csp_hdr
                    .split("'nonce-")
                    .nth(1)
                    .and_then(|s| s.split('\'').next())
                    .unwrap_or("");
                let stream_has_matching_nonce =
                    !nonce.is_empty() && body.contains(&format!("<script nonce=\"{nonce}\">"));

                let async_res = client.get("/async").send().await;
                let async_ok = async_res.0.status().is_success();

                Report {
                    direct_chunk,
                    stream_has_matching_nonce,
                    async_ok,
                }
            })
        }

        fn assert_report(
            Report {
                direct_chunk,
                stream_has_matching_nonce,
                async_ok,
            }: Report,
        ) -> Result<(), String> {
            if !direct_chunk.contains("<script nonce=\"n123\">") {
                return Err(format!("missing nonce in chunk: {direct_chunk}"));
            }
            if !stream_has_matching_nonce {
                return Err("streamed boundary script must carry request CSP nonce".to_owned());
            }
            if !async_ok {
                return Err("async page route failed".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.html-scanning/test]
    #[tokio::test]
    async fn streamed_text_is_never_read_as_markup() -> Result<(), String> {
        struct Report {
            page: String,
        }

        async fn produce() -> Report {
            let mut manifest = crate::AssetManifest::default();
            manifest.insert("/_frosh/runtime.js", "rt");
            let client = App::<()>::new()
                .asset_manifest(manifest)
                .app_wrapper(|inner| format!("<body>{inner}</BODY><!-- </body> -->"))
                .get("/", |ctx| async move {
                    ctx.render_stream(|suspense| {
                        suspense.boundary(rsx! { "wait" }, async {
                            rsx! { p { "f-client-nav" } }
                        })
                    })
                })
                .test_client();
            let response = client.get("/").send().await;
            Report {
                page: response.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            if !page.ends_with("</script></BODY><!-- </body> -->") {
                return Err(format!("the boundary is outside the body: {page}"));
            }
            if page.contains("runtime.js") {
                return Err(format!("prose loaded the runtime: {page}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:ssr.html-scanning/test]
    #[tokio::test]
    async fn boundary_placeholders_are_only_read_from_markup() -> Result<(), String> {
        struct Report {
            partial: String,
        }

        async fn produce() -> Report {
            let client = App::<()>::new()
                .get("/", |ctx| async move {
                    ctx.render_stream(|suspense| {
                        let done = suspense.boundary(rsx! { div { "waiting" } }, async {
                            rsx! { b { "done" } }
                        });
                        let failed = suspense.boundary(rsx! { div { "fallback" } }, async {
                            panic!("the upstream query failed")
                        });
                        let text = "<!-- <div data-frosh-suspense=\"0\"><div data-frosh-suspense=\"1\"> -->";
                        rsx! {
                            frosh_core::Partial { name: "feed",
                                p { dangerous_inner_html: text }
                                {done}
                                {failed}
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
            let expected = concat!(
                "<!--frosh-partial:feed:replace-->",
                "<p><!-- <div data-frosh-suspense=\"0\"><div data-frosh-suspense=\"1\"> --></p>",
                "<b>done</b><div><div>fallback</div></div><!--/frosh-partial-->",
            );
            if partial_parts(&partial) != [expected] {
                return Err(format!("expected {expected}, got {partial}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:ssr.balanced-templates/test]
    #[tokio::test]
    async fn raw_html_cannot_end_a_boundary_template() -> Result<(), String> {
        struct Report {
            page: String,
        }

        async fn produce() -> Report {
            let [page, _] = page_and_partial(|suspense| {
                suspense.boundary(rsx! { "wait" }, async {
                    rsx! { p { dangerous_inner_html: "late</template><b>text</b>" } }
                })
            })
            .await;
            Report { page }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            if !page.contains("\"><p>late<b>text</b></p></template><script>") {
                return Err(format!("the boundary's template ends early: {page}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
