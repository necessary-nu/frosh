//! Fills the slots of hydrated islands.
//!
//! The server renders an open slot inside its island, and that DOM stays where
//! it is. A slot that opens later, or again, is copied from the page's
//! `<template data-frosh-slot>`.

use std::cell::{Ref, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use dioxus::prelude::MountedData;
use frosh_core::island::FroshPageState;
use frosh_core::slot::{Slot, SlotHost};
use frosh_core::{SignalHold, with_live_values};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Document, Element, HtmlTemplateElement, Node, NodeList};

use crate::own_markup::{find_all, is_own, mark_node, mark_own};

// [spec:frosh:req:islands.slot-events]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
// Every Dioxus root numbers its elements from zero, and finds the handler for
// an event by the first number above the event's target. An event that comes
// from another island in a slot has to look as if it came from the slot, or it
// runs whichever handler of the outer island happens to have that number.
function slot_around_other_island(event, root) {
    let numbered = false;
    let slot = null;
    for (const node of event.composedPath()) {
        if (node === root) break;
        if (!(node instanceof Element)) continue;
        // A field of a form may hide the form's own method.
        const has = Element.prototype.hasAttribute.bind(node);
        if (window.__froshOwnNodes.has(node) && has("data-frosh-slot-target")) {
            if (numbered) slot = node;
        } else if (has("data-dioxus-id")) {
            numbered = true;
        }
    }
    return slot;
}

export function retarget_slot_events(root) {
    const wrappers = new WeakMap();
    const wrap = (handler) => {
        if (typeof handler !== "function") return handler;
        let wrapper = wrappers.get(handler);
        if (!wrapper) {
            wrapper = (event) => {
                if (root.__froshAbandoned) return;
                const slot = slot_around_other_island(event, root);
                if (!slot) return handler.call(root, event);
                Object.defineProperty(event, "target", { value: slot, configurable: true });
                try {
                    return handler.call(root, event);
                } finally {
                    delete event.target;
                }
            };
            wrappers.set(handler, wrapper);
        }
        return wrapper;
    };
    for (const method of ["addEventListener", "removeEventListener"]) {
        const native = root[method];
        root[method] = (type, handler, options) => native.call(root, type, wrap(handler), options);
    }
}

export function unmount_islands(root) {
    for (const el of root.querySelectorAll("[data-frosh-island], [data-frosh-js-island]")) {
        const cleanup = el.__froshCleanup;
        el.__froshCleanup = null;
        if (typeof cleanup !== "function") continue;
        try {
            cleanup();
        } catch (err) {
            console.error(err);
        }
    }
}

export function replace_nodes(target, content) {
    if (typeof window.__froshReplaceNodes === "function") {
        window.__froshReplaceNodes(target, [...target.childNodes], [...content.childNodes], null);
    } else {
        unmount_islands(target);
        target.replaceChildren(content);
    }
}

export function mark_links(content) {
    if (typeof window.__froshMarkLinks === "function") window.__froshMarkLinks(content);
}

export function hydrate_js_islands(root, state_json) {
    if (typeof window.__froshHydrateJsRoot === "function") {
        window.__froshHydrateJsRoot(root, state_json);
    }
}
"#)]
extern "C" {
    pub(crate) fn retarget_slot_events(root: &Element);
    fn unmount_islands(root: &Element);
    fn replace_nodes(target: &Element, content: &Node);
    fn mark_links(content: &Node);
    fn hydrate_js_islands(root: &Element, state_json: &str);
}

type SlotTemplates = HashMap<usize, HtmlTemplateElement>;

/// What one server response sent for the islands in it. An island holds on to
/// it, because a client navigation replaces the page's state and templates with
/// others that use the same ids.
pub(crate) struct IslandSource {
    state: RefCell<FroshPageState>,
    slots: RefCell<SlotTemplates>,
}

impl IslandSource {
    pub(crate) fn read(document: &Document, state: FroshPageState) -> Rc<Self> {
        Rc::new(Self {
            state: RefCell::new(state),
            slots: RefCell::new(templates_on(document)),
        })
    }

    pub(crate) fn state(&self) -> Ref<'_, FroshPageState> {
        self.state.borrow()
    }

    #[cfg(test)]
    pub(crate) fn slot_text(&self, id: usize) -> String {
        let slots = self.slots.borrow();
        let content = slots.get(&id).map(HtmlTemplateElement::content);
        content
            .and_then(|content| content.text_content())
            .unwrap_or_default()
    }

    /// Takes in a boundary of the same response that arrived later. A closed
    /// slot from before can hold the boundary's islands.
    // [spec:frosh:req:ssr.streaming-late-content]
    pub(crate) fn extend(&self, document: &Document, late: FroshPageState) {
        let mut state = self.state.borrow_mut();
        state.islands.extend(late.islands);
        state.js_islands.extend(late.js_islands);
        state.signals.extend(late.signals);
        let mut slots = self.slots.borrow_mut();
        for (id, template) in templates_on(document) {
            slots.entry(id).or_insert(template);
        }
    }
}

const SLOT_TEMPLATES: &str = "template[data-frosh-slot]";

// [spec:frosh:req:security.inserted-html]
fn templates_on(document: &Document) -> SlotTemplates {
    let templates = find_all(document, SLOT_TEMPLATES);
    find_templates(list(Ok(templates)).filter(is_own))
}

fn list(nodes: Result<NodeList, JsValue>) -> impl Iterator<Item = Node> {
    let nodes = nodes.ok();
    let count = nodes.as_ref().map_or(0, NodeList::length);
    (0..count).filter_map(move |index| nodes.as_ref()?.item(index))
}

/// The last template with an id counts, since a navigation adds its own at the
/// end of the page. One inside another came with a boundary in a closed slot.
fn find_templates(templates: impl Iterator<Item = Node>) -> SlotTemplates {
    let mut found = SlotTemplates::new();
    for node in templates {
        let template: HtmlTemplateElement = node.unchecked_into();
        if let Some(id) = template.get_attribute("data-frosh-slot")
            && let Ok(id) = id.parse()
        {
            found.insert(id, template);
        }
    }
    let outer: Vec<_> = found.values().cloned().collect();
    for template in outer {
        let inner = template.content().query_selector_all(SLOT_TEMPLATES);
        for (id, template) in find_templates(list(inner)) {
            found.entry(id).or_insert(template);
        }
    }
    found
}

/// The slots of one island. It holds the signals of the whole response, because
/// the islands in a closed slot, which are not on the page, may have any of them.
pub(crate) struct IslandSlots {
    source: RefCell<Rc<IslandSource>>,
    signals: RefCell<SignalHold>,
}

impl IslandSlots {
    pub(crate) fn new(source: &Rc<IslandSource>) -> Self {
        let signals = SignalHold::new(source.state().signals.keys());
        Self {
            source: RefCell::new(Rc::clone(source)),
            signals: RefCell::new(signals),
        }
    }

    /// Goes with the island's props to another response, and answers which one
    /// it had.
    pub(crate) fn move_to(&self, source: &Rc<IslandSource>) -> Rc<IslandSource> {
        let before = self.source.replace(Rc::clone(source));
        self.hold_signals();
        before
    }

    pub(crate) fn release_signals(&self) {
        self.signals.replace(SignalHold::default());
    }

    fn hold_signals(&self) {
        let signals = SignalHold::new(self.source.borrow().state().signals.keys());
        self.signals.replace(signals);
    }

    fn hydrate(&self, target: &Element, source: &Rc<IslandSource>) {
        hydrate_islands_in(target, source);
        // A boundary may have brought more signals since the last time.
        self.hold_signals();
    }
}

/// Hydrates what the client itself just put on the page.
// [spec:frosh:req:islands.slot-reviver+2]
// [spec:frosh:req:ssr.error-boundaries+1]
pub(crate) fn hydrate_islands_in(target: &Element, source: &Rc<IslandSource>) {
    crate::registry::mount_islands_in(target, source);
    if let Ok(Some(_)) = target.query_selector("[data-frosh-js-island]")
        && let Ok(state) = frosh_core::serde_json::to_string(&with_live_values(&source.state()))
    {
        hydrate_js_islands(target, &state);
    }
}

// [spec:frosh:req:partials.indicator-and-active-links+2]
fn slot_content(slot: &Slot) -> Option<(Rc<IslandSource>, Node)> {
    let source = slot.source()?.downcast::<IslandSource>().ok()?;
    let template = source.slots.borrow().get(&slot.id()).cloned()?;
    let content = template.content().clone_node_with_deep(true).ok()?;
    mark_own(&content);
    mark_links(&content);
    Some((source, content))
}

// [spec:frosh:req:islands.slot-reviver+2]
// [spec:frosh:req:partials.kept-island-props]
impl SlotHost for IslandSlots {
    fn fill(&self, slot: &Slot, target: &MountedData) {
        let Some(target) = target.downcast::<Element>() else {
            return;
        };
        mark_node(target);
        if target.has_child_nodes() {
            return;
        }
        let Some((source, content)) = slot_content(slot) else {
            return;
        };
        if target.append_child(&content).is_ok() {
            self.hydrate(target, &source);
        }
    }

    fn replace(&self, slot: &Slot, target: &MountedData) {
        let Some((source, content)) = slot_content(slot) else {
            self.clear(target);
            return;
        };
        if let Some(target) = target.downcast::<Element>() {
            replace_nodes(target, &content);
            self.hydrate(target, &source);
        }
    }

    fn clear(&self, target: &MountedData) {
        if let Some(target) = target.downcast::<Element>() {
            unmount_islands(target);
            target.set_inner_html("");
        }
    }
}

#[cfg(test)]
mod wasm_tests {
    use std::any::Any;
    use std::cell::RefCell;
    use std::rc::Rc;

    use dioxus::html::RenderedElementBacking;
    use dioxus::prelude::MountedData;
    use frosh_core::island::{FroshPageState, IslandInstance};
    use frosh_core::slot::{Slot, SlotHost, read_slots_of};
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_test::wasm_bindgen_test as test;
    use web_sys::{Document, DocumentFragment, Element, Event, EventInit};

    use super::{IslandSlots, IslandSource, retarget_slot_events};
    use crate::own_markup::set_server_html;

    struct Target(Element);

    impl RenderedElementBacking for Target {
        fn as_any(&self) -> &dyn Any {
            &self.0
        }
    }

    fn slot_of(source: &Rc<IslandSource>, id: usize) -> Slot {
        read_slots_of(Rc::clone(source) as Rc<dyn Any>, || Slot::placeholder(id))
    }

    fn page() -> (Document, Element) {
        let document = web_sys::window().unwrap().document().unwrap();
        let holder = document.create_element("div").unwrap();
        document.body().unwrap().append_child(&holder).unwrap();
        (document, holder)
    }

    // [spec:frosh:req:islands.slot-reviver+2/test]
    #[test]
    fn slots_fill_from_their_own_page() -> Result<(), String> {
        struct Report {
            filled: String,
            refilled: String,
            cleared: String,
        }

        fn produce() -> Report {
            let (document, holder) = page();
            set_server_html(
                &holder,
                "<img name=\"querySelectorAll\"><template data-frosh-slot=\"3\"><p>mine</p></template>",
            );
            let source = IslandSource::read(&document, FroshPageState::default());
            let slots = IslandSlots::new(&source);
            let slot = slot_of(&source, 3);
            set_server_html(
                &holder,
                "<template data-frosh-slot=\"3\"><p>other</p></template>",
            );

            let element = document.create_element("div").unwrap();
            let target = MountedData::new(Target(element.clone()));
            slots.fill(&slot, &target);
            let filled = element.inner_html();
            slots.clear(&target);
            let cleared = element.inner_html();
            slots.fill(&slot, &target);
            Report {
                filled,
                refilled: element.inner_html(),
                cleared,
            }
        }

        fn assert_report(
            Report {
                filled,
                refilled,
                cleared,
            }: Report,
        ) -> Result<(), String> {
            if filled != "<p>mine</p>" || refilled != filled {
                return Err(format!("slot 3 got {filled:?}, then {refilled:?}"));
            }
            if !cleared.is_empty() {
                return Err(format!("a cleared slot still holds {cleared:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:partials.kept-island-props/test]
    #[test]
    fn open_slots_move_to_the_next_response() -> Result<(), String> {
        struct Report {
            contents: Vec<String>,
        }

        fn produce() -> Report {
            let (document, holder) = page();
            let sources = ["<p>first</p>", "<p>second</p>", ""].map(|content| {
                set_server_html(
                    &holder,
                    &match content {
                        "" => String::new(),
                        _ => format!("<template data-frosh-slot=\"0\">{content}</template>"),
                    },
                );
                IslandSource::read(&document, FroshPageState::default())
            });
            let slots = IslandSlots::new(&sources[0]);
            let element = document.create_element("div").unwrap();
            let target = MountedData::new(Target(element.clone()));
            slots.fill(&slot_of(&sources[0], 0), &target);
            let contents = sources.iter().map(|source| {
                slots.move_to(source);
                slots.replace(&slot_of(source, 0), &target);
                element.inner_html()
            });
            let contents = contents.collect();
            holder.remove();
            Report { contents }
        }

        fn assert_report(Report { contents }: Report) -> Result<(), String> {
            if contents != ["<p>first</p>", "<p>second</p>", ""] {
                return Err(format!("the open slot showed {contents:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:partials.indicator-and-active-links+2/test]
    #[test]
    fn slot_links_are_marked_when_it_opens() -> Result<(), String> {
        struct Report {
            shown: Vec<String>,
        }

        /// Stands in for the runtime, which a navigation loads.
        fn set_marker(marker: &JsValue) {
            let window = web_sys::window().unwrap();
            web_sys::js_sys::Reflect::set(&window, &"__froshMarkLinks".into(), marker).unwrap();
        }

        fn produce() -> Report {
            let (document, holder) = page();
            let link = "<a href=\"/\"></a>";
            set_server_html(
                &holder,
                &format!(
                    "<template data-frosh-slot=\"0\">{link}<template data-frosh-slot=\"1\">{link}\
                 </template></template>"
                ),
            );
            let source = IslandSource::read(&document, FroshPageState::default());
            let slots = IslandSlots::new(&source);
            let element = document.create_element("div").unwrap();
            let target = MountedData::new(Target(element.clone()));
            let mut shown = Vec::new();
            let mut show_link = || {
                let link = element.query_selector("a").unwrap().unwrap();
                shown.push(link.outer_html());
            };

            slots.fill(&slot_of(&source, 0), &target);
            show_link();
            let mark = Closure::<dyn Fn(DocumentFragment)>::new(|content: DocumentFragment| {
                let link = content.query_selector("a").unwrap().unwrap();
                link.set_attribute("aria-current", "page").unwrap();
            });
            set_marker(mark.as_ref());
            slots.clear(&target);
            slots.fill(&slot_of(&source, 1), &target);
            show_link();
            slots.replace(&slot_of(&source, 0), &target);
            show_link();
            set_marker(&JsValue::UNDEFINED);
            holder.remove();
            Report { shown }
        }

        fn assert_report(Report { shown }: Report) -> Result<(), String> {
            let marked = "<a href=\"/\" aria-current=\"page\"></a>";
            if shown != ["<a href=\"/\"></a>", marked, marked] {
                return Err(format!("the slot showed {shown:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.signal-lifetime+2/test]
    #[test]
    fn slots_hold_signals_until_the_island_goes() -> Result<(), String> {
        struct Report {
            while_mounted: Option<i32>,
            after_unmount: Option<i32>,
        }

        fn produce() -> Report {
            let (document, holder) = page();
            set_server_html(&holder, "<template data-frosh-slot=\"0\"></template>");
            let id = frosh_core::IslandSignal::new(1).id().to_owned();
            let mut state = FroshPageState::default();
            state.signals.insert(id.clone(), 1.into());
            frosh_core::seed_signals_from_state(&state);

            let source = IslandSource::read(&document, state);
            let slots = IslandSlots::new(&source);
            let element = document.create_element("div").unwrap();
            slots.fill(&slot_of(&source, 0), &MountedData::new(Target(element)));
            frosh_core::replace_signals_from_state(&FroshPageState::default());
            let while_mounted = frosh_core::read_hub_signal(&id);
            slots.release_signals();
            frosh_core::replace_signals_from_state(&FroshPageState::default());
            holder.remove();
            Report {
                while_mounted,
                after_unmount: frosh_core::read_hub_signal(&id),
            }
        }

        fn assert_report(
            Report {
                while_mounted,
                after_unmount,
            }: Report,
        ) -> Result<(), String> {
            if while_mounted != Some(1) {
                return Err(format!("a closed slot lost its signal: {while_mounted:?}"));
            }
            if let Some(value) = after_unmount {
                return Err(format!("nothing has this signal: {value}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.streaming-late-content/test]
    #[test]
    fn closed_slots_take_late_content() -> Result<(), String> {
        struct Report {
            filled: Vec<String>,
            islands: usize,
        }

        fn produce() -> Report {
            let (document, holder) = page();
            set_server_html(
                &holder,
                "<template data-frosh-slot=\"0\"><i></i></template>",
            );
            let source = IslandSource::read(&document, FroshPageState::default());
            let late = "<p>late</p><template data-frosh-slot=\"1\"><b>nested</b></template>";
            let closed = holder.first_element_child().unwrap();
            set_server_html(&closed, late);
            let mut state = FroshPageState::default();
            state.islands.push(IslandInstance {
                id: 0,
                name: "Late".to_owned(),
                props: frosh_core::serde_json::Value::Null,
                key: None,
            });
            source.extend(&document, state);

            let slots = IslandSlots::new(&source);
            let filled = [0, 1].map(|id| {
                let element = document.create_element("div").unwrap();
                slots.fill(
                    &slot_of(&source, id),
                    &MountedData::new(Target(element.clone())),
                );
                element.inner_html()
            });
            holder.remove();
            Report {
                filled: filled.to_vec(),
                islands: source.state().islands.len(),
            }
        }

        fn assert_report(Report { filled, islands }: Report) -> Result<(), String> {
            if !filled[0].starts_with("<p>late</p>") || filled[1] != "<b>nested</b>" {
                return Err(format!("a closed slot missed its late content: {filled:?}"));
            }
            if islands != 1 {
                return Err(format!(
                    "the page knows {islands} islands, not the late one"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.slot-events/test]
    #[test]
    fn events_from_a_nested_island_target_its_slot() -> Result<(), String> {
        struct Report {
            targets: Vec<String>,
        }

        fn produce() -> Report {
            let (_, root) = page();
            set_server_html(
                &root,
                "<b id=\"own\"></b><div id=\"slot\" data-frosh-slot-target=\"0\">\
                 <p id=\"text\"></p><form data-dioxus-id=\"0\"><input name=\"hasAttribute\">\
                 <input name=\"nodeType\"><i id=\"nested\"></i></form></div>",
            );
            retarget_slot_events(&root);
            let targets = Rc::new(RefCell::new(Vec::new()));
            let seen = Rc::clone(&targets);
            let listener = Closure::<dyn Fn(Event)>::new(move |event: Event| {
                let target = event.target().unwrap().unchecked_into::<Element>();
                seen.borrow_mut().push(target.id());
            });
            root.add_event_listener_with_callback("click", listener.as_ref().unchecked_ref())
                .unwrap();
            let bubbling = EventInit::new();
            bubbling.set_bubbles(true);
            for id in ["#own", "#text", "#nested"] {
                let event = Event::new_with_event_init_dict("click", &bubbling).unwrap();
                let origin = root.query_selector(id).unwrap().unwrap();
                origin.dispatch_event(&event).unwrap();
            }
            Report {
                targets: targets.take(),
            }
        }

        fn assert_report(Report { targets }: Report) -> Result<(), String> {
            if targets != ["own", "text", "slot"] {
                return Err(format!("the outer island saw events from {targets:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
