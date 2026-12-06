use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use dioxus::prelude::*;
use frosh_core::head::inject_head_into_document;
use frosh_core::island::{collect_islands, inject_state_script};
use poem::{Body, Response};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::fingerprint::{AssetManifest, rewrite_img_locks, with_asset_manifest};
use crate::layout::LayoutChain;
use crate::ssr::{RenderOptions, render_element, render_page_with_assets};

type BoundaryFuture = Pin<Box<dyn Future<Output = String> + Send>>;

struct PendingBoundary {
    id: usize,
    future: BoundaryFuture,
}

#[derive(Clone, Default)]
pub struct SuspenseCollector {
    pending: Arc<Mutex<Vec<PendingBoundary>>>,
}

impl SuspenseCollector {
    // [spec:frosh:req:ssr.streaming-suspense]
    pub fn boundary<Fut>(&self, fallback: Element, task: Fut) -> Element
    where
        Fut: Future<Output = Element> + Send + 'static,
    {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let id = guard.len();
        guard.push(PendingBoundary {
            id,
            future: Box::pin(async move {
                let el = task.await;
                render_element(el)
            }),
        });
        drop(guard);

        let fallback_html = render_element(fallback);
        let dom_id = format!("__frosh_s_{id}");
        rsx! {
            div {
                id: "{dom_id}",
                "data-frosh-suspense": "{id}",
                dangerous_inner_html: "{fallback_html}",
            }
        }
    }

    fn take_pending(&self) -> Vec<PendingBoundary> {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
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

fn split_before_body_close(html: &str) -> (String, String) {
    if let Some(pos) = html.rfind("</body>") {
        (html[..pos].to_owned(), html[pos..].to_owned())
    } else {
        (html.to_owned(), String::new())
    }
}

fn format_boundary_chunk(id: usize, resolved_html: &str) -> String {
    format!(
        "<template id=\"__frosh_r_{id}\">{resolved_html}</template><script>(function(){{var t=document.getElementById(\"__frosh_r_{id}\"),s=document.getElementById(\"__frosh_s_{id}\");if(t&&s){{s.replaceWith(t.content);t.remove();}}}})();</script>"
    )
}

// [spec:frosh:req:ssr.streaming-suspense]
pub fn render_streaming_response<F>(
    build_shell: F,
    layouts: &LayoutChain,
    assets: &AssetManifest,
    options: RenderOptions,
) -> Response
where
    F: FnOnce(&SuspenseCollector) -> Element,
{
    let collector = SuspenseCollector::default();
    let collected = with_asset_manifest(assets, || {
        collect_islands(|| {
            let el = build_shell(&collector);
            render_element(el)
        })
    });
    let locked = rewrite_img_locks(&collected.html, assets);
    let wrapped = layouts.apply(locked, &options.route_config);
    let with_head = inject_head_into_document(wrapped);
    let full_shell = inject_state_script(with_head, &collected.state);
    let (head_chunk, tail_chunk) = split_before_body_close(&full_shell);
    let pending = collector.take_pending();

    let (tx, rx) = mpsc::channel::<Result<Vec<u8>, std::io::Error>>(16);
    tokio::spawn(async move {
        if tx.send(Ok(head_chunk.into_bytes())).await.is_err() {
            return;
        }

        if !pending.is_empty() {
            let (done_tx, mut done_rx) = mpsc::channel::<(usize, String)>(pending.len());
            let total = pending.len();
            for boundary in pending {
                let done_tx = done_tx.clone();
                tokio::spawn(async move {
                    let html = boundary.future.await;
                    let _ = done_tx.send((boundary.id, html)).await;
                });
            }
            drop(done_tx);

            for _ in 0..total {
                let Some((id, resolved)) = done_rx.recv().await else {
                    break;
                };
                let chunk = format_boundary_chunk(id, &resolved);
                if tx.send(Ok(chunk.into_bytes())).await.is_err() {
                    return;
                }
            }
        }

        if !tail_chunk.is_empty() {
            let _ = tx.send(Ok(tail_chunk.into_bytes())).await;
        }
    });

    let stream = ReceiverStream::new(rx);
    let mut builder = Response::builder()
        .status(options.status)
        .content_type("text/html; charset=utf-8");
    for (name, value) in &options.headers {
        builder = builder.header(name, value);
    }
    builder.body(Body::from_bytes_stream(stream))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use dioxus::prelude::*;
    use poem::http::header;

    use crate::App;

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
}
