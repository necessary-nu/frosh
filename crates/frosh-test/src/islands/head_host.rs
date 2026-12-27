use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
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
    /// Page-owned `<head>` elements from `<!--frosh-head-->` or a partial head delta.
    page_own: HashSet<NodeId>,
    /// Original shell `<head>` elements by dedup key, restored when a later page omits them.
    shell_by_key: HashMap<String, NodeId>,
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
    /// Cleans `<!--frosh-island-head-->` and `<!--frosh-head-->` SSR markers,
    /// records page-owned head elements, and indexes shell fallback elements.
    pub(crate) fn adopt_ssr_markers(&mut self, doc: &TestDocument, shell_head_html: Option<&str>) {
        let Some(head) = doc.head() else {
            return;
        };
        let children = doc.children(head);
        let mut idx = 0;
        let mut start_idx = None;
        let mut end_idx = None;
        while idx < children.len() {
            let node = children[idx];
            let comment = match &doc.inner.borrow().nodes[node.0].kind {
                NodeKind::Comment(text) => Some(text.clone()),
                _ => None,
            };
            if let Some(text) = comment {
                if text == "frosh-island-head" {
                    doc.remove(node);
                    if let Some(&next) = children.get(idx + 1)
                        && doc.tag_name(next).is_some()
                    {
                        self.records.entry(next).or_insert(HeadRecord {
                            users: 0,
                            below: None,
                        });
                    }
                } else if text == "frosh-head" {
                    start_idx = Some(idx);
                    doc.remove(node);
                } else if text == "/frosh-head" {
                    end_idx = Some(idx);
                    doc.remove(node);
                }
            }
            idx += 1;
        }
        if let Some(start) = start_idx {
            let stop = end_idx.unwrap_or(children.len());
            for &node in &children[(start + 1).min(children.len())..stop.min(children.len())] {
                if doc.tag_name(node).is_some() {
                    let base = self.read_head_layers(node).1;
                    if let Some(base) = base {
                        self.page_own.insert(base);
                    }
                }
            }
        }
        if let Some(shell_html) = shell_head_html {
            self.set_shell_head(doc, shell_html);
        }
    }

    pub(crate) fn set_shell_head(&mut self, doc: &TestDocument, shell_head_html: &str) {
        for node in doc.parse_fragment("head", shell_head_html) {
            if let Some(key) = head_key_of(doc, node) {
                self.shell_by_key.insert(key, node);
            }
        }
    }

    /// Removes SSR `<!--frosh-island-head-->` elements that no hydrated island
    /// claimed (e.g. when a hydrated island immediately rendered a different value).
    pub(crate) fn prune_unclaimed(&mut self, doc: &TestDocument) {
        let Some(head) = doc.head() else {
            return;
        };
        let to_remove: Vec<NodeId> = doc
            .children(head)
            .into_iter()
            .filter(|node| {
                self.records
                    .get(node)
                    .is_some_and(|rec| rec.users == 0 && rec.below.is_none())
            })
            .collect();
        for node in to_remove {
            self.records.remove(&node);
            self.page_own.remove(&node);
            doc.remove(node);
        }
    }

    /// Returns `(lowest_island_node, base_node)` for `el` in `<head>`.
    fn read_head_layers(&self, el: NodeId) -> (Option<NodeId>, Option<NodeId>) {
        let mut island = None;
        let mut cur = Some(el);
        while let Some(node) = cur {
            let Some(rec) = self.records.get(&node) else {
                break;
            };
            if rec.users > 0 {
                island = Some(node);
            }
            if rec.below == Some(node) {
                break;
            }
            cur = rec.below;
        }
        (island, cur)
    }

    fn put_at_head_base(
        &mut self,
        doc: &TestDocument,
        head: NodeId,
        el: NodeId,
        island: Option<NodeId>,
        next: Option<NodeId>,
    ) {
        if let Some(island_node) = island {
            if let Some(rec) = self.records.get_mut(&island_node) {
                rec.below = next;
            }
        } else if let Some(next_node) = next {
            if next_node != el && doc.parent(el) == Some(head) {
                doc.replace_with(el, &[next_node]);
            }
        } else if doc.parent(el) == Some(head) {
            doc.remove(el);
        }
    }

    /// Applies a `Frosh-Partial` head delta to `document.head`, removing old
    /// page-owned head elements (restoring shell elements when omitted) while
    /// keeping live island `<Head>` overlays intact.
    pub(crate) fn apply_page_head_delta(
        &mut self,
        doc: &TestDocument,
        head_delta_html: &str,
        keeps_content: bool,
    ) {
        let Some(head) = doc.head() else {
            return;
        };
        let own_before = std::mem::take(&mut self.page_own);
        let incoming: Vec<NodeId> = doc
            .parse_fragment("head", head_delta_html)
            .into_iter()
            .filter(|&n| doc.tag_name(n).is_some())
            .collect();

        // 1. Remove or restore previous page-owned head elements not in `incoming`.
        for el in doc.children(head) {
            if doc.tag_name(el).is_none() {
                continue;
            }
            if incoming.iter().any(|&other| stands_for(doc, other, el)) {
                continue;
            }
            let key = head_key_of(doc, el);
            let (island, base) = self.read_head_layers(el);
            let is_pages = base.is_none_or(|b| own_before.contains(&b));
            let is_staying = !is_pages || (base.is_some() && key.is_none() && keeps_content);
            if is_pages
                && is_staying
                && let Some(b) = base
            {
                self.page_own.insert(b);
            }
            let replacement = if is_staying {
                base
            } else {
                key.as_ref()
                    .and_then(|k| self.shell_by_key.get(k).copied())
                    .map(|tpl| doc.clone_subtree(tpl))
            };
            self.put_at_head_base(doc, head, el, island, replacement);
        }

        // 2. Insert or update incoming page head elements.
        for el in incoming {
            let key = head_key_of(doc, el);
            let existing = doc
                .children(head)
                .into_iter()
                .rev()
                .find(|&other| doc.tag_name(other).is_some() && stands_for(doc, other, el));
            let (island, base) = existing
                .map(|ex| self.read_head_layers(ex))
                .unwrap_or((None, None));
            let is_pages = base.is_none_or(|b| own_before.contains(&b));
            if let (Some(k), Some(b)) = (&key, base)
                && !is_pages
            {
                self.shell_by_key.insert(k.clone(), doc.clone_subtree(b));
            }
            let is_placed = existing.is_some_and(|ex| same_head_element(doc, ex, el));
            if let Some(ex) = existing {
                if !is_placed {
                    self.put_at_head_base(doc, head, ex, island, Some(el));
                } else if Some(ex) != base {
                    if let Some(rec) = self.records.get_mut(&ex) {
                        rec.below = Some(ex);
                    }
                } else if !is_pages {
                    continue;
                }
            } else {
                doc.append_child(head, el);
            }
            self.page_own.insert(if is_placed {
                existing.unwrap_or(el)
            } else {
                el
            });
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

fn stands_for(doc: &TestDocument, a: NodeId, b: NodeId) -> bool {
    match head_key_of(doc, a) {
        Some(key) => head_key_of(doc, b).as_deref() == Some(key.as_str()),
        None => head_key_of(doc, b).is_none() && same_head_element(doc, a, b),
    }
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
