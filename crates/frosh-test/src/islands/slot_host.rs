use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use dioxus::prelude::MountedData;
use frosh_core::slot::{Slot, SlotHost};
use frosh_core::{ClientState, SignalHold};

use crate::browser::partials::{collect_keyed_islands, reuse_kept_islands};
use crate::dom::events::HeadlessMountedData;
use crate::dom::{NodeId, TestDocument};

/// Slot templates and island state delivered by one server response.
pub(crate) struct ResponseSource {
    pub(crate) id: u64,
    pub(crate) state: RefCell<ClientState>,
    pub(crate) slots: RefCell<HashMap<usize, NodeId>>,
}

impl ResponseSource {
    pub(crate) fn new(id: u64, state: ClientState, slots: HashMap<usize, NodeId>) -> Self {
        Self {
            id,
            state: RefCell::new(state),
            slots: RefCell::new(slots),
        }
    }

    pub(crate) fn extend(&self, extra_state: ClientState, extra_slots: HashMap<usize, NodeId>) {
        let mut state = self.state.borrow_mut();
        state.islands.extend(extra_state.islands);
        state.js_islands.extend(extra_state.js_islands);
        for (k, v) in extra_state.signals {
            state.signals.entry(k).or_insert(v);
        }
        self.slots.borrow_mut().extend(extra_slots);
    }
    pub(crate) fn collect_templates(doc: &TestDocument, root: NodeId) -> HashMap<usize, NodeId> {
        let mut found = HashMap::new();
        let Ok(templates) = doc.query_all_from(root, "template[data-frosh-slot]") else {
            return found;
        };
        for tpl in templates {
            if !doc.is_own(tpl) {
                continue;
            }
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
                    if !doc.is_own(inner) {
                        continue;
                    }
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
    Mount {
        target: NodeId,
        source_id: u64,
    },
    Unmount {
        target: NodeId,
    },
    Clear {
        target: NodeId,
    },
    UnmountUnkept {
        nodes: Vec<NodeId>,
        kept: Vec<NodeId>,
    },
}

/// Live `<SlotView>` content taken from a broken island before restarting it,
/// so nested hydrated islands inside slots keep their state across restarts.
pub(crate) struct FormerSlots {
    backup_children: Vec<NodeId>,
    slots: RefCell<Vec<FormerOpenSlot>>,
}

struct FormerOpenSlot {
    id: String,
    target: NodeId,
    children: Vec<NodeId>,
    moved_to: Option<NodeId>,
}

impl FormerSlots {
    pub(crate) fn take_from(doc: &TestDocument, island_el: NodeId) -> Self {
        let mut slots = Vec::new();
        if let Ok(targets) = doc.query_all_from(island_el, "[data-frosh-slot-target]") {
            for target in targets {
                // Only capture slot targets owned directly by this island (not inside nested islands).
                let nearest_island = doc
                    .ancestors(target)
                    .into_iter()
                    .skip(1)
                    .find(|&anc| doc.attr(anc, "data-frosh-island").is_some());
                if nearest_island != Some(island_el) {
                    continue;
                }
                let Some(id) = doc.attr(target, "data-frosh-slot-target") else {
                    continue;
                };
                let children = doc.children(target);
                for &child in &children {
                    doc.remove(child);
                }
                slots.push(FormerOpenSlot {
                    id,
                    target,
                    children,
                    moved_to: None,
                });
            }
        }
        let backup_children = doc.children(island_el);
        for &child in &backup_children {
            doc.remove(child);
        }
        Self {
            backup_children,
            slots: RefCell::new(slots),
        }
    }

    pub(crate) fn fill(&self, doc: &TestDocument, slot_id: usize, target: NodeId) -> bool {
        let id_str = slot_id.to_string();
        let mut slots = self.slots.borrow_mut();
        let Some(entry) = slots
            .iter_mut()
            .find(|s| s.id == id_str && s.moved_to.is_none())
        else {
            return false;
        };
        for &child in &entry.children {
            doc.append_child(target, child);
        }
        entry.moved_to = Some(target);
        true
    }

    pub(crate) fn put_back(&self, doc: &TestDocument, island_el: NodeId) {
        doc.clear_children(island_el);
        for entry in self.slots.borrow_mut().iter_mut() {
            if let Some(moved) = entry.moved_to.take() {
                let kids = doc.children(moved);
                for child in kids {
                    doc.remove(child);
                    doc.append_child(entry.target, child);
                }
            } else {
                for &child in &entry.children {
                    doc.append_child(entry.target, child);
                }
            }
        }
        for &child in &self.backup_children {
            doc.append_child(island_el, child);
        }
    }

    pub(crate) fn take_unused_nodes(&self) -> Vec<NodeId> {
        let mut unused = Vec::new();
        for entry in self.slots.borrow().iter() {
            if entry.moved_to.is_none() {
                unused.extend(entry.children.iter().copied());
            }
        }
        unused
    }
}

/// `SlotHost` implementation for one mounted island in a [`TestDocument`].
pub(crate) struct HeadlessSlotHost {
    doc: TestDocument,
    default_source_id: RefCell<u64>,
    sources: Rc<RefCell<HashMap<u64, Rc<ResponseSource>>>>,
    actions: Rc<RefCell<Vec<SlotAction>>>,
    _signal_hold: RefCell<SignalHold>,
    former: RefCell<Option<Rc<FormerSlots>>>,
}

impl HeadlessSlotHost {
    pub(crate) fn new(
        doc: TestDocument,
        source: &Rc<ResponseSource>,
        sources: Rc<RefCell<HashMap<u64, Rc<ResponseSource>>>>,
        actions: Rc<RefCell<Vec<SlotAction>>>,
        former: Option<Rc<FormerSlots>>,
    ) -> Self {
        let hold = {
            let state = source.state.borrow();
            SignalHold::new(state.signals.keys())
        };
        Self {
            doc,
            default_source_id: RefCell::new(source.id),
            sources,
            actions,
            _signal_hold: RefCell::new(hold),
            former: RefCell::new(former),
        }
    }

    pub(crate) fn take_former(&self) -> Option<Rc<FormerSlots>> {
        self.former.borrow_mut().take()
    }

    pub(crate) fn update_source(&self, source: &Rc<ResponseSource>) {
        *self.default_source_id.borrow_mut() = source.id;
        let hold = {
            let state = source.state.borrow();
            SignalHold::new(state.signals.keys())
        };
        *self._signal_hold.borrow_mut() = hold;
    }

    fn resolve_template(&self, slot: &Slot) -> Option<(u64, NodeId)> {
        let source_id = slot
            .source_id()
            .filter(|&id| id != 0)
            .unwrap_or_else(|| *self.default_source_id.borrow());
        let template_node = {
            let sources = self.sources.borrow();
            sources
                .get(&source_id)
                .and_then(|src| src.slots.borrow().get(&slot.id()).copied())
        }?;
        let contents = self.doc.template_contents(template_node)?;
        Some((source_id, contents))
    }

    fn populate(&self, slot: &Slot, target: NodeId) {
        if let Some(former) = self.former.borrow().as_ref()
            && former.fill(&self.doc, slot.id(), target)
        {
            return;
        }
        let Some((source_id, contents)) = self.resolve_template(slot) else {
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
        let existing = self.doc.children(target_node);
        let Some((source_id, contents)) = self.resolve_template(slot) else {
            self.actions.borrow_mut().push(SlotAction::Unmount {
                target: target_node,
            });
            self.doc.clear_children(target_node);
            return;
        };

        let incoming: Vec<NodeId> = self
            .doc
            .children(contents)
            .into_iter()
            .map(|c| self.doc.clone_subtree(c))
            .collect();

        let mut kept_by_key = HashMap::new();
        for &node in &existing {
            collect_keyed_islands(&self.doc, node, &mut kept_by_key);
        }
        let mut used_kept = Vec::new();
        let mut final_nodes = Vec::with_capacity(incoming.len());
        for node in incoming {
            final_nodes.push(reuse_kept_islands(
                &self.doc,
                node,
                &mut kept_by_key,
                &mut used_kept,
            ));
        }

        for &node in &existing {
            if !used_kept.contains(&node) {
                self.doc.remove(node);
            }
        }
        for node in final_nodes {
            self.doc.append_child(target_node, node);
        }

        self.actions.borrow_mut().push(SlotAction::UnmountUnkept {
            nodes: existing,
            kept: used_kept,
        });
        self.actions.borrow_mut().push(SlotAction::Mount {
            target: target_node,
            source_id,
        });
    }

    fn clear(&self, target: &MountedData) {
        let Some(backed) = target.downcast::<HeadlessMountedData>() else {
            return;
        };
        let target_node = backed.node_id;
        self.actions.borrow_mut().push(SlotAction::Clear {
            target: target_node,
        });
    }
}
