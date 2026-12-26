use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use dioxus::prelude::MountedData;
use frosh_core::slot::{Slot, SlotHost};
use frosh_core::{ClientState, SignalHold};

use crate::dom::events::HeadlessMountedData;
use crate::dom::{NodeId, TestDocument};

/// Slot templates and island state delivered by one server response.
pub(crate) struct ResponseSource {
    pub(crate) id: u64,
    pub(crate) state: ClientState,
    pub(crate) slots: HashMap<usize, NodeId>,
}

impl ResponseSource {
    pub(crate) fn collect_templates(doc: &TestDocument, root: NodeId) -> HashMap<usize, NodeId> {
        let mut found = HashMap::new();
        let Ok(templates) = doc.query_all_from(root, "template[data-frosh-slot]") else {
            return found;
        };
        for tpl in templates {
            if let Some(id_str) = doc.attr(tpl, "data-frosh-slot")
                && let Ok(slot_id) = id_str.parse::<usize>()
            {
                found.insert(slot_id, tpl);
            }
        }
        // Also discover nested `<template data-frosh-slot>` inside template contents.
        let mut queue: Vec<NodeId> = found.values().copied().collect();
        while let Some(tpl) = queue.pop() {
            let Some(contents) = doc.template_contents(tpl) else {
                continue;
            };
            if let Ok(nested) = doc.query_all_from(contents, "template[data-frosh-slot]") {
                for inner in nested {
                    if let Some(id_str) = doc.attr(inner, "data-frosh-slot")
                        && let Ok(slot_id) = id_str.parse::<usize>()
                        && let std::collections::hash_map::Entry::Vacant(entry) =
                            found.entry(slot_id)
                    {
                        entry.insert(inner);
                        queue.push(inner);
                    }
                }
            }
        }
        found
    }
}

pub(crate) enum SlotAction {
    Mount { target: NodeId, source_id: u64 },
    Unmount { target: NodeId },
}

/// `SlotHost` implementation for one mounted island in a [`TestDocument`].
pub(crate) struct HeadlessSlotHost {
    doc: TestDocument,
    default_source_id: RefCell<u64>,
    sources: Rc<RefCell<HashMap<u64, Rc<ResponseSource>>>>,
    actions: Rc<RefCell<Vec<SlotAction>>>,
    _signal_hold: RefCell<SignalHold>,
}

impl HeadlessSlotHost {
    pub(crate) fn new(
        doc: TestDocument,
        source: &Rc<ResponseSource>,
        sources: Rc<RefCell<HashMap<u64, Rc<ResponseSource>>>>,
        actions: Rc<RefCell<Vec<SlotAction>>>,
    ) -> Self {
        let hold = SignalHold::new(source.state.signals.keys());
        Self {
            doc,
            default_source_id: RefCell::new(source.id),
            sources,
            actions,
            _signal_hold: RefCell::new(hold),
        }
    }

    pub(crate) fn update_source(&self, source: &Rc<ResponseSource>) {
        *self.default_source_id.borrow_mut() = source.id;
        *self._signal_hold.borrow_mut() = SignalHold::new(source.state.signals.keys());
    }

    fn populate(&self, slot: &Slot, target: NodeId) {
        let source_id = slot
            .source_id()
            .filter(|&id| id != 0)
            .unwrap_or_else(|| *self.default_source_id.borrow());
        let template_node = {
            let sources = self.sources.borrow();
            sources
                .get(&source_id)
                .and_then(|src| src.slots.get(&slot.id()).copied())
        };
        let Some(template_node) = template_node else {
            return;
        };
        let Some(contents) = self.doc.template_contents(template_node) else {
            return;
        };
        let children = self.doc.children(contents);
        for child in children {
            let cloned = self.doc.clone_subtree(child);
            self.doc.append_child(target, cloned);
        }
        self.actions
            .borrow_mut()
            .push(SlotAction::Mount { target, source_id });
    }
}

impl SlotHost for HeadlessSlotHost {
    fn fill(&self, slot: &Slot, target: &MountedData) {
        let Some(backed) = target.downcast::<HeadlessMountedData>() else {
            return;
        };
        let target_node = backed.node_id;
        self.doc.clear_children(target_node);
        self.populate(slot, target_node);
    }

    fn replace(&self, slot: &Slot, target: &MountedData) {
        let Some(backed) = target.downcast::<HeadlessMountedData>() else {
            return;
        };
        let target_node = backed.node_id;
        self.actions.borrow_mut().push(SlotAction::Unmount {
            target: target_node,
        });
        self.doc.clear_children(target_node);
        self.populate(slot, target_node);
    }

    fn clear(&self, target: &MountedData) {
        let Some(backed) = target.downcast::<HeadlessMountedData>() else {
            return;
        };
        let target_node = backed.node_id;
        self.actions.borrow_mut().push(SlotAction::Unmount {
            target: target_node,
        });
        self.doc.clear_children(target_node);
    }
}
