use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use dioxus::prelude::MountedData;
use frosh_core::head::{HeadHost, compute_head_dedup_key};

use crate::dom::events::HeadlessMountedData;
use crate::dom::{NodeId, NodeKind, TestDocument};

/// Tracks elements placed into `document.head` by mounted islands and what they
/// replaced, so updates and unmounts deduplicate and restore accurately.
#[derive(Default)]
pub(crate) struct HeadTracker {
    /// Active mirrors attached by `<Head>` components across all islands.
    attachments: Vec<Weak<AttachedHead>>,
    /// Per head-child record: how many island mirrors currently own it, and
    /// which replaced node (if any) sits underneath it.
    records: HashMap<NodeId, HeadRecord>,
}

struct HeadRecord {
    users: usize,
    /// `Some(id)` if a previous head node was replaced; `Some(self_id)` if
    /// the node originally belonged to the page itself.
    below: Option<NodeId>,
}

pub(crate) struct AttachedHead {
    doc: TestDocument,
    tracker: Rc<RefCell<HeadTracker>>,
    container: NodeId,
    /// Head nodes currently placed/held by this `<Head>` attachment.
    owned: RefCell<Vec<NodeId>>,
}

struct HeadGuard {
    attached: Rc<AttachedHead>,
}

impl Drop for HeadGuard {
    fn drop(&mut self) {
        self.attached.release();
    }
}

/// `HeadHost` implementation for one mounted island in a [`TestDocument`].
pub(crate) struct HeadlessHeadHost {
    doc: TestDocument,
    tracker: Rc<RefCell<HeadTracker>>,
    island_attachments: RefCell<Vec<Weak<AttachedHead>>>,
}

impl HeadlessHeadHost {
    pub(crate) fn new(doc: TestDocument, tracker: Rc<RefCell<HeadTracker>>) -> Self {
        Self {
            doc,
            tracker,
            island_attachments: RefCell::new(Vec::new()),
        }
    }

    pub(crate) fn release_all(&self) {
        let attachments = self.island_attachments.take();
        for weak in attachments {
            if let Some(attached) = weak.upgrade() {
                attached.release();
            }
        }
    }
}

impl HeadHost for HeadlessHeadHost {
    fn attach(&self, container: &MountedData) -> Option<Box<dyn Any>> {
        let backed = container.downcast::<HeadlessMountedData>()?;
        let container_node = backed.node_id;
        // Take the container out of the island DOM so `<script>`/`<style>` live
        // only in `<head>` once mirrored.
        self.doc.remove(container_node);
        let attached = Rc::new(AttachedHead {
            doc: self.doc.clone(),
            tracker: Rc::clone(&self.tracker),
            container: container_node,
            owned: RefCell::new(Vec::new()),
        });
        self.tracker
            .borrow_mut()
            .attachments
            .push(Rc::downgrade(&attached));
        self.island_attachments
            .borrow_mut()
            .push(Rc::downgrade(&attached));
        Some(Box::new(HeadGuard { attached }))
    }
}

impl HeadTracker {
    /// Cleans `<!--frosh-island-head-->` SSR markers and records those head
    /// elements as coming from an island (so a hydrated island can claim or
    /// replace them cleanly).
    pub(crate) fn adopt_ssr_markers(&mut self, doc: &TestDocument) {
        let Some(head) = doc.head() else {
            return;
        };
        let children = doc.children(head);
        let mut idx = 0;
        while idx < children.len() {
            let node = children[idx];
            let is_marker = matches!(
                &doc.inner.borrow().nodes[node.0].kind,
                NodeKind::Comment(text) if text == "frosh-island-head"
            );
            if is_marker {
                doc.remove(node);
                if let Some(&next) = children.get(idx + 1)
                    && doc.tag_name(next).is_some()
                {
                    self.records.entry(next).or_insert(HeadRecord {
                        users: 0,
                        below: None,
                    });
                }
            }
            idx += 1;
        }
    }

    /// Synchronizes every active island `<Head>` attachment into `document.head`.
    pub(crate) fn sync_all(tracker: &Rc<RefCell<HeadTracker>>) {
        let live: Vec<Rc<AttachedHead>> = {
            let mut guard = tracker.borrow_mut();
            guard.attachments.retain(|w| w.strong_count() > 0);
            guard.attachments.iter().filter_map(Weak::upgrade).collect()
        };
        for attached in live {
            attached.sync();
        }
    }
}

impl AttachedHead {
    fn sync(&self) {
        let Some(head) = self.doc.head() else {
            return;
        };
        let desired_src: Vec<NodeId> = self
            .doc
            .children(self.container)
            .into_iter()
            .filter(|&id| self.doc.tag_name(id).is_some())
            .collect();

        // Reuse identical head elements in place, then release replaced or removed ones.
        let previous = self.owned.borrow().clone();
        let mut next_owned = Vec::with_capacity(desired_src.len());
        let mut reused = Vec::new();

        for src in desired_src {
            if let Some(&existing) = previous
                .iter()
                .find(|&&prev| !reused.contains(&prev) && same_head_element(&self.doc, prev, src))
            {
                reused.push(existing);
                next_owned.push(existing);
                continue;
            }
            let placed = self.place_in_head(head, src);
            next_owned.push(placed);
        }

        for prev in previous {
            if !reused.contains(&prev) {
                self.release_node(head, prev);
            }
        }
        *self.owned.borrow_mut() = next_owned;
    }

    fn place_in_head(&self, head: NodeId, src: NodeId) -> NodeId {
        let key = head_key_of(&self.doc, src);
        let head_children = self.doc.children(head);

        // Reuse an identical existing element in `<head>` (page or another island).
        if let Some(existing) = head_children
            .iter()
            .copied()
            .find(|&el| self.doc.tag_name(el).is_some() && same_head_element(&self.doc, el, src))
        {
            let mut tracker = self.tracker.borrow_mut();
            let rec = tracker.records.entry(existing).or_insert(HeadRecord {
                users: 0,
                below: Some(existing),
            });
            rec.users += 1;
            return existing;
        }

        let cloned = self.doc.clone_subtree(src);

        // Replace an existing element with the same dedup key.
        if let Some(ref k) = key
            && let Some(conflict) = head_children
                .iter()
                .rev()
                .copied()
                .find(|&el| head_key_of(&self.doc, el).as_deref() == Some(k.as_str()))
        {
            let mut tracker = self.tracker.borrow_mut();
            let below = match tracker.records.get(&conflict) {
                Some(rec) if rec.users == 0 && rec.below.is_none() => None,
                Some(_) => Some(conflict),
                None => {
                    tracker.records.insert(
                        conflict,
                        HeadRecord {
                            users: 0,
                            below: Some(conflict),
                        },
                    );
                    Some(conflict)
                }
            };
            tracker
                .records
                .insert(cloned, HeadRecord { users: 1, below });
            drop(tracker);
            self.doc.replace_with(conflict, &[cloned]);
            return cloned;
        }

        self.tracker.borrow_mut().records.insert(
            cloned,
            HeadRecord {
                users: 1,
                below: None,
            },
        );
        self.doc.append_child(head, cloned);
        cloned
    }

    fn release_node(&self, head: NodeId, node: NodeId) {
        let restore = {
            let mut tracker = self.tracker.borrow_mut();
            let Some(rec) = tracker.records.get_mut(&node) else {
                return;
            };
            rec.users = rec.users.saturating_sub(1);
            if rec.users > 0 || rec.below == Some(node) {
                return;
            }
            let below = rec.below;
            tracker.records.remove(&node);
            below
        };

        if self.doc.parent(node) == Some(head) {
            match restore {
                Some(prev) => self.doc.replace_with(node, &[prev]),
                None => self.doc.remove(node),
            }
        }
    }

    pub(crate) fn release(&self) {
        let Some(head) = self.doc.head() else {
            self.owned.borrow_mut().clear();
            return;
        };
        let owned = self.owned.take();
        for node in owned {
            self.release_node(head, node);
        }
    }
}

pub(crate) fn head_key_of(doc: &TestDocument, node: NodeId) -> Option<String> {
    doc.tag_name(node)?;
    compute_head_dedup_key(&doc.outer_html(node))
}

pub(crate) fn same_head_element(doc: &TestDocument, a: NodeId, b: NodeId) -> bool {
    let (Some(ta), Some(tb)) = (doc.tag_name(a), doc.tag_name(b)) else {
        return false;
    };
    if ta != tb {
        return false;
    }
    let mut attrs_a: Vec<(String, String)> = doc
        .attrs(a)
        .into_iter()
        .filter(|(k, _)| k != "nonce")
        .collect();
    let mut attrs_b: Vec<(String, String)> = doc
        .attrs(b)
        .into_iter()
        .filter(|(k, _)| k != "nonce")
        .collect();
    attrs_a.sort();
    attrs_b.sort();
    attrs_a == attrs_b && doc.inner_html(a) == doc.inner_html(b)
}
