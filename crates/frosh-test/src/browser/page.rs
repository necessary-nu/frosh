use std::time::Duration;

use dioxus::html::{FormValue, PlatformEventData};
use url::Url;

use super::app::ElementHandle;
use super::cookies::{Cookie, CookieJar};
use super::forms::{
    collect_form_fields, compute_landing_url, find_ancestor_tag, find_submit_control,
    is_client_nav_enabled, keyboard_data_from_str,
};
use super::http::{
    BASE_ORIGIN, HttpDriver, HttpResponse, RecordedRequest, encode_multipart, encode_urlencoded,
    resolve_url,
};
use super::partials::{apply_partial_swap, has_matching_region, parse_partial_response};
use crate::dom::events::{HeadlessFocusData, HeadlessFormData, HeadlessMouseData, event_bubbles};
use crate::dom::{NodeId, TestDocument};
use crate::islands::{IslandRuntime, TestIslandRegistry};
use crate::scheduler::TestScheduler;

/// Headless browser page bound to a Frosh `App<S>` (or standalone HTML).
///
/// Owns an isolated DOM, hydrated native islands, `SignalHub`, cookie jar,
/// request log, and navigation history.
// [spec:frosh:req:testing.browser]
pub struct TestPage {
    driver: Option<HttpDriver>,
    islands: TestIslandRegistry,
    scheduler: TestScheduler,
    runtime: IslandRuntime,
    cookies: CookieJar,
    requests: Vec<RecordedRequest>,
    history: Vec<Url>,
    history_index: usize,
    status: u16,
    response_headers: Vec<(String, String)>,
}

impl TestPage {
    pub(crate) fn new(
        driver: Option<HttpDriver>,
        islands: TestIslandRegistry,
        scheduler: TestScheduler,
        initial_url: Url,
    ) -> Self {
        let doc = TestDocument::empty();
        let runtime = IslandRuntime::new(doc, islands.clone(), scheduler.clone());
        Self {
            driver,
            islands,
            scheduler,
            runtime,
            cookies: CookieJar::new(),
            requests: Vec::new(),
            history: vec![initial_url],
            history_index: 0,
            status: 200,
            response_headers: Vec::new(),
        }
    }

    pub(crate) fn from_html(
        html: &str,
        islands: TestIslandRegistry,
        scheduler: TestScheduler,
    ) -> Result<Self, String> {
        let base =
            Url::parse(BASE_ORIGIN).map_err(|err| format!("failed parsing base origin: {err}"))?;
        let mut page = Self::new(None, islands, scheduler, base);
        page.load_html_document(html)?;
        Ok(page)
    }

    pub fn document(&self) -> &TestDocument {
        self.runtime.document()
    }

    pub fn html(&self) -> String {
        self.document().to_html()
    }

    pub fn title(&self) -> Option<String> {
        self.document().title()
    }

    pub fn head_html(&self) -> String {
        self.document()
            .head()
            .map(|h| self.document().inner_html(h))
            .unwrap_or_default()
    }

    pub fn url(&self) -> String {
        self.current_url().to_string()
    }

    pub fn path(&self) -> String {
        let url = self.current_url();
        match url.query() {
            Some(q) => format!("{}?{q}", url.path()),
            None => url.path().to_owned(),
        }
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn response_headers(&self) -> &[(String, String)] {
        &self.response_headers
    }

    pub fn response_header(&self, name: &str) -> Option<&str> {
        self.response_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn cookies(&self) -> Vec<Cookie> {
        self.cookies.all(self.scheduler.clock())
    }

    pub fn cookie(&self, name: &str) -> Option<String> {
        self.cookies
            .get(name, self.scheduler.clock())
            .map(ToOwned::to_owned)
    }

    pub fn set_cookie(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.cookies.set_simple(name, value);
    }

    pub fn requests(&self) -> &[RecordedRequest] {
        &self.requests
    }

    pub fn last_request(&self) -> Option<&RecordedRequest> {
        self.requests.last()
    }

    pub fn clear_requests(&mut self) {
        self.requests.clear();
    }

    pub fn errors(&self) -> Vec<String> {
        self.runtime.errors()
    }

    pub fn mounted_islands(&self) -> usize {
        self.runtime.mounted_count()
    }

    pub fn run_until_parked(&mut self) {
        self.runtime.flush();
    }

    pub fn advance_clock(&mut self, duration: Duration) {
        self.scheduler.advance_clock(duration);
        self.runtime.flush();
    }

    /// Queries the first matching element by CSS selector.
    pub fn query(&self, selector: &str) -> Result<Option<ElementHandle>, String> {
        let doc = self.document().clone();
        Ok(doc.query(selector)?.map(|id| ElementHandle::new(doc, id)))
    }

    /// Queries all matching elements by CSS selector in document order.
    pub fn query_all(&self, selector: &str) -> Result<Vec<ElementHandle>, String> {
        let doc = self.document().clone();
        Ok(doc
            .query_all(selector)?
            .into_iter()
            .map(|id| ElementHandle::new(doc.clone(), id))
            .collect())
    }

    /// Finds the first matching element or returns an error naming the selector.
    pub fn find(&self, selector: &str) -> Result<ElementHandle, String> {
        self.query(selector)?
            .ok_or_else(|| format!("no element matched selector `{selector}`"))
    }

    /// Performs a full HTTP `GET` navigation to `target` and hydrates the page.
    pub fn goto(&mut self, target: &str) -> Result<(), String> {
        let target_url = resolve_url(&self.current_url(), target)?;
        self.navigate_full("GET", target_url, Vec::new(), Vec::new(), true)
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

    /// Clicks the first element matching `selector`, running Dioxus handlers and
    /// performing default browser actions (checkbox toggle, form submit, link navigation).
    pub fn click(&mut self, selector: &str) -> Result<(), String> {
        let node = self.find(selector)?.id();
        self.click_node(node)
    }

    pub fn click_node(&mut self, node: NodeId) -> Result<(), String> {
        let outcome = self.runtime.dispatch_event(
            node,
            "click",
            PlatformEventData::new(Box::new(HeadlessMouseData::default())),
            true,
        );
        if outcome.default_prevented {
            return Ok(());
        }

        let tag = self.document().tag_name(node).unwrap_or_default();
        let input_type = self
            .document()
            .attr(node, "type")
            .unwrap_or_default()
            .to_ascii_lowercase();

        if tag == "input" && matches!(input_type.as_str(), "checkbox" | "radio") {
            let next = !self.document().is_checked(node);
            self.document().set_checked(node, next);
            let val = if next { "true" } else { "false" }.to_owned();
            self.fire_form_input_change(node, val);
            return Ok(());
        }

        if let Some(submitter) = find_submit_control(self.document(), node)
            && let Some(form) = find_ancestor_tag(self.document(), submitter, "form")
        {
            return self.submit_form_node(form, Some(submitter));
        }

        if let Some(link) = find_ancestor_tag(self.document(), node, "a")
            && let Some(href) = self.document().attr(link, "href")
        {
            return self.follow_link(link, &href);
        }

        Ok(())
    }

    /// Sets the value of an `<input>`, `<textarea>`, or `<select>` and fires
    /// `input` and `change` events.
    pub fn fill(&mut self, selector: &str, value: &str) -> Result<(), String> {
        let node = self.find(selector)?.id();
        self.document().set_value(node, value);
        self.fire_form_input_change(node, value.to_owned());
        Ok(())
    }

    /// Appends typed text to an input/textarea, firing `input` and `change`.
    pub fn type_text(&mut self, selector: &str, text: &str) -> Result<(), String> {
        let node = self.find(selector)?.id();
        let mut current = self.document().value(node);
        current.push_str(text);
        self.document().set_value(node, &current);
        self.fire_form_input_change(node, current);
        Ok(())
    }

    /// Selects an option value on a `<select>` element and fires `input` and `change`.
    pub fn select(&mut self, selector: &str, value: &str) -> Result<(), String> {
        let node = self.find(selector)?.id();
        self.document().set_value(node, value);
        self.fire_form_input_change(node, value.to_owned());
        Ok(())
    }

    /// Sets a checkbox's checked state and fires `input` and `change`.
    pub fn check(&mut self, selector: &str, checked: bool) -> Result<(), String> {
        let node = self.find(selector)?.id();
        self.document().set_checked(node, checked);
        self.fire_form_input_change(node, checked.to_string());
        Ok(())
    }

    /// Submits the `<form>` matched by `selector`.
    pub fn submit(&mut self, selector: &str) -> Result<(), String> {
        let form = self.find(selector)?.id();
        self.submit_form_node(form, None)
    }

    pub fn focus(&mut self, selector: &str) -> Result<(), String> {
        let node = self.find(selector)?.id();
        if let Some(prev) = self.document().focused()
            && prev != node
        {
            self.runtime.dispatch_event(
                prev,
                "blur",
                PlatformEventData::new(Box::new(HeadlessFocusData)),
                event_bubbles("blur"),
            );
        }
        self.document().set_focused(Some(node));
        self.runtime.dispatch_event(
            node,
            "focus",
            PlatformEventData::new(Box::new(HeadlessFocusData)),
            event_bubbles("focus"),
        );
        Ok(())
    }

    pub fn blur(&mut self, selector: &str) -> Result<(), String> {
        let node = self.find(selector)?.id();
        if self.document().focused() == Some(node) {
            self.document().set_focused(None);
        }
        self.runtime.dispatch_event(
            node,
            "blur",
            PlatformEventData::new(Box::new(HeadlessFocusData)),
            event_bubbles("blur"),
        );
        Ok(())
    }

    /// Dispatches `keydown` and `keyup` for `key` on the element matched by `selector`.
    pub fn press_key(&mut self, selector: &str, key: &str) -> Result<(), String> {
        let node = self.find(selector)?.id();
        let data = keyboard_data_from_str(key);
        self.runtime.dispatch_event(
            node,
            "keydown",
            PlatformEventData::new(Box::new(data.clone())),
            true,
        );
        self.runtime
            .dispatch_event(node, "keyup", PlatformEventData::new(Box::new(data)), true);
        Ok(())
    }

    /// Dispatches a window `keydown` event to `use_window_event("keydown", ...)` listeners.
    pub fn window_keydown(&mut self, key: &str) -> bool {
        let data = keyboard_data_from_str(key);
        self.runtime
            .dispatch_window_event("keydown", PlatformEventData::new(Box::new(data)))
    }

    /// Dispatches a document `keydown` event to `use_document_event("keydown", ...)` listeners.
    pub fn document_keydown(&mut self, key: &str) -> bool {
        let data = keyboard_data_from_str(key);
        self.runtime
            .dispatch_document_event("keydown", PlatformEventData::new(Box::new(data)))
    }

    fn current_url(&self) -> Url {
        self.history[self.history_index].clone()
    }

    fn push_history(&mut self, url: Url) {
        self.history.truncate(self.history_index + 1);
        self.history.push(url);
        self.history_index = self.history.len() - 1;
    }

    fn fire_form_input_change(&mut self, node: NodeId, value: String) {
        let values = find_ancestor_tag(self.document(), node, "form")
            .map(|f| collect_form_fields(self.document(), f, None))
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| (k, FormValue::Text(v)))
            .collect();
        let data = HeadlessFormData { value, values };
        self.runtime.dispatch_event(
            node,
            "input",
            PlatformEventData::new(Box::new(data.clone())),
            true,
        );
        self.runtime
            .dispatch_event(node, "change", PlatformEventData::new(Box::new(data)), true);
    }

    fn follow_link(&mut self, link: NodeId, href: &str) -> Result<(), String> {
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
            )
        } else {
            self.navigate_full("GET", target_url, Vec::new(), Vec::new(), true)
        }
    }

    fn submit_form_node(&mut self, form: NodeId, submitter: Option<NodeId>) -> Result<(), String> {
        let fields = collect_form_fields(self.document(), form, submitter);
        let form_values = fields
            .iter()
            .map(|(k, v)| (k.clone(), FormValue::Text(v.clone())))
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
            let query = String::from_utf8(encode_urlencoded(&fields)).unwrap_or_default();
            target_url.set_query((!query.is_empty()).then_some(&query));
            (Vec::new(), Vec::new())
        } else if enctype.starts_with("multipart/form-data") {
            let boundary = "----froshTestBoundary7MA4YWxkTrZu0gW";
            let body = encode_multipart(&fields, boundary);
            (
                vec![(
                    "Content-Type".to_owned(),
                    format!("multipart/form-data; boundary={boundary}"),
                )],
                body,
            )
        } else {
            let body = encode_urlencoded(&fields);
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
            if method == "GET" && partial_attr.is_some() {
                fetch_url.set_query(target_url.query());
            }
            self.navigate_partial(
                &method,
                target_url,
                fetch_url,
                partial_attr.is_some(),
                headers,
                body,
                true,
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
        let resp = self.send_request(method, url, &headers, body, false)?;
        self.status = resp.status;
        self.response_headers = resp.headers.clone();
        if record_history {
            self.push_history(resp.final_url.clone());
        } else {
            self.history[self.history_index] = resp.final_url.clone();
        }
        let html = resp.text();
        self.load_html_document(&html)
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
    ) -> Result<(), String> {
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
            apply_partial_swap(&mut self.runtime, &parsed, &landing_path);
            return Ok(());
        }

        // Fallback: non-swappable GET reloads in full; POST shows text body as-is.
        if record_history {
            self.push_history(landing.clone());
        } else {
            self.history[self.history_index] = landing.clone();
        }
        if method == "GET" && resp.status != 204 {
            self.navigate_full("GET", landing, Vec::new(), Vec::new(), false)
        } else if resp.status != 204 {
            self.load_html_document(&text)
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

    fn load_html_document(&mut self, html: &str) -> Result<(), String> {
        let doc = TestDocument::parse_html(html);
        self.runtime = IslandRuntime::new(doc, self.islands.clone(), self.scheduler.clone());
        self.runtime.hydrate_document()?;
        Ok(())
    }
}
