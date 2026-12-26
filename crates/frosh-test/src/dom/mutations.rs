use dioxus::dioxus_vdom::{BorrowedAttributeValue, ElementId, WriteMutations};

use super::{ListenerBinding, NodeId, NodeKind, TestDocument};

#[derive(Clone, Copy, Debug)]
struct StackEntry {
    node: NodeId,
    element_id: Option<ElementId>,
}

/// Persistent mutation state for one mounted island [`dioxus::prelude::VirtualDom`].
#[derive(Debug)]
pub struct IslandMutationState {
    island_id: u64,
    stack: Vec<StackEntry>,
    element_to_node: Vec<Option<NodeId>>,
    pending_mounts: Vec<(NodeId, ElementId)>,
    wrote: bool,
}

impl IslandMutationState {
    pub fn new(island_id: u64, root: NodeId) -> Self {
        Self {
            island_id,
            stack: vec![StackEntry {
                node: root,
                element_id: Some(ElementId::ROOT),
            }],
            element_to_node: vec![Some(root)],
            pending_mounts: Vec::new(),
            wrote: false,
        }
    }

    pub fn take_wrote(&mut self) -> bool {
        std::mem::replace(&mut self.wrote, false)
    }

    pub fn node_for(&self, id: ElementId) -> Option<NodeId> {
        self.element_to_node.get(id.raw()).copied().flatten()
    }

    pub fn take_pending_mounts(&mut self) -> Vec<(NodeId, ElementId)> {
        std::mem::take(&mut self.pending_mounts)
    }

    pub fn writer<'a>(&'a mut self, doc: &'a TestDocument) -> DomMutationWriter<'a> {
        DomMutationWriter { state: self, doc }
    }

    fn set_mapping(&mut self, id: ElementId, node: NodeId) {
        let idx = id.raw();
        if self.element_to_node.len() <= idx {
            self.element_to_node.resize(idx + 1, None);
        }
        self.element_to_node[idx] = Some(node);
    }

    fn clear_mapping(&mut self, entry: StackEntry) {
        if let Some(id) = entry.element_id
            && let Some(slot) = self.element_to_node.get_mut(id.raw())
        {
            *slot = None;
        }
    }

    fn push(&mut self, node: NodeId, element_id: Option<ElementId>) {
        self.stack.push(StackEntry { node, element_id });
    }

    fn pop_entry(&mut self) -> StackEntry {
        self.stack
            .pop()
            .unwrap_or_else(|| panic!("DOM mutation stack unexpectedly empty"))
    }

    fn top(&self) -> StackEntry {
        *self
            .stack
            .last()
            .unwrap_or_else(|| panic!("DOM mutation stack unexpectedly empty"))
    }

    fn replace_top(&mut self, node: NodeId) {
        if let Some(last) = self.stack.last_mut() {
            *last = StackEntry {
                node,
                element_id: None,
            };
        }
    }

    fn pop_nodes(&mut self, count: usize) -> Vec<NodeId> {
        let split = self.stack.len().saturating_sub(count);
        self.stack
            .split_off(split)
            .into_iter()
            .map(|entry| entry.node)
            .collect()
    }
}

/// Applies a Dioxus `WriteMutations` stream directly onto a [`TestDocument`].
pub struct DomMutationWriter<'a> {
    state: &'a mut IslandMutationState,
    doc: &'a TestDocument,
}

impl DomMutationWriter<'_> {
    fn tag_owner(&self, node: NodeId) {
        let mut inner = self.doc.inner.borrow_mut();
        if let NodeKind::Element(ref mut el) = inner.nodes[node.0].kind {
            el.island_owner = Some(self.state.island_id);
        }
    }

    fn apply_style_attr(&self, node: NodeId, prop: &str, value: Option<&str>) {
        let existing = self.doc.attr(node, "style").unwrap_or_default();
        let mut decls: Vec<(String, String)> = existing
            .split(';')
            .filter_map(|part| {
                let (k, v) = part.split_once(':')?;
                let k = k.trim();
                let v = v.trim();
                (!k.is_empty()).then(|| (k.to_owned(), v.to_owned()))
            })
            .collect();
        decls.retain(|(k, _)| !k.eq_ignore_ascii_case(prop));
        if let Some(val) = value {
            decls.push((prop.to_owned(), val.to_owned()));
        }
        if decls.is_empty() {
            self.doc.remove_attr(node, "style");
        } else {
            let joined = decls
                .into_iter()
                .map(|(k, v)| format!("{k}:{v}"))
                .collect::<Vec<_>>()
                .join(";");
            self.doc.set_attr(node, "style", &joined);
        }
    }
}

impl WriteMutations for DomMutationWriter<'_> {
    fn push_id(&mut self, id: ElementId) {
        let node = self
            .state
            .node_for(id)
            .unwrap_or_else(|| panic!("DOM writer asked for unknown ElementId {}", id.raw()));
        self.state.push(node, Some(id));
    }

    fn child(&mut self, index: usize) {
        let parent = self.state.top().node;
        let child = {
            let inner = self.doc.inner.borrow();
            let target = match &inner.nodes[parent.0].kind {
                NodeKind::Element(el) => el.template_contents.unwrap_or(parent),
                _ => parent,
            };
            inner.nodes[target.0]
                .children
                .get(index)
                .copied()
                .unwrap_or_else(|| {
                    panic!(
                        "DOM writer child({index}) out of bounds for node {} (len {})",
                        target.0,
                        inner.nodes[target.0].children.len()
                    )
                })
        };
        self.state.replace_top(child);
    }

    fn pop(&mut self) {
        self.state.pop_entry();
    }

    fn create_element(&mut self, tag: &str, ns: Option<&str>) {
        let node = self.doc.inner.borrow_mut().create_element(tag, ns);
        self.tag_owner(node);
        self.state.push(node, None);
    }

    fn create_text(&mut self, value: &str) {
        let node = self.doc.create_text(value);
        self.state.push(node, None);
    }

    fn clone(&mut self) {
        let node = self.state.top().node;
        let cloned = self.doc.clone_subtree(node);
        self.tag_owner(cloned);
        self.state.replace_top(cloned);
    }

    fn append_children(&mut self, m: usize) {
        self.state.wrote = true;
        let children = self.state.pop_nodes(m);
        let parent = self.state.top().node;
        let target = self.doc.template_contents(parent).unwrap_or(parent);
        for child in children {
            self.doc.append_child(target, child);
        }
    }

    fn replace_with(&mut self, m: usize) {
        self.state.wrote = true;
        let replacements = self.state.pop_nodes(m);
        let target = self.state.pop_entry();
        self.doc.replace_with(target.node, &replacements);
        self.state.clear_mapping(target);
    }

    fn insert_after(&mut self, m: usize) {
        self.state.wrote = true;
        let nodes = self.state.pop_nodes(m);
        let mut anchor = self.state.top().node;
        for node in nodes {
            self.doc.insert_after(anchor, node);
            anchor = node;
        }
    }

    fn insert_before(&mut self, m: usize) {
        self.state.wrote = true;
        let nodes = self.state.pop_nodes(m);
        let anchor = self.state.top().node;
        for node in nodes {
            self.doc.insert_before(anchor, node);
        }
    }

    fn set_attribute(&mut self, name: &str, ns: Option<&str>, value: BorrowedAttributeValue<'_>) {
        self.state.wrote = true;
        let node = self.state.top().node;
        if name == "dangerous_inner_html" {
            let html = match value {
                BorrowedAttributeValue::Text(s) => s.to_owned(),
                BorrowedAttributeValue::None => String::new(),
                BorrowedAttributeValue::Int(i) => i.to_string(),
                BorrowedAttributeValue::Float(f) => f.to_string(),
                BorrowedAttributeValue::Bool(b) => b.to_string(),
                BorrowedAttributeValue::Any(_) => String::new(),
            };
            let ctx_tag = self.doc.tag_name(node).unwrap_or_else(|| "div".to_owned());
            let parsed = self.doc.parse_fragment(&ctx_tag, &html);
            self.doc.clear_children(node);
            for child in parsed {
                self.doc.append_child(node, child);
            }
            return;
        }

        if ns == Some("style") {
            let val = match value {
                BorrowedAttributeValue::Text(s) => Some(s.to_owned()),
                BorrowedAttributeValue::Int(i) => Some(i.to_string()),
                BorrowedAttributeValue::Float(f) => Some(f.to_string()),
                BorrowedAttributeValue::Bool(true) => Some("true".to_owned()),
                BorrowedAttributeValue::Bool(false) | BorrowedAttributeValue::None => None,
                BorrowedAttributeValue::Any(_) => None,
            };
            self.apply_style_attr(node, name, val.as_deref());
            return;
        }

        match value {
            BorrowedAttributeValue::Text(s) => self.doc.set_attr(node, name, s),
            BorrowedAttributeValue::Float(f) => self.doc.set_attr(node, name, &f.to_string()),
            BorrowedAttributeValue::Int(i) => self.doc.set_attr(node, name, &i.to_string()),
            BorrowedAttributeValue::Bool(true) => {
                if name.eq_ignore_ascii_case("checked") {
                    self.doc.set_checked(node, true);
                }
                self.doc.set_attr(node, name, "true");
            }
            BorrowedAttributeValue::Bool(false) => {
                if name.eq_ignore_ascii_case("checked") {
                    self.doc.set_checked(node, false);
                }
                if is_boolean_attr(name) {
                    self.doc.remove_attr(node, name);
                } else {
                    self.doc.set_attr(node, name, "false");
                }
            }
            BorrowedAttributeValue::None => {
                if name.eq_ignore_ascii_case("checked") {
                    self.doc.set_checked(node, false);
                }
                self.doc.remove_attr(node, name);
            }
            BorrowedAttributeValue::Any(_) => {}
        }
    }

    fn set_text(&mut self, value: &str) {
        self.state.wrote = true;
        let node = self.state.top().node;
        let mut inner = self.doc.inner.borrow_mut();
        if let NodeKind::Text(ref mut text) = inner.nodes[node.0].kind {
            text.clear();
            text.push_str(value);
        }
    }

    fn add_event_listener(&mut self, name: &str) {
        let entry = self.state.top();
        let Some(element_id) = entry.element_id else {
            return;
        };
        if name == "mounted" {
            self.state.pending_mounts.push((entry.node, element_id));
        }
        let mut inner = self.doc.inner.borrow_mut();
        if let NodeKind::Element(ref mut el) = inner.nodes[entry.node.0].kind {
            let binding = ListenerBinding {
                island_id: self.state.island_id,
                element_id,
                event: name.to_owned(),
            };
            if !el.listeners.contains(&binding) {
                el.listeners.push(binding);
            }
        }
    }

    fn remove_event_listener(&mut self, name: &str) {
        let entry = self.state.top();
        let Some(element_id) = entry.element_id else {
            return;
        };
        let mut inner = self.doc.inner.borrow_mut();
        if let NodeKind::Element(ref mut el) = inner.nodes[entry.node.0].kind {
            el.listeners.retain(|b| {
                !(b.island_id == self.state.island_id
                    && b.element_id == element_id
                    && b.event == name)
            });
        }
    }

    fn remove(&mut self) {
        self.state.wrote = true;
        let entry = self.state.pop_entry();
        self.doc.remove(entry.node);
        self.state.clear_mapping(entry);
    }

    fn set_id(&mut self, id: ElementId) {
        if let Some(top) = self.state.stack.last_mut() {
            top.element_id = Some(id);
            let node = top.node;
            self.state.set_mapping(id, node);
        }
    }
}

fn is_boolean_attr(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "disabled"
            | "checked"
            | "selected"
            | "readonly"
            | "required"
            | "hidden"
            | "open"
            | "multiple"
            | "autofocus"
            | "novalidate"
    )
}
