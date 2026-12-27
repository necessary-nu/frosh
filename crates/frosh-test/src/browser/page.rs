use std::time::Duration;

use dioxus::html::{FormValue, PlatformEventData};
use url::Url;

use super::app::ElementHandle;
use super::cookies::{Cookie, CookieJar};
use super::forms::{
    collect_form_fields, find_ancestor_tag, find_submit_control, keyboard_data_from_str,
};
use super::http::{BASE_ORIGIN, HttpDriver, PendingBodyStream, RecordedRequest};
use crate::dom::events::{HeadlessFocusData, HeadlessFormData, HeadlessMouseData, event_bubbles};
use crate::dom::{NodeId, TestDocument, TestFile};
use crate::islands::{IslandRuntime, TestIslandRegistry};
use crate::scheduler::TestScheduler;

/// Headless browser page bound to a Frosh `App<S>` (or standalone HTML).
///
/// Owns an isolated DOM, hydrated native islands, `SignalHub`, cookie jar,
/// request log, and navigation history.
// [spec:frosh:req:testing.browser]
pub struct TestPage {
    pub(super) driver: Option<HttpDriver>,
    pub(super) islands: TestIslandRegistry,
    pub(super) scheduler: TestScheduler,
    pub(super) runtime: IslandRuntime,
    pub(super) cookies: CookieJar,
    pub(super) requests: Vec<RecordedRequest>,
    pub(super) history: Vec<Url>,
    pub(super) history_index: usize,
    pub(super) status: u16,
    pub(super) response_headers: Vec<(String, String)>,
    pub(super) pending_stream: Option<PendingBodyStream>,
    pub(super) shell_head_html: Option<String>,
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
            pending_stream: None,
            shell_head_html: None,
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

        if let Some(trigger) = self
            .document()
            .ancestors(node)
            .into_iter()
            .find(|&n| self.document().attr(n, "f-partial").is_some())
            && let Some(partial_url) = self.document().attr(trigger, "f-partial")
            && !partial_url.is_empty()
        {
            return self.trigger_f_partial(trigger, &partial_url);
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

    /// Attaches a single file to an `<input type="file">` matched by `selector`
    /// and fires `input` and `change`.
    // [spec:frosh:req:testing.realtime-and-files]
    pub fn set_file(
        &mut self,
        selector: &str,
        name: impl Into<String>,
        content_type: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) -> Result<(), String> {
        self.set_files(selector, vec![TestFile::new(name, content_type, bytes)])
    }

    /// Attaches one or more files to an `<input type="file">` matched by
    /// `selector` and fires `input` and `change`.
    // [spec:frosh:req:testing.realtime-and-files]
    pub fn set_files(&mut self, selector: &str, files: Vec<TestFile>) -> Result<(), String> {
        let node = self.find(selector)?.id();
        let display = files.first().map(|f| f.name.clone()).unwrap_or_default();
        self.document().set_files(node, files);
        self.fire_form_input_change(node, display);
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

    /// Dispatches an arbitrary window event (such as `"resize"` or `"online"`)
    /// to `use_window_event(event_name, ...)` listeners.
    // [spec:frosh:req:testing.realtime-and-files]
    pub fn window_event(&mut self, event_name: &str) -> bool {
        self.runtime
            .dispatch_window_event(event_name, PlatformEventData::new(Box::new(())))
    }

    /// Dispatches an arbitrary document event (such as `"visibilitychange"`) to
    /// `use_document_event(event_name, ...)` listeners.
    // [spec:frosh:req:testing.realtime-and-files]
    pub fn document_event(&mut self, event_name: &str) -> bool {
        self.runtime
            .dispatch_document_event(event_name, PlatformEventData::new(Box::new(())))
    }

    pub(super) fn current_url(&self) -> Url {
        self.history[self.history_index].clone()
    }

    pub(super) fn push_history(&mut self, url: Url) {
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
}
