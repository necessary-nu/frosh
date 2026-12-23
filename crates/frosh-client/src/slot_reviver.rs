//! Fills the slots of hydrated islands.
//!
//! The server renders an open slot inside its island, and that DOM stays where
//! it is. A slot that opens later, or again, is copied from the page's
//! `<template data-frosh-slot>`.

use std::collections::HashMap;
use std::rc::Rc;

use dioxus::prelude::MountedData;
use frosh_core::island::FroshPageState;
use frosh_core::slot::SlotHost;
use wasm_bindgen::JsCast;
use web_sys::{Document, Element, HtmlTemplateElement};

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
        if (node.nodeType !== 1) continue;
        if (node.hasAttribute("data-frosh-slot-target")) {
            if (numbered) slot = node;
        } else if (node.hasAttribute("data-dioxus-id")) {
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

export function hydrate_js_islands(root, state_json) {
    if (typeof window.__froshHydrateJsRoot === "function") {
        window.__froshHydrateJsRoot(root, state_json);
    }
}
"#)]
extern "C" {
    pub(crate) fn retarget_slot_events(root: &Element);
    fn unmount_islands(root: &Element);
    fn hydrate_js_islands(root: &Element, state_json: &str);
}

/// What one server response sent for the islands in it. An island holds on to
/// it, because a client navigation replaces the page's state and templates with
/// others that use the same ids.
pub(crate) struct IslandSource {
    pub(crate) state: FroshPageState,
    slots: HashMap<usize, HtmlTemplateElement>,
}

impl IslandSource {
    pub(crate) fn read(document: &Document, state: FroshPageState) -> Rc<Self> {
        let mut slots = HashMap::new();
        if let Ok(templates) = document.query_selector_all("template[data-frosh-slot]") {
            for idx in 0..templates.length() {
                if let Some(node) = templates.item(idx)
                    && let Ok(template) = node.dyn_into::<HtmlTemplateElement>()
                    && let Some(id) = template.get_attribute("data-frosh-slot")
                    && let Ok(id) = id.parse()
                {
                    slots.insert(id, template);
                }
            }
        }
        Rc::new(Self { state, slots })
    }
}

pub(crate) struct IslandSlots(pub(crate) Rc<IslandSource>);

// [spec:frosh:req:islands.slot-reviver+1]
impl SlotHost for IslandSlots {
    fn fill(&self, slot_id: usize, target: &MountedData) {
        let Some(target) = target.downcast::<Element>() else {
            return;
        };
        if target.has_child_nodes() {
            return;
        }
        let Some(template) = self.0.slots.get(&slot_id) else {
            return;
        };
        let Ok(content) = template.content().clone_node_with_deep(true) else {
            return;
        };
        if target.append_child(&content).is_err() {
            return;
        }
        crate::registry::hydrate_slot(target, &self.0);
        if let Ok(Some(_)) = target.query_selector("[data-frosh-js-island]")
            && let Ok(state) = frosh_core::serde_json::to_string(&self.0.state)
        {
            hydrate_js_islands(target, &state);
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
    use frosh_core::island::FroshPageState;
    use frosh_core::slot::SlotHost;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;
    use web_sys::{Document, Element, Event, EventInit};

    use super::{IslandSlots, IslandSource, retarget_slot_events};

    struct Target(Element);

    impl RenderedElementBacking for Target {
        fn as_any(&self) -> &dyn Any {
            &self.0
        }
    }

    fn page() -> (Document, Element) {
        let document = web_sys::window().unwrap().document().unwrap();
        let holder = document.create_element("div").unwrap();
        document.body().unwrap().append_child(&holder).unwrap();
        (document, holder)
    }

    // [spec:frosh:req:islands.slot-reviver+1/test]
    #[test]
    fn slots_fill_from_their_own_page() -> Result<(), String> {
        struct Report {
            filled: String,
            refilled: String,
            cleared: String,
        }

        fn produce() -> Report {
            let (document, holder) = page();
            holder.set_inner_html("<template data-frosh-slot=\"3\"><p>mine</p></template>");
            let slots = IslandSlots(IslandSource::read(&document, FroshPageState::default()));
            holder.set_inner_html("<template data-frosh-slot=\"3\"><p>other</p></template>");

            let element = document.create_element("div").unwrap();
            let target = MountedData::new(Target(element.clone()));
            slots.fill(3, &target);
            let filled = element.inner_html();
            slots.clear(&target);
            let cleared = element.inner_html();
            slots.fill(3, &target);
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

    // [spec:frosh:req:islands.slot-events/test]
    #[test]
    fn events_from_a_nested_island_target_its_slot() -> Result<(), String> {
        struct Report {
            targets: Vec<String>,
        }

        fn produce() -> Report {
            let (_, root) = page();
            root.set_inner_html(
                "<b id=\"own\"></b><div id=\"slot\" data-frosh-slot-target=\"0\">\
                 <p id=\"text\"></p><div data-dioxus-id=\"0\"><i id=\"nested\" data-dioxus-id=\"1\">\
                 </i></div></div>",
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
