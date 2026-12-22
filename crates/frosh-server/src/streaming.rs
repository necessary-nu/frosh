use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use dioxus::prelude::*;
use frosh_core::head::inject_head_into_document;
use frosh_core::island::{collect_islands, inject_state_script};
use poem::{Body, Response};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::fingerprint::{AssetManifest, rewrite_img_locks_owned, with_asset_manifest};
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

fn split_before_body_close(mut html: String) -> (String, String) {
    if let Some(pos) = html.rfind("</body>") {
        let tail = html.split_off(pos);
        (html, tail)
    } else {
        (html, String::new())
    }
}

fn format_boundary_chunk(id: usize, resolved_html: &str, csp_nonce: Option<&str>) -> String {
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
    format!(
        "<template id=\"__frosh_r_{id}\">{resolved_html}</template><script{nonce_attr}>(function(){{var t=document.getElementById(\"__frosh_r_{id}\"),s=document.getElementById(\"__frosh_s_{id}\");if(t&&s){{s.replaceWith(t.content);t.remove();}}}})();</script>"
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
    let locked = rewrite_img_locks_owned(collected.html, assets);
    let wrapped = layouts.apply(locked, &options.route_config);
    let with_head = inject_head_into_document(wrapped);
    let full_shell = inject_state_script(with_head, &collected.state);
    let pending = collector.take_pending();

    let mut builder = Response::builder()
        .status(options.status)
        .content_type("text/html; charset=utf-8");
    for (name, value) in &options.headers {
        builder = builder.header(name, value);
    }

    if pending.is_empty() {
        return builder.body(Body::from(full_shell));
    }

    let (head_chunk, tail_chunk) = split_before_body_close(full_shell);
    let csp_nonce = options.csp_nonce;
    let (tx, rx) = mpsc::channel::<Result<Vec<u8>, std::io::Error>>(16);
    tokio::spawn(async move {
        if tx.send(Ok(head_chunk.into_bytes())).await.is_err() {
            return;
        }

        let mut join_set = tokio::task::JoinSet::new();
        for boundary in pending {
            join_set.spawn(async move {
                let html = boundary.future.await;
                (boundary.id, html)
            });
        }

        loop {
            tokio::select! {
                biased;
                _ = tx.closed() => {
                    join_set.abort_all();
                    return;
                }
                next = join_set.join_next() => {
                    let Some(joined) = next else {
                        break;
                    };
                    let Ok((id, resolved)) = joined else {
                        continue;
                    };
                    let chunk = format_boundary_chunk(id, &resolved, csp_nonce.as_deref());
                    if tx.send(Ok(chunk.into_bytes())).await.is_err() {
                        join_set.abort_all();
                        return;
                    }
                }
            }
        }

        if !tail_chunk.is_empty() {
            let _ = tx.send(Ok(tail_chunk.into_bytes())).await;
        }
    });

    let stream = ReceiverStream::new(rx);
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

    #[tokio::test]
    async fn streaming_fast_paths_empty_and_aborts_on_drop() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::sync::Notify;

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

    #[test]
    fn streaming_suspense_scripts_include_csp_nonce() -> Result<(), String> {
        struct Report {
            direct_chunk: String,
            stream_has_matching_nonce: bool,
            async_ok: bool,
        }

        fn produce() -> Report {
            let direct_chunk = super::format_boundary_chunk(0, "<p>ok</p>", Some("n123"));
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
}
