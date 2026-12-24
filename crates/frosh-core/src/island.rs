use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IslandInstance {
    pub id: usize,
    pub name: String,
    pub props: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsIslandInstance {
    pub id: usize,
    pub module: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export: Option<String>,
    pub props: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FroshPageState {
    #[serde(default)]
    pub islands: Vec<IslandInstance>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub js_islands: Vec<JsIslandInstance>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub signals: BTreeMap<String, Value>,
}

impl FroshPageState {
    pub fn is_empty(&self) -> bool {
        self.islands.is_empty() && self.js_islands.is_empty() && self.signals.is_empty()
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod ssr_support {
    use std::cell::RefCell;
    use std::collections::btree_map::Entry;
    use std::collections::{BTreeMap, HashMap};
    use std::hash::{BuildHasher, RandomState};
    use std::ops::Range;
    use std::rc::Rc;
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    use dioxus::dioxus_vdom::{CapturedError, ComponentFunction, with_owner};
    use dioxus::prelude::*;
    use serde::Serialize;
    use serde_json::Value;

    use super::{FroshPageState, IslandInstance, JsIslandInstance};
    use crate::error_boundary::{Outcome, TakenErrors, render_with_marks};
    use crate::head::{HeadElement, split_head_elements};
    use crate::html_scan::{Edits, Tag, Token, Tokens};
    use crate::island_html::{
        RenderedIsland, RenderedJsIsland, write_js_wrapper_html, write_wrapper_html,
    };
    use crate::markers::{MARKER_ATTR, Marker, RenderToken, disarm_tag, is_own_comment};
    use crate::partial::{CLOSE_COMMENT, OPEN_COMMENT};
    use crate::signal_ref::{SLOT_KEY, to_wire};

    /// The first ids a render hands out. A page rendered in several passes
    /// starts each pass at the ids the previous one stopped at, because the
    /// browser looks islands and slots up by id across the page.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct IslandIds {
        islands: usize,
        js_islands: usize,
        slots: usize,
    }

    #[derive(Default)]
    struct IslandCollector {
        token: RenderToken,
        depth: usize,
        next: IslandIds,
        state: FroshPageState,
        rendered: Vec<RenderedIsland>,
        rendered_js: Vec<RenderedJsIsland>,
        slots: Vec<SlotTemplate>,
        slot_heads: Vec<HeadElement>,
        slot_ids: HashMap<u64, usize>,
        failed_slots: BTreeMap<usize, FailedSlot>,
        taken_errors: Vec<CapturedError>,
        /// In the order in which they came into `state`.
        signal_ids: Vec<String>,
        suspended: bool,
        error: Option<CapturedError>,
    }

    /// A slot whose content failed. The component that shows it, or the island
    /// it goes to, fails with it.
    struct FailedSlot {
        error: CapturedError,
        is_reported: bool,
    }

    /// How much a collector held before an attempt at a render.
    struct Checkpoint {
        next: IslandIds,
        islands: usize,
        js_islands: usize,
        rendered: usize,
        rendered_js: usize,
        slots: usize,
        slot_heads: usize,
        signals: usize,
        taken_errors: usize,
        suspended: bool,
    }

    thread_local! {
        static COLLECTOR: RefCell<Option<IslandCollector>> = const { RefCell::new(None) };
    }

    /// The HTML the browser copies when an island shows a slot that is not
    /// in the page already.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct SlotTemplate {
        pub id: usize,
        pub html: String,
    }

    #[derive(Debug, Default)]
    pub struct CollectedRender {
        pub html: String,
        pub state: FroshPageState,
        pub slots: Vec<SlotTemplate>,
        /// What every `Head` adds to the page, those in its slots last.
        pub head: Vec<HeadElement>,
        pub next_ids: IslandIds,
        /// Whether a component suspended where no island can finish it.
        pub suspended: bool,
        /// Why a component failed, unless an `ErrorBoundary` took the error. That
        /// of a panic does not hold its message.
        pub error: Option<CapturedError>,
        pub taken_errors: Vec<CapturedError>,
    }

    fn with_collector<T>(run: impl FnOnce(&mut IslandCollector) -> T) -> Option<T> {
        COLLECTOR.with(|cell| cell.borrow_mut().as_mut().map(run))
    }

    /// Renders server components to HTML. The server does not run what a
    /// component suspends on, so the render that collects this one is marked.
    // [spec:frosh:req:ssr.render-html+1]
    // [spec:frosh:req:ssr.suspended-components]
    pub fn render_element(element: Element) -> String {
        let (html, error) = render_children(element);
        with_collector(|collector| collector.error = collector.error.take().or(error));
        html
    }

    /// Leaves it to the caller to fail with the error.
    pub(crate) fn render_children(children: Element) -> (String, Option<CapturedError>) {
        render_vdom(|| VirtualDom::new_with_props(|children: Element| children, children.clone()))
    }

    /// Renders the tree that `build` makes until each `ErrorBoundary` that takes
    /// an error shows its fallback, and returns the error that none took. A
    /// component that suspends inside an island carries on in the browser.
    // [spec:frosh:req:ssr.failed-components]
    // [spec:frosh:req:ssr.error-boundaries]
    fn render_vdom(build: impl Fn() -> VirtualDom) -> (String, Option<CapturedError>) {
        let start = with_collector(|collector| collector.checkpoint());
        let mut taken = TakenErrors::default();
        loop {
            let mut vdom = build();
            // Dioxus keeps the owner of new signals in a thread-local, and a panic
            // in the making of a prop leaves the prop's owner there. Without owners
            // of their own, the signals of all later requests would stay in memory.
            let sync_owner = SyncStorage::owner();
            let owner = UnsyncStorage::owner();
            let outcome = with_owner(sync_owner.clone(), || {
                with_owner(owner.clone(), || taken.rebuild(&mut vdom))
            });
            let error = match outcome {
                Outcome::Whole => None,
                Outcome::Failed(error) => Some(error),
                Outcome::Again => {
                    // What a component does when it is dropped may still read its
                    // signals.
                    drop(vdom);
                    if let Some(start) = &start {
                        with_collector(|collector| collector.return_to(start));
                    }
                    continue;
                }
            };
            let shows_fallbacks = !taken.all.is_empty();
            with_collector(|collector| {
                collector.suspended |= vdom.suspended_tasks_remaining() && collector.depth == 0;
                collector.taken_errors.append(&mut taken.all);
            });
            let html = if is_inside_island() && shows_fallbacks {
                render_with_marks(&vdom)
            } else {
                dioxus_ssr::render(&vdom)
            };
            drop(vdom);
            return (html, error);
        }
    }

    /// A browser page can hold the output of many renders, and of more than one
    /// server process, and these ids must be unique among all of it. They are
    /// hashed because a plain count would tell visitors how busy the server is.
    // [spec:frosh:req:islands.unnamed-signals]
    pub fn next_signal_id() -> String {
        static PROCESS_KEY: LazyLock<RandomState> = LazyLock::new(RandomState::new);
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = PROCESS_KEY.hash_one(NEXT.fetch_add(1, Ordering::Relaxed));
        format!("sig_{id:016x}")
    }

    // [spec:frosh:req:islands.outermost-nesting]
    pub fn is_inside_island() -> bool {
        COLLECTOR.with(|cell| {
            cell.borrow()
                .as_ref()
                .is_some_and(|collector| collector.depth > 0)
        })
    }

    impl IslandCollector {
        /// Moves the values that signal references carry into the page state, so
        /// that each is sent once. Serialising a signal cannot do this, because
        /// `rsx!` serialises some props before the render that collects islands.
        // [spec:frosh:req:islands.signal-sync+1]
        fn extract_signal_values(&mut self, props: &mut Value) {
            to_wire(props, &mut |id, value| self.add_signal(id, value));
        }

        fn add_signal(&mut self, id: &str, value: Value) -> Option<Value> {
            match self.state.signals.entry(id.to_owned()) {
                Entry::Vacant(entry) => {
                    entry.insert(value);
                    self.signal_ids.push(id.to_owned());
                    None
                }
                // Two signals with one name can be given different values. The
                // browser hydrates the later island with the value its HTML was
                // rendered with.
                Entry::Occupied(sent) => (*sent.get() != value).then_some(value),
            }
        }

        fn checkpoint(&self) -> Checkpoint {
            Checkpoint {
                next: self.next,
                islands: self.state.islands.len(),
                js_islands: self.state.js_islands.len(),
                rendered: self.rendered.len(),
                rendered_js: self.rendered_js.len(),
                slots: self.slots.len(),
                slot_heads: self.slot_heads.len(),
                signals: self.signal_ids.len(),
                taken_errors: self.taken_errors.len(),
                suspended: self.suspended,
            }
        }

        /// Forgets what came after `start`, so that nothing of a component that
        /// a fallback replaced reaches the browser.
        // [spec:frosh:req:ssr.error-boundaries]
        fn return_to(&mut self, start: &Checkpoint) {
            self.next = start.next;
            self.state.islands.truncate(start.islands);
            self.state.js_islands.truncate(start.js_islands);
            self.rendered.truncate(start.rendered);
            self.rendered_js.truncate(start.rendered_js);
            self.slots.truncate(start.slots);
            self.slot_heads.truncate(start.slot_heads);
            self.slot_ids.retain(|_, id| *id < start.next.slots);
            self.failed_slots.retain(|id, _| *id < start.next.slots);
            for id in self.signal_ids.drain(start.signals..) {
                self.state.signals.remove(&id);
            }
            self.taken_errors.truncate(start.taken_errors);
            self.suspended = start.suspended;
        }

        fn failed_slot_in(&mut self, props: &Value) -> Option<CapturedError> {
            if self.failed_slots.is_empty() {
                return None;
            }
            match props {
                Value::Object(fields) => {
                    let id = fields.get(SLOT_KEY).and_then(Value::as_u64);
                    id.and_then(|id| self.report_slot(id as usize))
                        .or_else(|| fields.values().find_map(|props| self.failed_slot_in(props)))
                }
                Value::Array(items) => items.iter().find_map(|props| self.failed_slot_in(props)),
                _ => None,
            }
        }

        fn report_slot(&mut self, id: usize) -> Option<CapturedError> {
            let slot = self.failed_slots.get_mut(&id)?;
            slot.is_reported = true;
            Some(slot.error.clone())
        }
    }

    /// Why the content of a slot failed. Inside an island nothing may fail for
    /// it, since the island would not fail in the browser.
    // [spec:frosh:req:ssr.error-boundaries]
    pub(crate) fn slot_error(id: usize) -> Option<CapturedError> {
        with_collector(|collector| match collector.depth {
            0 => collector.report_slot(id),
            _ => None,
        })?
    }

    impl IslandIds {
        /// Moves ids that were counted from zero in a separate render behind
        /// the ones already handed out.
        // [spec:frosh:req:ssr.html-scanning]
        fn rebase_html(&self, html: &str) -> String {
            use std::fmt::Write;
            let mut edits = Edits::new(html);
            for token in Tokens::new(html) {
                let Token::Open(tag) = token else {
                    continue;
                };
                for attr in tag.attrs() {
                    let offset = match attr.name {
                        "data-frosh-id" => self.islands,
                        "data-frosh-js-id" => self.js_islands,
                        "data-frosh-slot-target" => self.slots,
                        _ => continue,
                    };
                    if let Ok(id) = attr.value.parse::<usize>() {
                        let value = attr.value_start..attr.value_start + attr.value.len();
                        let _ = write!(edits.replace(value), "{}", id + offset);
                    }
                }
            }
            edits.finish().unwrap_or_else(|| html.to_owned())
        }

        fn rebase_slot_refs(&self, value: &mut Value) {
            match value {
                Value::Object(map) => {
                    for (key, value) in map {
                        if key == "$frosh_slot"
                            && let Some(id) = value.as_u64()
                            && let Some(id) = id.checked_add(self.slots as u64)
                        {
                            *value = id.into();
                        } else {
                            self.rebase_slot_refs(value);
                        }
                    }
                }
                Value::Array(items) => {
                    for item in items {
                        self.rebase_slot_refs(item);
                    }
                }
                _ => {}
            }
        }
    }

    /// Adds a slot to the running render the first time the slot is used in
    /// it. `key` identifies the slot, not its content.
    // [spec:frosh:req:islands.slot-reviver+2]
    pub fn register_slot(key: u64, content: &CollectedRender) -> Option<usize> {
        COLLECTOR.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let collector = borrow.as_mut()?;
            if let Some(&id) = collector.slot_ids.get(&key) {
                return Some(id);
            }
            let base = collector.next;

            for island in &content.state.islands {
                let mut island = island.clone();
                island.id += base.islands;
                base.rebase_slot_refs(&mut island.props);
                collector.state.islands.push(island);
            }
            for js_island in &content.state.js_islands {
                let mut js_island = js_island.clone();
                js_island.id += base.js_islands;
                base.rebase_slot_refs(&mut js_island.props);
                collector.state.js_islands.push(js_island);
            }
            for (id, value) in &content.state.signals {
                if !collector.state.signals.contains_key(id) {
                    collector.add_signal(id, value.clone());
                }
            }
            for slot in &content.slots {
                collector.slots.push(SlotTemplate {
                    id: slot.id + base.slots,
                    html: base.rebase_html(&slot.html),
                });
            }
            collector.suspended |= content.suspended;
            let taken_errors = content.taken_errors.iter().cloned();
            collector.taken_errors.extend(taken_errors);
            collector.slot_heads.extend(content.head.iter().cloned());
            collector.next.islands += content.next_ids.islands;
            collector.next.js_islands += content.next_ids.js_islands;
            collector.next.slots += content.next_ids.slots;

            let id = collector.next.slots;
            collector.next.slots += 1;
            collector.slot_ids.insert(key, id);
            if let Some(error) = &content.error {
                let failed = FailedSlot {
                    error: error.clone(),
                    is_reported: false,
                };
                collector.failed_slots.insert(id, failed);
            }
            collector.slots.push(SlotTemplate {
                id,
                html: base.rebase_html(&content.html),
            });
            Some(id)
        })
    }

    /// Fails when a slot in the props failed, as a component that shows it does.
    // [spec:frosh:req:ssr.error-boundaries]
    fn prepare_props(props: &mut Value) -> Result<(), CapturedError> {
        let failed_slot = with_collector(|collector| {
            collector.extract_signal_values(props);
            collector.failed_slot_in(props)
        });
        failed_slot.flatten().map_or(Ok(()), Err)
    }

    // [spec:frosh:req:islands.js-island]
    pub fn render_js_island_boundary(
        module: &str,
        export: Option<String>,
        wrapper: Option<String>,
        key: Option<String>,
        mut props_json: Value,
        inner_html: String,
        has_ssr: bool,
    ) -> Element {
        prepare_props(&mut props_json)?;
        let outcome: Result<usize, String> = COLLECTOR.with(|cell| {
            let mut borrow = cell.borrow_mut();
            if let Some(collector) = borrow.as_mut() {
                let id = collector.next.js_islands;
                collector.next.js_islands += 1;
                collector.state.js_islands.push(JsIslandInstance {
                    id,
                    module: module.to_owned(),
                    export: export.clone(),
                    props: props_json,
                    key: key.clone(),
                });
                collector.rendered_js.push(RenderedJsIsland {
                    id,
                    module: module.to_owned(),
                    export,
                    wrapper,
                    key,
                    has_ssr,
                    html: inner_html,
                });
                Ok(id)
            } else {
                Err(inner_html)
            }
        });

        match outcome {
            Ok(id) => rsx! { Marker { name: "js-island:{id}" } },
            Err(inner_html) => rsx! {
                div {
                    "data-frosh-js-island": "{module}",
                    "data-frosh-js-id": "0",
                    style: "display:contents",
                    dangerous_inner_html: "{inner_html}",
                }
            },
        }
    }

    struct IslandDepthGuard;

    impl Drop for IslandDepthGuard {
        fn drop(&mut self) {
            let _ = COLLECTOR.try_with(|cell| {
                if let Some(collector) = cell.borrow_mut().as_mut() {
                    collector.depth = collector.depth.saturating_sub(1);
                }
            });
        }
    }

    /// Logs why and returns `None` when `props` do not serialize. The browser
    /// could not hydrate such an island, so it must be rendered without a
    /// boundary. Dioxus drops a component that panics, so a panic here would
    /// take the island's HTML with it.
    // [spec:frosh:req:islands.unserializable-props]
    pub fn serialize_island_props(name: &str, props: &impl Serialize) -> Option<Value> {
        serde_json::to_value(props)
            .inspect_err(|err| {
                tracing::error!(
                    target: "frosh::islands",
                    "the {name} island will not hydrate, because its props do not serialize: {err}"
                );
            })
            .ok()
    }

    // [spec:frosh:req:islands.ssr-boundary+1]
    pub fn render_island_boundary<P, M>(
        name: &str,
        wrapper: Option<&str>,
        key: Option<String>,
        mut props_json: Value,
        props: P,
        component: impl ComponentFunction<P, M>,
    ) -> Element
    where
        P: Clone + 'static,
        M: 'static,
    {
        COLLECTOR.with(|cell| {
            if let Some(collector) = cell.borrow_mut().as_mut() {
                collector.depth += 1;
            }
        });
        let depth_guard = IslandDepthGuard;

        let props = Rc::new(props);
        let (inner_html, error) = render_vdom(|| {
            let (component, props) = (component.clone(), Rc::clone(&props));
            let root = move || component.rebuild(props.as_ref().clone());
            VirtualDom::new_with_props(root, ())
        });
        drop(depth_guard);
        if let Some(error) = error {
            return Err(error.into());
        }
        prepare_props(&mut props_json)?;

        let outcome: Result<usize, String> = COLLECTOR.with(|cell| {
            let mut borrow = cell.borrow_mut();
            if let Some(collector) = borrow.as_mut() {
                let id = collector.next.islands;
                collector.next.islands += 1;
                collector.state.islands.push(IslandInstance {
                    id,
                    name: name.to_owned(),
                    props: props_json,
                    key: key.clone(),
                });
                collector.rendered.push(RenderedIsland {
                    id,
                    name: name.to_owned(),
                    wrapper: wrapper.map(ToOwned::to_owned),
                    key,
                    html: inner_html,
                });
                Ok(id)
            } else {
                Err(inner_html)
            }
        });

        match outcome {
            Ok(id) => rsx! { Marker { name: "island:{id}" } },
            Err(inner_html) => rsx! {
                div {
                    "data-frosh-island": "{name}",
                    "data-frosh-id": "0",
                    style: "display:contents",
                    dangerous_inner_html: "{inner_html}",
                }
            },
        }
    }

    /// Gives a marker's name the token of the render that is running. Outside
    /// of one there is none, and nothing will read the marker.
    pub(crate) fn sign_marker(name: &str) -> String {
        COLLECTOR.with(|cell| match cell.borrow().as_ref() {
            Some(collector) => collector.token.sign(name),
            None => name.to_owned(),
        })
    }

    impl IslandCollector {
        fn read_marker<'a>(&self, tag: &Tag<'a>) -> Option<&'a str> {
            let is_template = tag.is("template");
            let signed = is_template.then(|| tag.attr(MARKER_ATTR)).flatten()?;
            self.token.read(signed.value)
        }

        /// Moves past the `/head` that belongs to the `head` just read.
        fn find_head_end(&self, tokens: &mut Tokens<'_>) -> Option<Range<usize>> {
            let mut open_inside = 0;
            while let Some(token) = tokens.next() {
                let Token::Open(tag) = token else {
                    continue;
                };
                match self.read_marker(&tag) {
                    Some(name) if name.starts_with("head:") => open_inside += 1,
                    Some("/head") if open_inside == 0 => return tokens.take_if_childless(tag),
                    Some("/head") => open_inside -= 1,
                    _ => {}
                }
            }
            None
        }

        /// Puts what each marker stands for in its place, moves the elements of
        /// every `Head` to `head`, and disarms markup that only looks like
        /// frosh's. `None` when nothing changes.
        ///
        /// The result opens and closes its own templates only, so it can go into
        /// one of frosh's. In a page a browser ignores a stray `</template>`,
        /// and closes an open template at the end.
        // [spec:frosh:req:ssr.balanced-templates]
        // [spec:frosh:req:security.forged-markers]
        // [spec:frosh:req:ssr.html-scanning]
        fn finish_html(&self, html: &str, head: &mut Vec<HeadElement>) -> Option<String> {
            let mut edits = Edits::new(html);
            let mut tokens = Tokens::new(html);
            let mut open_templates = 0;
            while let Some(token) = tokens.next() {
                let tag = match token {
                    Token::Open(tag) => tag,
                    Token::Close(tag) if tag.is("template") => {
                        if open_templates == 0 {
                            edits.replace(tag.start..tag.end);
                        } else {
                            open_templates -= 1;
                        }
                        continue;
                    }
                    Token::Comment { text, span } => {
                        if is_own_comment(text) {
                            let text_start = span.start + "<!--".len();
                            edits.replace(text_start..text_start).push(' ');
                        }
                        continue;
                    }
                    _ => continue,
                };
                let Some(marker) = self.read_marker(&tag) else {
                    disarm_tag(&tag, &mut edits);
                    if tag.is("template") && !tag.is_empty {
                        open_templates += 1;
                    }
                    continue;
                };
                let Some(range) = tokens.take_if_childless(tag) else {
                    continue;
                };
                let mut ahead = tokens.clone();
                if let Some(origin) = marker.strip_prefix("head:")
                    && let Some(end) = self.find_head_end(&mut ahead)
                {
                    tokens = ahead;
                    let content = &html[range.end..end.start];
                    let finished = self.finish_html(content, head);
                    let content = finished.as_deref().unwrap_or(content);
                    let out = edits.replace(range.start..end.end);
                    let is_in_island = origin == "island";
                    if is_in_island {
                        // For the island to hydrate, and to tell which elements
                        // of the head came from it.
                        out.push_str("<template data-frosh-client-head=\"true\">");
                        out.push_str(content);
                        out.push_str("</template>");
                    }
                    let elements = split_head_elements(content).into_iter();
                    head.extend(elements.map(|element| HeadElement {
                        is_in_island,
                        ..element
                    }));
                    continue;
                }
                self.write_marked(edits.replace(range), marker, &tag, head);
            }
            for _ in 0..open_templates {
                edits
                    .replace(html.len()..html.len())
                    .push_str("</template>");
            }
            edits.finish()
        }

        fn write_marked(
            &self,
            out: &mut String,
            marker: &str,
            tag: &Tag<'_>,
            head: &mut Vec<HeadElement>,
        ) {
            use std::fmt::Write;
            let (kind, name) = marker.split_once(':').unwrap_or((marker, ""));
            let id = name.parse::<usize>().unwrap_or(usize::MAX);
            match kind {
                "island" => {
                    if let Ok(idx) = self.rendered.binary_search_by_key(&id, |i| i.id) {
                        let island = &self.rendered[idx];
                        let finished = self.finish_html(&island.html, head);
                        let html = finished.as_deref().unwrap_or(&island.html);
                        write_wrapper_html(out, island, html);
                    }
                }
                "js-island" => {
                    if let Ok(idx) = self.rendered_js.binary_search_by_key(&id, |i| i.id) {
                        let island = &self.rendered_js[idx];
                        let finished = self.finish_html(&island.html, head);
                        let html = finished.as_deref().unwrap_or(&island.html);
                        write_js_wrapper_html(out, island, html);
                    }
                }
                "slot" => {
                    let slot = self.slots.binary_search_by_key(&id, |slot| slot.id);
                    let html = slot.map_or("", |idx| self.slots[idx].html.as_str());
                    let _ = write!(
                        out,
                        "<div style=\"display:contents\" data-frosh-slot-target=\"{name}\">{html}</div>"
                    );
                }
                "partial" => {
                    let _ = write!(out, "<!--{OPEN_COMMENT}{name}-->");
                }
                "/partial" => {
                    let _ = write!(out, "<!--{CLOSE_COMMENT}-->");
                }
                "fallback" => out.push_str("<!--frosh-fallback-->"),
                "/fallback" => out.push_str("<!--/frosh-fallback-->"),
                "document" => {
                    out.push_str("<!DOCTYPE html><html");
                    for attr in tag.attrs().filter(|attr| attr.name != MARKER_ATTR) {
                        out.push(' ');
                        out.push_str(tag.source(attr));
                    }
                    out.push('>');
                }
                "/document" => out.push_str("</html>"),
                _ => {}
            }
        }
    }

    struct CollectorGuard {
        prev: Option<Option<IslandCollector>>,
    }

    impl CollectorGuard {
        fn enter(first_ids: IslandIds) -> Self {
            let collector = IslandCollector {
                next: first_ids,
                ..IslandCollector::default()
            };
            let prev = COLLECTOR.with(|cell| cell.borrow_mut().replace(collector));
            Self { prev: Some(prev) }
        }

        fn finish(mut self) -> IslandCollector {
            let prev = self.prev.take().unwrap_or(None);
            COLLECTOR
                .with(|cell| std::mem::replace(&mut *cell.borrow_mut(), prev))
                .unwrap_or_default()
        }
    }

    impl Drop for CollectorGuard {
        fn drop(&mut self) {
            if let Some(prev) = self.prev.take() {
                let _ = COLLECTOR.try_with(|cell| {
                    *cell.borrow_mut() = prev;
                });
            }
        }
    }

    // [spec:frosh:req:islands.ssr-boundary+1]
    pub fn collect_islands<F: FnOnce() -> String>(render_fn: F) -> CollectedRender {
        collect_islands_from(IslandIds::default(), render_fn)
    }

    // [spec:frosh:req:ssr.streaming-islands]
    pub fn collect_islands_from<F: FnOnce() -> String>(
        first_ids: IslandIds,
        render_fn: F,
    ) -> CollectedRender {
        let guard = CollectorGuard::enter(first_ids);
        let html = render_fn();
        let mut collector = guard.finish();
        let mut head = Vec::new();
        let finished = collector.finish_html(&html, &mut head);
        head.extend(collector.slot_heads);
        let mut failed_slots = collector.failed_slots.into_values();
        let error = collector.error.take();
        let error = error.or_else(|| Some(failed_slots.find(|slot| !slot.is_reported)?.error));
        CollectedRender {
            html: finished.unwrap_or(html),
            state: collector.state,
            slots: collector.slots,
            head,
            next_ids: collector.next,
            suspended: collector.suspended,
            error,
            taken_errors: collector.taken_errors,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use crate::island_html::{
    append_slot_templates, escape_json_for_script, format_state_script, inject_state_script,
};
#[cfg(not(target_arch = "wasm32"))]
pub use ssr_support::{
    CollectedRender, IslandIds, SlotTemplate, collect_islands, collect_islands_from,
    is_inside_island, next_signal_id, register_slot, render_element, render_island_boundary,
    render_js_island_boundary, serialize_island_props,
};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use ssr_support::{render_children, sign_marker, slot_error};

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::collections::BTreeMap;

    use dioxus::prelude::*;
    use serde::Serialize;
    use serde_json::{Value, json};

    use crate::js_island::{JsIsland, JsIslandProps};
    use crate::{Slot, SlotView};

    use super::{
        CollectedRender, FroshPageState, IslandIds, append_slot_templates, collect_islands,
        collect_islands_from, inject_state_script, is_inside_island, register_slot, render_element,
        render_island_boundary, render_js_island_boundary, serialize_island_props,
    };
    use crate::signal::IslandSignal;

    #[derive(Clone, PartialEq)]
    struct BoxProps {
        label: String,
    }

    fn inner_box(props: BoxProps) -> Element {
        let nested = is_inside_island();
        rsx! { span { "{props.label}:{nested}" } }
    }

    // [spec:frosh:req:islands.unserializable-props/test]
    #[test]
    fn unserializable_props_and_signals_give_no_props() -> Result<(), String> {
        struct Report {
            valid: Option<Value>,
            invalid: Option<Value>,
            invalid_signal: Option<Value>,
            signal_error: String,
        }

        fn produce() -> Report {
            let seats = BTreeMap::from([((1, 2), "Ada".to_owned())]);
            let shared = IslandSignal::named("seats", seats.clone());
            let signal_error = shared.serialize(serde_json::value::Serializer);
            Report {
                valid: serialize_island_props("Counter", &json!({ "initial": 3 })),
                invalid: serialize_island_props("SeatingChart", &seats),
                invalid_signal: serialize_island_props("SharedChart", &shared),
                signal_error: signal_error.map_or_else(|err| err.to_string(), |v| v.to_string()),
            }
        }

        fn assert_report(
            Report {
                valid,
                invalid,
                invalid_signal,
                signal_error,
            }: Report,
        ) -> Result<(), String> {
            if valid != Some(json!({ "initial": 3 })) {
                return Err(format!("expected the props, got {valid:?}"));
            }
            if let Some(props) = invalid.or(invalid_signal) {
                return Err(format!("expected no props, got {props}"));
            }
            if signal_error != "key must be a string" {
                return Err(format!("expected the value's error, got {signal_error}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.streaming-islands/test]
    #[test]
    fn later_render_passes_never_reuse_ids() -> Result<(), String> {
        struct Report {
            islands: Vec<usize>,
            js_islands: Vec<usize>,
            slots: Vec<usize>,
        }

        fn produce() -> Report {
            let mut islands = Vec::new();
            let mut js_islands = Vec::new();
            let mut slots = Vec::new();
            let mut next_ids = IslandIds::default();
            for _ in 0..2 {
                let pass = collect_islands_from(next_ids, || {
                    let slot = crate::Slot::from_element(rsx! {
                        crate::JsIsland { module: "Chart", props: json!({}) }
                    });
                    slots.push(slot.id());
                    let props = BoxProps {
                        label: "box".to_owned(),
                    };
                    let rust =
                        render_island_boundary("Box", None, None, json!({}), props, inner_box);
                    let js = render_js_island_boundary(
                        "Chart",
                        None,
                        None,
                        None,
                        json!({}),
                        String::new(),
                        false,
                    );
                    dioxus_ssr::render_element(rsx! { {rust} {js} })
                });
                islands.extend(pass.state.islands.iter().map(|island| island.id));
                js_islands.extend(pass.state.js_islands.iter().map(|island| island.id));
                next_ids = pass.next_ids;
            }
            Report {
                islands,
                js_islands,
                slots,
            }
        }

        fn assert_report(
            Report {
                islands,
                js_islands,
                slots,
            }: Report,
        ) -> Result<(), String> {
            if (&islands, &js_islands, &slots) != (&vec![0, 1], &vec![0, 1, 2, 3], &vec![0, 1]) {
                return Err(format!(
                    "ids repeat across passes: {islands:?} {js_islands:?} {slots:?}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.signal-sync+1/test]
    #[test]
    fn an_island_keeps_a_conflicting_initial_value() -> Result<(), String> {
        struct Report {
            signals: serde_json::Value,
            props: Vec<serde_json::Value>,
        }

        fn island(props: serde_json::Value) -> Element {
            render_js_island_boundary("Chart", None, None, None, props, String::new(), false)
        }

        fn produce() -> Report {
            let [first, second, third] =
                [1, 2, 1].map(|initial| json!(IslandSignal::named("count", initial)));
            let page = collect_islands(|| {
                dioxus_ssr::render_element(
                    rsx! { {island(first)} {island(second)} {island(third)} },
                )
            });
            let islands = page.state.js_islands.into_iter();
            Report {
                signals: json!(page.state.signals),
                props: islands.map(|island| island.props).collect(),
            }
        }

        fn assert_report(Report { signals, props }: Report) -> Result<(), String> {
            if signals != json!({ "count": 1 }) {
                return Err(format!("the first value belongs to the page: {signals}"));
            }
            let shared = json!({ "$frosh_signal": "count" });
            let own = json!({ "$frosh_signal": "count", "initial": 2 });
            if props != [shared.clone(), own, shared] {
                return Err(format!(
                    "only the second island has its own value: {props:?}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.suspended-components/test]
    #[test]
    fn suspended_renders_are_marked_outside_islands() -> Result<(), String> {
        #[component]
        fn SuspendedBox() -> Element {
            let _query = use_resource(std::future::pending::<()>).suspend()?;
            rsx! { p { "loaded" } }
        }

        struct Report {
            page: bool,
            early_slot: bool,
            js_island: bool,
            island: bool,
            settled: bool,
        }

        fn produce() -> Report {
            let slot = Slot::from_element(rsx! { SuspendedBox {} });
            let suspends =
                |element: fn() -> Element| collect_islands(|| render_element(element())).suspended;
            Report {
                page: suspends(|| rsx! { main { SuspendedBox {} } }),
                early_slot: collect_islands(|| render_element(rsx! { SlotView { slot } }))
                    .suspended,
                island: suspends(|| {
                    render_island_boundary("Box", None, None, json!({}), (), |_: ()| {
                        rsx! { SuspendedBox {} }
                    })
                }),
                js_island: suspends(|| {
                    JsIsland(JsIslandProps {
                        module: "Chart".to_owned(),
                        export: None,
                        props: json!({}),
                        wrapper: None,
                        island_key: None,
                        ssr_html: None,
                        children: rsx! { SuspendedBox {} },
                    })
                }),
                settled: !suspends(|| rsx! { SlotView { slot: Slot::placeholder(0) } }),
            }
        }

        fn assert_report(
            Report {
                page,
                early_slot,
                js_island,
                island,
                settled,
            }: Report,
        ) -> Result<(), String> {
            if !page || !early_slot || !js_island {
                return Err(format!(
                    "a suspended render went unmarked: page {page}, slot {early_slot}, \
                     JS island {js_island}"
                ));
            }
            if island || !settled {
                return Err(format!(
                    "a render was marked by mistake: island {island}, settled {settled}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.failed-components/test]
    #[test]
    fn failed_components_are_reported_wherever_they_are() -> Result<(), String> {
        #[component]
        fn Failing() -> Element {
            Err(std::io::Error::other("no stock"))?
        }

        struct Report {
            errors: Vec<(&'static str, Option<String>)>,
        }

        fn error_of(element: impl FnOnce() -> Element) -> Option<String> {
            let render = collect_islands(|| render_element(element()));
            render.error.map(|error| error.to_string())
        }

        fn produce() -> Report {
            let slot = Slot::from_element(rsx! { Failing {} });
            Report {
                errors: vec![
                    ("page", error_of(|| rsx! { main { Failing {} } })),
                    (
                        "element",
                        error_of(|| Err(std::io::Error::other("no stock"))?),
                    ),
                    ("slot", error_of(|| rsx! { SlotView { slot } })),
                    (
                        "island",
                        error_of(|| {
                            render_island_boundary("Box", None, None, json!({}), (), |_: ()| {
                                rsx! { Failing {} }
                            })
                        }),
                    ),
                    (
                        "JS island",
                        error_of(|| {
                            JsIsland(JsIslandProps {
                                module: "Chart".to_owned(),
                                export: None,
                                props: json!({}),
                                wrapper: None,
                                island_key: None,
                                ssr_html: None,
                                children: rsx! { Failing {} },
                            })
                        }),
                    ),
                    (
                        "panic",
                        error_of(|| {
                            render_island_boundary("Box", None, None, json!({}), (), |_: ()| {
                                panic!("the password is hunter2")
                            })
                        }),
                    ),
                    (
                        "sound",
                        error_of(|| rsx! { SlotView { slot: Slot::placeholder(0) } }),
                    ),
                ],
            }
        }

        fn assert_report(Report { errors }: Report) -> Result<(), String> {
            for (place, error) in errors {
                let is_right = match (place, error.as_deref()) {
                    ("sound", error) => error.is_none(),
                    ("panic", error) => error.is_some_and(|error| !error.contains("hunter2")),
                    (_, error) => error == Some("no stock"),
                };
                if !is_right {
                    return Err(format!("{place}: {error:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:security.forged-markers/test]
    #[test]
    fn only_islands_get_the_page_wide_numbers() -> Result<(), String> {
        #[component]
        fn Boxed(label: String) -> Element {
            render_island_boundary("Box", None, None, json!({}), BoxProps { label }, inner_box)
        }

        struct Report {
            html: String,
        }

        fn produce() -> Report {
            let collected = collect_islands(|| {
                let slot = Slot::from_element(rsx! {
                    Boxed { label: "nested" }
                    p { dangerous_inner_html: "<b data-frosh-id=0 title=x>x</b>" }
                });
                render_element(rsx! {
                    Boxed { label: "first" }
                    SlotView { slot }
                })
            });
            Report {
                html: collected.html,
            }
        }

        fn assert_report(Report { html }: Report) -> Result<(), String> {
            let island = |id: usize, label: &str| {
                format!(
                    "<frosh-island data-frosh-island=\"Box\" data-frosh-id=\"{id}\" \
                     style=\"display:contents\"><span>{label}:true</span></frosh-island>"
                )
            };
            // The slot is used, and so numbered, after the island before it.
            let expected = format!(
                "{}<div style=\"display:contents\" data-frosh-slot-target=\"0\">{}\
                 <p><b data-user-frosh-id=0 title=x>x</b></p></div>",
                island(0, "first"),
                island(1, "nested"),
            );
            if html != expected {
                return Err(format!("expected {expected}\n     got {html}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn collect_islands_injects_wrapper_and_signals_json() {
        let collected = collect_islands(|| {
            let el = render_island_boundary(
                "Box",
                None,
                Some("k1".to_owned()),
                json!({"label": "hi", "count": IslandSignal::named("count", 99)}),
                BoxProps {
                    label: "hi".to_owned(),
                },
                inner_box,
            );
            dioxus_ssr::Renderer::new().render_element(el)
        });
        assert!(!is_inside_island());
        assert!(collected.html.contains("data-frosh-island=\"Box\""));
        assert!(collected.html.contains("data-frosh-key=\"k1\""));
        assert!(collected.html.contains("hi:true"));
        let page = inject_state_script(
            format!("<html><body>{}</body></html>", collected.html),
            &collected.state,
        );
        assert!(page.contains("__FROSH_STATE__"));
        assert!(page.contains("\"count\":99"));
        assert_eq!(
            inject_state_script("<p>plain</p>".to_owned(), &FroshPageState::default()),
            "<p>plain</p>"
        );
    }

    #[test]
    fn island_tls_guards_restore_state_on_panic() -> Result<(), String> {
        struct Report {
            collector_after_panic: bool,
            inside_after_boundary_panic: bool,
            outer_collector_intact: bool,
        }

        fn panicking_island(_props: BoxProps) -> Element {
            panic!("boom inside island");
        }

        fn produce() -> Report {
            let _ = std::panic::catch_unwind(|| {
                let _ = collect_islands(|| panic!("boom in collect_islands"));
            });
            let empty_slot = CollectedRender::default();
            let collector_after_panic = register_slot(0, &empty_slot).is_some();

            let mut inside_after_boundary_panic = true;
            let mut outer_collector_intact = false;
            let _ = collect_islands(|| {
                let _ = std::panic::catch_unwind(|| {
                    let _ = render_island_boundary(
                        "Boom",
                        None,
                        None,
                        json!({}),
                        BoxProps {
                            label: "x".to_owned(),
                        },
                        panicking_island,
                    );
                });
                inside_after_boundary_panic = is_inside_island();
                outer_collector_intact = register_slot(0, &empty_slot).is_some();
                String::new()
            });

            Report {
                collector_after_panic,
                inside_after_boundary_panic,
                outer_collector_intact,
            }
        }

        fn assert_report(
            Report {
                collector_after_panic,
                inside_after_boundary_panic,
                outer_collector_intact,
            }: Report,
        ) -> Result<(), String> {
            if collector_after_panic {
                return Err("COLLECTOR leaked after collect_islands panic".to_owned());
            }
            if inside_after_boundary_panic {
                return Err("island depth leaked after render_island_boundary panic".to_owned());
            }
            if !outer_collector_intact {
                return Err("outer collector should remain active after inner panic".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn escape_json_blocks_script_comment_and_line_sep() -> Result<(), String> {
        struct Report {
            escaped: String,
            roundtrip: String,
        }

        fn produce() -> Report {
            let input = serde_json::to_string("</script><!--\u{2028}\u{2029}-->").unwrap();
            let escaped = super::escape_json_for_script(&input);
            let roundtrip: String = serde_json::from_str(&escaped).unwrap_or_default();
            Report { escaped, roundtrip }
        }

        fn assert_report(Report { escaped, roundtrip }: Report) -> Result<(), String> {
            if escaped.contains('<') || escaped.contains('>') {
                return Err(format!("angle brackets must be escaped, got {escaped}"));
            }
            if escaped.contains('\u{2028}') || escaped.contains('\u{2029}') {
                return Err("line/paragraph separators must be escaped".to_owned());
            }
            if roundtrip != "</script><!--\u{2028}\u{2029}-->" {
                return Err(format!("JSON roundtrip mismatch: {roundtrip:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.html-scanning/test]
    #[test]
    fn island_markup_lands_only_in_real_markup() -> Result<(), String> {
        struct Report {
            pages: Vec<(String, &'static str)>,
        }

        fn produce() -> Report {
            let collected = collect_islands(|| {
                let props = BoxProps {
                    label: "hi".to_owned(),
                };
                let island = render_island_boundary("Box", None, None, json!({}), props, inner_box);
                let island = dioxus_ssr::render_element(island);
                format!("<BODY><!-- {island} -->{island}</BODY><!-- </body> -->")
            });
            let page = inject_state_script(collected.html, &collected.state);
            let (comment, page) = page.split_once("-->").unwrap();
            let is_in_comment = comment.contains("<span>").to_string();
            let slot_page = collect_islands(|| {
                let _ = crate::Slot::from_element(rsx! { b { "s" } }).id();
                "<body></BODY><!-- </body> -->".to_owned()
            });
            let slot_html = append_slot_templates(slot_page.html, &slot_page.slots);
            Report {
                pages: vec![
                    (is_in_comment, "false"),
                    (
                        page.to_owned(),
                        concat!(
                            "<frosh-island data-frosh-island=\"Box\" data-frosh-id=\"0\" style=\"display:contents\">",
                            "<span>hi:true</span></frosh-island>",
                            "<script id=\"__FROSH_STATE__\" type=\"application/json\">",
                            "{\"islands\":[{\"id\":0,\"name\":\"Box\",\"props\":{}}]}</script>",
                            "</BODY><!-- </body> -->",
                        ),
                    ),
                    (
                        slot_html,
                        concat!(
                            "<body><template data-frosh-slot=\"0\"><b>s</b></template></BODY>",
                            "<!-- </body> -->",
                        ),
                    ),
                ],
            }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            for (found, expected) in pages {
                if found != expected {
                    return Err(format!("expected {expected}\n     got {found}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.balanced-templates/test]
    #[test]
    fn raw_html_cannot_end_a_slot_template() -> Result<(), String> {
        struct Report {
            pages: Vec<(String, &'static str)>,
        }

        fn produce() -> Report {
            let pages = [
                ("a</template>b", "<p>ab</p>"),
                (
                    "<template>a</template></TEMPLATE>b",
                    "<p><template>a</template>b</p>",
                ),
                ("<template>a", "<p><template>a</p></template>"),
                (
                    "<svg><template/></svg></template >",
                    "<p><svg><template/></svg></p>",
                ),
                (
                    "<!-- </template> --><i title='</template>'></i>",
                    "<p><!-- </template> --><i title='</template>'></i></p>",
                ),
            ]
            .map(|(raw, expected)| {
                let page = collect_islands(|| {
                    let slot = Slot::from_element(rsx! { p { dangerous_inner_html: raw } });
                    render_element(rsx! { SlotView { slot } })
                });
                (append_slot_templates(page.html, &page.slots), expected)
            });
            Report {
                pages: pages.to_vec(),
            }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            for (page, content) in pages {
                let expected = format!(
                    "<div style=\"display:contents\" data-frosh-slot-target=\"0\">{content}</div>\
                     <template data-frosh-slot=\"0\">{content}</template>"
                );
                if page != expected {
                    return Err(format!("expected {expected}\n     got {page}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
