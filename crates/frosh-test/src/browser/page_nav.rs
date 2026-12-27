use dioxus::html::{FormValue, PlatformEventData};
use url::Url;

use super::forms::{FormPart, collect_form_parts, compute_landing_url, is_client_nav_enabled};
use super::http::{
    HttpResponse, StreamingHttpResponse, encode_multipart_parts, encode_urlencoded_parts,
    resolve_url,
};
use super::page::TestPage;
use super::partials::{apply_partial_swap, has_matching_region, parse_partial_response};
use super::realtime::{TestEventSource, TestWebSocket};
use super::streaming::{apply_stream_chunk, extract_shell_head_from_doc};
use crate::dom::events::HeadlessFormData;
use crate::dom::{NodeId, TestDocument};
use crate::islands::IslandRuntime;

impl TestPage {
    /// Performs a full HTTP `GET` navigation to `target`, resolving any
    /// streamed suspense chunks and hydrating the page.
    pub fn goto(&mut self, target: &str) -> Result<(), String> {
        let target_url = resolve_url(&self.current_url(), target)?;
        self.navigate_full("GET", target_url, Vec::new(), Vec::new(), true)
    }

    /// Performs a full HTTP `GET` navigation to `target` and stops after the
    /// initial streaming shell chunk arrives so tests can interact with shell
    /// islands while suspense boundaries remain pending.
    // [spec:frosh:req:testing.streaming]
    pub fn goto_streaming(&mut self, target: &str) -> Result<(), String> {
        let target_url = resolve_url(&self.current_url(), target)?;
        self.navigate_full_inner("GET", target_url, Vec::new(), Vec::new(), true, false)
    }

    /// Returns `true` if a streaming response still has unread chunks.
    pub fn has_pending_stream(&self) -> bool {
        self.pending_stream.is_some()
    }

    /// Reads and applies the next streamed suspense chunk from an open
    /// `render_stream` response. Returns `Ok(true)` if a boundary chunk was
    /// applied, or `Ok(false)` once the stream reaches EOF.
    // [spec:frosh:req:testing.streaming]
    pub fn next_stream_chunk(&mut self) -> Result<bool, String> {
        loop {
            let chunk = match self.pending_stream.as_mut() {
                Some(stream) => stream.next_chunk()?,
                None => return Ok(false),
            };
            let Some(bytes) = chunk else {
                self.pending_stream = None;
                return Ok(false);
            };
            let text = String::from_utf8_lossy(&bytes);
            let doc = self.document().clone();
            let path = self.current_url().path().to_owned();
            if apply_stream_chunk(
                &doc,
                &mut self.runtime,
                &text,
                &path,
                &mut self.shell_head_html,
            )? {
                return Ok(true);
            }
        }
    }

    /// Drains and applies all remaining streamed suspense chunks until EOF,
    /// returning the number of boundary chunks applied.
    // [spec:frosh:req:testing.streaming]
    pub fn finish_stream(&mut self) -> Result<usize, String> {
        let mut count = 0usize;
        while self.next_stream_chunk()? {
            count += 1;
        }
        Ok(count)
    }

    /// Reloads the current URL in full.
    pub fn reload(&mut self) -> Result<(), String> {
        let url = self.current_url();
        self.navigate_full("GET", url, Vec::new(), Vec::new(), false)
    }

    /// Navigates backward in history if an earlier entry exists.
    pub fn back(&mut self) -> Result<bool, String> {
        if self.history_index == 0 {
            return Ok(false);
        }
        self.history_index -= 1;
        let url = self.history[self.history_index].clone();
        self.navigate_history_target(url)?;
        Ok(true)
    }

    /// Navigates forward in history if a later entry exists.
    pub fn forward(&mut self) -> Result<bool, String> {
        if self.history_index + 1 >= self.history.len() {
            return Ok(false);
        }
        self.history_index += 1;
        let url = self.history[self.history_index].clone();
        self.navigate_history_target(url)?;
        Ok(true)
    }

    /// Opens a portless in-memory WebSocket connection to `target`, forwarding
    /// this page's cookies and origin.
    // [spec:frosh:req:testing.realtime-and-files]
    pub fn connect_ws(&mut self, target: &str) -> Result<TestWebSocket, String> {
        let Some(driver) = self.driver.as_ref() else {
            return Err("TestPage has no mounted App<S> for WebSocket connections".to_owned());
        };
        let url = resolve_url(&self.current_url(), target)?;
        TestWebSocket::connect(
            driver,
            &url,
            &[],
            &[],
            Some(&mut self.cookies),
            Some(self.scheduler.clock()),
        )
    }

    /// Opens a portless in-memory WebSocket connection to `target` with
    /// optional subprotocols and custom headers, forwarding this page's cookies.
    pub fn connect_ws_with(
        &mut self,
        target: &str,
        protocols: &[&str],
        headers: &[(&str, &str)],
    ) -> Result<TestWebSocket, String> {
        let Some(driver) = self.driver.as_ref() else {
            return Err("TestPage has no mounted App<S> for WebSocket connections".to_owned());
        };
        let url = resolve_url(&self.current_url(), target)?;
        TestWebSocket::connect(
            driver,
            &url,
            protocols,
            headers,
            Some(&mut self.cookies),
            Some(self.scheduler.clock()),
        )
    }

    /// Opens a portless in-memory Server-Sent Events stream at `target`,
    /// forwarding this page's cookies.
    // [spec:frosh:req:testing.realtime-and-files]
    pub fn connect_sse(&mut self, target: &str) -> Result<TestEventSource, String> {
        let Some(driver) = self.driver.as_ref() else {
            return Err("TestPage has no mounted App<S> for SSE streams".to_owned());
        };
        let url = resolve_url(&self.current_url(), target)?;
        TestEventSource::connect(
            driver,
            url,
            &[],
            Some(&mut self.cookies),
            Some(self.scheduler.clock()),
        )
    }

    /// Opens a portless in-memory Server-Sent Events stream at `target` with
    /// optional custom headers, forwarding this page's cookies.
    pub fn connect_sse_with(
        &mut self,
        target: &str,
        headers: &[(&str, &str)],
    ) -> Result<TestEventSource, String> {
        let Some(driver) = self.driver.as_ref() else {
            return Err("TestPage has no mounted App<S> for SSE streams".to_owned());
        };
        let url = resolve_url(&self.current_url(), target)?;
        TestEventSource::connect(
            driver,
            url,
            headers,
            Some(&mut self.cookies),
            Some(self.scheduler.clock()),
        )
    }

    pub(super) fn trigger_f_partial(
        &mut self,
        trigger: NodeId,
        partial_url: &str,
    ) -> Result<(), String> {
        if !is_client_nav_enabled(self.document(), trigger) {
            return Ok(());
        }
        let target_url = self.current_url();
        let fetch_url = resolve_url(&target_url, partial_url)?;
        self.navigate_partial(
            "GET",
            target_url,
            fetch_url,
            true,
            Vec::new(),
            Vec::new(),
            false,
            false,
        )
    }

    pub(super) fn follow_link(&mut self, link: NodeId, href: &str) -> Result<(), String> {
        let target_url = resolve_url(&self.current_url(), href)?;
        let partial_attr = self.document().attr(link, "f-partial");
        if is_client_nav_enabled(self.document(), link) {
            let fetch_url = match &partial_attr {
                Some(p) if !p.is_empty() => resolve_url(&self.current_url(), p)?,
                _ => target_url.clone(),
            };
            self.navigate_partial(
                "GET",
                target_url,
                fetch_url,
                partial_attr.is_some(),
                Vec::new(),
                Vec::new(),
                true,
                false,
            )
        } else {
            self.navigate_full("GET", target_url, Vec::new(), Vec::new(), true)
        }
    }

    pub(super) fn submit_form_node(
        &mut self,
        form: NodeId,
        submitter: Option<NodeId>,
    ) -> Result<(), String> {
        let parts = collect_form_parts(self.document(), form, submitter);
        let form_values = parts
            .iter()
            .map(|part| match part {
                FormPart::Text { name, value } => (name.clone(), FormValue::Text(value.clone())),
                FormPart::File { name, file } => (name.clone(), FormValue::Text(file.name.clone())),
            })
            .collect();
        let outcome = self.runtime.dispatch_event(
            form,
            "submit",
            PlatformEventData::new(Box::new(HeadlessFormData {
                value: String::new(),
                values: form_values,
            })),
            true,
        );
        if outcome.default_prevented {
            return Ok(());
        }

        let doc = self.document();
        let action = submitter
            .and_then(|s| doc.attr(s, "formaction"))
            .or_else(|| doc.attr(form, "action"))
            .unwrap_or_else(|| self.path());
        let method = submitter
            .and_then(|s| doc.attr(s, "formmethod"))
            .or_else(|| doc.attr(form, "method"))
            .unwrap_or_else(|| "GET".to_owned())
            .to_ascii_uppercase();
        let enctype = submitter
            .and_then(|s| doc.attr(s, "formenctype"))
            .or_else(|| doc.attr(form, "enctype"))
            .unwrap_or_else(|| "application/x-www-form-urlencoded".to_owned())
            .to_ascii_lowercase();
        let partial_attr = submitter
            .and_then(|s| doc.attr(s, "f-partial"))
            .or_else(|| doc.attr(form, "f-partial"));

        let mut target_url = resolve_url(&self.current_url(), &action)?;
        let (headers, body) = if method == "GET" {
            let query = String::from_utf8(encode_urlencoded_parts(&parts)).unwrap_or_default();
            target_url.set_query((!query.is_empty()).then_some(&query));
            (Vec::new(), Vec::new())
        } else if enctype.starts_with("multipart/form-data") {
            let boundary = "----froshTestBoundary7MA4YWxkTrZu0gW";
            let body = encode_multipart_parts(&parts, boundary);
            (
                vec![(
                    "Content-Type".to_owned(),
                    format!("multipart/form-data; boundary={boundary}"),
                )],
                body,
            )
        } else {
            let body = encode_urlencoded_parts(&parts);
            (
                vec![(
                    "Content-Type".to_owned(),
                    "application/x-www-form-urlencoded".to_owned(),
                )],
                body,
            )
        };

        let trigger = submitter.unwrap_or(form);
        if is_client_nav_enabled(doc, trigger) {
            let mut fetch_url = match &partial_attr {
                Some(p) if !p.is_empty() => resolve_url(&self.current_url(), p)?,
                _ => target_url.clone(),
            };
            if method == "GET"
                && partial_attr.is_some()
                && let Some(form_q) = target_url.query()
                && !form_q.is_empty()
            {
                let combined = match fetch_url.query() {
                    Some(existing) if !existing.is_empty() => format!("{existing}&{form_q}"),
                    _ => form_q.to_owned(),
                };
                fetch_url.set_query(Some(&combined));
            }
            self.navigate_partial(
                &method,
                target_url,
                fetch_url,
                partial_attr.is_some(),
                headers,
                body,
                true,
                false,
            )
        } else {
            self.navigate_full(&method, target_url, headers, body, true)
        }
    }

    fn navigate_history_target(&mut self, url: Url) -> Result<(), String> {
        let root = self
            .document()
            .body()
            .unwrap_or_else(|| self.document().document_node());
        if is_client_nav_enabled(self.document(), root) {
            self.navigate_partial(
                "GET",
                url.clone(),
                url,
                false,
                Vec::new(),
                Vec::new(),
                false,
                true,
            )
        } else {
            self.navigate_full("GET", url, Vec::new(), Vec::new(), false)
        }
    }

    fn navigate_full(
        &mut self,
        method: &str,
        url: Url,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        record_history: bool,
    ) -> Result<(), String> {
        self.navigate_full_inner(method, url, headers, body, record_history, true)
    }

    fn navigate_full_inner(
        &mut self,
        method: &str,
        url: Url,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        record_history: bool,
        drain_stream: bool,
    ) -> Result<(), String> {
        self.pending_stream = None;
        let mut resp = self.send_request_streaming(method, url, &headers, body, false)?;
        self.status = resp.status;
        self.response_headers = resp.headers.clone();
        if record_history {
            self.push_history(resp.final_url.clone());
        } else {
            self.history[self.history_index] = resp.final_url.clone();
        }
        let is_html = resp.header("content-type").is_none_or(|ct| {
            let ct = ct.to_ascii_lowercase();
            ct.starts_with("text/html") || ct.starts_with("application/xhtml+xml")
        });
        let text = resp.initial_text();
        if is_html {
            self.load_html_document(&text)?;
            self.pending_stream = resp.stream.take();
            if drain_stream {
                self.finish_stream()?;
            }
        } else {
            let full = resp.into_full()?;
            self.load_plain_text_document(&full.text())?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn navigate_partial(
        &mut self,
        method: &str,
        target_url: Url,
        fetch_url: Url,
        used_f_partial: bool,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        record_history: bool,
        is_history_nav: bool,
    ) -> Result<(), String> {
        self.pending_stream = None;
        let resp = self.send_request(method, fetch_url, &headers, body, true)?;
        self.status = resp.status;
        self.response_headers = resp.headers.clone();

        let landing = compute_landing_url(&resp, &target_url, used_f_partial, method);
        let text = resp.text();

        if resp.is_html()
            && let Some(parsed) = parse_partial_response(&text)
            && has_matching_region(self.document(), &parsed)
        {
            let landing_path = landing.path().to_owned();
            if record_history {
                self.push_history(landing);
            } else {
                self.history[self.history_index] = landing;
            }
            apply_partial_swap(&mut self.runtime, &parsed, &landing_path, is_history_nav);
            return Ok(());
        }

        // Fallback: non-swappable GET reloads in full; POST shows body as-is.
        if record_history {
            self.push_history(landing.clone());
        } else {
            self.history[self.history_index] = landing.clone();
        }
        if method == "GET" && resp.status != 204 {
            self.navigate_full("GET", landing, Vec::new(), Vec::new(), false)
        } else if resp.status != 204 {
            if resp.is_html() {
                self.load_html_document(&text)
            } else {
                self.load_plain_text_document(&text)
            }
        } else {
            Ok(())
        }
    }

    fn send_request(
        &mut self,
        method: &str,
        url: Url,
        headers: &[(String, String)],
        body: Vec<u8>,
        is_partial: bool,
    ) -> Result<HttpResponse, String> {
        let Some(driver) = self.driver.clone() else {
            return Err("TestPage has no mounted App<S> for HTTP requests".to_owned());
        };
        driver.send(
            method,
            url,
            headers,
            body,
            is_partial,
            &mut self.cookies,
            self.scheduler.clock(),
            &mut self.requests,
        )
    }

    fn send_request_streaming(
        &mut self,
        method: &str,
        url: Url,
        headers: &[(String, String)],
        body: Vec<u8>,
        is_partial: bool,
    ) -> Result<StreamingHttpResponse, String> {
        let Some(driver) = self.driver.clone() else {
            return Err("TestPage has no mounted App<S> for HTTP requests".to_owned());
        };
        driver.send_streaming(
            method,
            url,
            headers,
            body,
            is_partial,
            &mut self.cookies,
            self.scheduler.clock(),
            &mut self.requests,
        )
    }

    pub(super) fn load_html_document(&mut self, html: &str) -> Result<(), String> {
        let doc = TestDocument::parse_html(html);
        let shell_head = extract_shell_head_from_doc(&doc);
        self.shell_head_html = shell_head.clone();
        self.runtime = IslandRuntime::new(doc, self.islands.clone(), self.scheduler.clone());
        self.runtime.set_current_path(self.current_url().path());
        self.runtime
            .hydrate_document_with_shell_head(shell_head.as_deref())?;
        Ok(())
    }

    fn load_plain_text_document(&mut self, text: &str) -> Result<(), String> {
        let doc = TestDocument::parse_html(
            "<!DOCTYPE html><html><head></head><body><pre></pre></body></html>",
        );
        if let Ok(Some(pre)) = doc.query("pre") {
            let txt = doc.create_text(text);
            doc.append_child(pre, txt);
        }
        self.shell_head_html = None;
        self.runtime = IslandRuntime::new(doc, self.islands.clone(), self.scheduler.clone());
        self.runtime.set_current_path(self.current_url().path());
        Ok(())
    }
}
