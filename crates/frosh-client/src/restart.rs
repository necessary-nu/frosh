//! Keeps what a broken island showed while a new one starts in its place.

use std::cell::RefCell;

use wasm_bindgen::JsCast;
use web_sys::{DocumentFragment, Element, Node};

use crate::own_markup::{find_all, is_own};
use crate::slot_reviver::unmount_islands;

#[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
// From the prototype, because the wrapper of an island can be a form, and its
// fields hide what it has from the DOM.
const read = (node, name) => Reflect.get(Object.getPrototypeOf(node), name, node);

export function take_content(node) {
    const content = new DocumentFragment();
    content.append(...read(node, "childNodes"));
    return content;
}

export function put_content(node, content) {
    read(node, "replaceChildren").call(node, content);
}
"#)]
extern "C" {
    fn take_content(node: &Node) -> DocumentFragment;
    fn put_content(node: &Element, content: &DocumentFragment);
}

/// The content of a slot that was open, with the islands in it still at work.
struct OpenSlot {
    id: String,
    target: Element,
    content: DocumentFragment,
    moved_to: RefCell<Option<Element>>,
}

/// What an island showed before it started again.
pub(crate) struct Former {
    content: DocumentFragment,
    slots: Vec<OpenSlot>,
}

// [spec:frosh:req:islands.restart]
impl Former {
    /// Empties `island` for the new one.
    pub(crate) fn take_from(island: &Element) -> Self {
        let targets = find_all(island, "[data-frosh-slot-target]");
        let mut slots = Vec::new();
        for index in 0..targets.length() {
            let Some(target) = targets.item(index).filter(is_own) else {
                continue;
            };
            let target: Element = target.unchecked_into();
            // One in the content of another slot has left the island with it.
            let owner = target.closest("[data-frosh-island]").ok().flatten();
            if owner.as_ref() == Some(island)
                && let Some(id) = target.get_attribute("data-frosh-slot-target")
            {
                slots.push(OpenSlot {
                    id,
                    content: take_content(&target),
                    target,
                    moved_to: RefCell::default(),
                });
            }
        }
        Self {
            content: take_content(island),
            slots,
        }
    }

    /// Moves the slot's content to `target`, if the former island had it open.
    pub(crate) fn fill(&self, id: usize, target: &Element) -> bool {
        let id = id.to_string();
        let mut open = self.slots.iter();
        let slot = open.find(|slot| slot.id == id && slot.moved_to.borrow().is_none());
        if let Some(slot) = slot {
            put_content(target, &slot.content);
            slot.moved_to.replace(Some(target.clone()));
        }
        slot.is_some()
    }

    /// The new island did not start.
    pub(crate) fn put_back(&self, island: &Element) {
        for slot in &self.slots {
            let content = match &*slot.moved_to.borrow() {
                Some(target) => &take_content(target),
                None => &slot.content,
            };
            put_content(&slot.target, content);
        }
        put_content(island, &self.content);
    }

    /// The new island has started, and has left some slots closed.
    pub(crate) fn unmount_closed_slots(&self) {
        for slot in &self.slots {
            if slot.moved_to.borrow().is_none() {
                put_content(&slot.target, &slot.content);
                unmount_islands(&slot.target);
            }
        }
    }
}
