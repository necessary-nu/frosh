//! In-memory HTML5 DOM tree, CSS selector queries, Dioxus `WriteMutations`
//! writer, and DOM event dispatch.

pub mod events;
mod inner;
pub mod mutations;
pub mod parse;
pub mod selector;
mod selector_types;
mod stubs_misc;
mod stubs_pointer;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::rc::Rc;

use dioxus::dioxus_vdom::ElementId;
use html5ever::tendril::TendrilSink as _;
use html5ever::{ParseOpts, parse_document};

pub(crate) use inner::DomInner;

/// Index of a node inside a [`TestDocument`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub usize);

/// Registered event listener binding a DOM node to a mounted island's `ElementId`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListenerBinding {
    pub island_id: u64,
    pub element_id: ElementId,
    pub event: String,
}

/// In-memory file attached to an `<input type="file">` element for upload tests.
// [spec:frosh:req:testing.realtime-and-files]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestFile {
    pub name: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

impl TestFile {
    pub fn new(
        name: impl Into<String>,
        content_type: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) -> Self {
        Self {
            name: name.into(),
            content_type: content_type.into(),
            bytes: bytes.into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ElementData {
    pub tag: String,
    pub namespace: Option<String>,
    pub attrs: Vec<(String, String)>,
    pub value_override: Option<String>,
    pub checked_override: Option<bool>,
    pub files: Vec<TestFile>,
    pub template_contents: Option<NodeId>,
    pub listeners: Vec<ListenerBinding>,
    pub island_owner: Option<u64>,
}

#[derive(Clone, Debug)]
pub enum NodeKind {
    Document,
    DocumentFragment,
    Doctype { name: String },
    Element(ElementData),
    Text(String),
    Comment(String),
}

#[derive(Clone, Debug)]
pub struct DomNode {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub kind: NodeKind,
}

/// Shared handle to an in-memory HTML5 DOM tree.
// [spec:frosh:req:testing.dom]
#[derive(Clone)]
pub struct TestDocument {
    pub(crate) inner: Rc<RefCell<DomInner>>,
}

impl Default for TestDocument {
    fn default() -> Self {
        Self::empty()
    }
}

impl TestDocument {
    /// Creates an empty document with no child nodes.
    pub fn empty() -> Self {
        Self {
            inner: Rc::new(RefCell::new(DomInner::new())),
        }
    }

    /// Parses a full HTML5 document string into a `TestDocument`.
    pub fn parse_html(html: &str) -> Self {
        let doc = Self::empty();
        let sink = parse::DomSink::new(Rc::clone(&doc.inner));
        parse_document(sink, ParseOpts::default()).one(html);
        let root = doc.document_node();
        doc.mark_own_tree(root);
        doc
    }

    /// Marks `root` and all of its descendants (including `<template>` contents)
    /// as server-originated Frosh markup.
    pub(crate) fn mark_own_tree(&self, root: NodeId) {
        self.inner.borrow_mut().mark_own_tree(root);
    }

    /// Returns `true` if `node` belongs to Frosh-owned markup rather than user
    /// HTML inserted through `dangerous_inner_html`.
    pub(crate) fn is_own(&self, node: NodeId) -> bool {
        self.inner.borrow().own_nodes.contains(&node)
    }

    /// Parses an HTML fragment in the context of `context_tag` and returns its
    /// detached top-level nodes owned by this document.
    pub fn parse_fragment(&self, context_tag: &str, html: &str) -> Vec<NodeId> {
        parse::parse_html_fragment(self, context_tag, html)
    }

    pub fn document_node(&self) -> NodeId {
        self.inner.borrow().document
    }

    pub fn head(&self) -> Option<NodeId> {
        self.query("head").ok().flatten()
    }

    pub fn body(&self) -> Option<NodeId> {
        self.query("body").ok().flatten()
    }

    pub fn title(&self) -> Option<String> {
        self.query("head > title")
            .ok()
            .flatten()
            .map(|id| self.text_content(id))
    }

    /// Returns the first element matching a CSS selector in document order.
    pub fn query(&self, selector_str: &str) -> Result<Option<NodeId>, String> {
        selector::query_one(&self.inner.borrow(), self.document_node(), selector_str)
    }

    /// Returns all elements matching a CSS selector in document order.
    pub fn query_all(&self, selector_str: &str) -> Result<Vec<NodeId>, String> {
        selector::query_all(&self.inner.borrow(), self.document_node(), selector_str)
    }

    /// Returns the first descendant element of `root` matching `selector_str`.
    pub fn query_from(&self, root: NodeId, selector_str: &str) -> Result<Option<NodeId>, String> {
        selector::query_one(&self.inner.borrow(), root, selector_str)
    }

    /// Returns all descendant elements of `root` matching `selector_str`.
    pub fn query_all_from(&self, root: NodeId, selector_str: &str) -> Result<Vec<NodeId>, String> {
        selector::query_all(&self.inner.borrow(), root, selector_str)
    }

    /// Tests whether `node` matches the CSS selector.
    pub fn matches(&self, node: NodeId, selector_str: &str) -> Result<bool, String> {
        selector::matches_node(&self.inner.borrow(), node, selector_str)
    }

    pub fn create_element(&self, tag: &str) -> NodeId {
        self.inner.borrow_mut().create_element(tag, None)
    }

    pub fn create_text(&self, text: &str) -> NodeId {
        self.inner
            .borrow_mut()
            .alloc(NodeKind::Text(text.to_owned()))
    }

    pub fn create_comment(&self, text: &str) -> NodeId {
        self.inner
            .borrow_mut()
            .alloc(NodeKind::Comment(text.to_owned()))
    }

    pub fn append_child(&self, parent: NodeId, child: NodeId) {
        self.inner.borrow_mut().append_child(parent, child);
    }

    pub fn insert_before(&self, anchor: NodeId, node: NodeId) {
        self.inner.borrow_mut().insert_before(anchor, node);
    }

    pub fn insert_after(&self, anchor: NodeId, node: NodeId) {
        self.inner.borrow_mut().insert_after(anchor, node);
    }

    pub fn replace_with(&self, target: NodeId, replacements: &[NodeId]) {
        self.inner.borrow_mut().replace_with(target, replacements);
    }

    pub fn remove(&self, node: NodeId) {
        self.inner.borrow_mut().detach(node);
    }

    pub fn clear_children(&self, parent: NodeId) {
        let mut inner = self.inner.borrow_mut();
        let children = std::mem::take(&mut inner.nodes[parent.0].children);
        for child in children {
            inner.nodes[child.0].parent = None;
        }
    }

    pub fn parent(&self, node: NodeId) -> Option<NodeId> {
        self.inner.borrow().nodes[node.0].parent
    }

    pub fn children(&self, node: NodeId) -> Vec<NodeId> {
        self.inner.borrow().nodes[node.0].children.clone()
    }

    pub fn template_contents(&self, node: NodeId) -> Option<NodeId> {
        match &self.inner.borrow().nodes[node.0].kind {
            NodeKind::Element(el) => el.template_contents,
            _ => None,
        }
    }

    pub fn tag_name(&self, node: NodeId) -> Option<String> {
        match &self.inner.borrow().nodes[node.0].kind {
            NodeKind::Element(el) => Some(el.tag.clone()),
            _ => None,
        }
    }

    pub fn attr(&self, node: NodeId, name: &str) -> Option<String> {
        self.inner
            .borrow()
            .get_attr(node, name)
            .map(ToOwned::to_owned)
    }

    pub fn attrs(&self, node: NodeId) -> Vec<(String, String)> {
        match &self.inner.borrow().nodes[node.0].kind {
            NodeKind::Element(el) => el.attrs.clone(),
            _ => Vec::new(),
        }
    }

    pub fn set_attr(&self, node: NodeId, name: &str, value: &str) {
        self.inner.borrow_mut().set_attr(node, name, Some(value));
    }

    pub fn remove_attr(&self, node: NodeId, name: &str) {
        self.inner.borrow_mut().set_attr(node, name, None);
    }

    /// Reads the live form value of an `<input>`, `<textarea>`, or `<select>`.
    pub fn value(&self, node: NodeId) -> String {
        let inner = self.inner.borrow();
        let NodeKind::Element(ref el) = inner.nodes[node.0].kind else {
            return String::new();
        };
        if let Some(val) = &el.value_override {
            return val.clone();
        }
        match el.tag.as_str() {
            "textarea" => {
                let mut text = String::new();
                inner.text_content(node, &mut text);
                if text.is_empty() {
                    inner.get_attr(node, "value").unwrap_or("").to_owned()
                } else {
                    text
                }
            }
            "select" => {
                if let Some(val) = inner.get_attr(node, "value") {
                    return val.to_owned();
                }
                let mut first_opt = None;
                for &child in &inner.nodes[node.0].children {
                    if let NodeKind::Element(ref opt) = inner.nodes[child.0].kind
                        && opt.tag == "option"
                    {
                        let v = opt
                            .attrs
                            .iter()
                            .find(|(k, _)| k == "value")
                            .map(|(_, v)| v.clone())
                            .unwrap_or_else(|| {
                                let mut s = String::new();
                                inner.text_content(child, &mut s);
                                s
                            });
                        if opt.attrs.iter().any(|(k, _)| k == "selected") {
                            return v;
                        }
                        if first_opt.is_none() {
                            first_opt = Some(v);
                        }
                    }
                }
                first_opt.unwrap_or_default()
            }
            _ => inner.get_attr(node, "value").unwrap_or("").to_owned(),
        }
    }

    /// Updates the live `.value` property on an `<input>`, `<textarea>`, or `<select>`.
    pub fn set_value(&self, node: NodeId, value: &str) {
        let mut inner = self.inner.borrow_mut();
        if let NodeKind::Element(ref mut el) = inner.nodes[node.0].kind {
            el.value_override = Some(value.to_owned());
        }
    }

    /// Sets the selected files on an `<input type="file">` element.
    pub fn set_files(&self, node: NodeId, files: Vec<TestFile>) {
        let mut inner = self.inner.borrow_mut();
        if let NodeKind::Element(ref mut el) = inner.nodes[node.0].kind {
            el.value_override = Some(files.first().map(|f| f.name.clone()).unwrap_or_default());
            el.files = files;
        }
    }

    /// Returns the files currently attached to an `<input type="file">` element.
    pub fn files(&self, node: NodeId) -> Vec<TestFile> {
        let inner = self.inner.borrow();
        let NodeKind::Element(ref el) = inner.nodes[node.0].kind else {
            return Vec::new();
        };
        el.files.clone()
    }

    pub fn is_checked(&self, node: NodeId) -> bool {
        let inner = self.inner.borrow();
        let NodeKind::Element(ref el) = inner.nodes[node.0].kind else {
            return false;
        };
        if let Some(checked) = el.checked_override {
            return checked;
        }
        el.attrs
            .iter()
            .find(|(k, _)| k == "checked")
            .is_some_and(|(_, v)| v != "false")
    }

    pub fn set_checked(&self, node: NodeId, checked: bool) {
        let mut inner = self.inner.borrow_mut();
        if let NodeKind::Element(ref mut el) = inner.nodes[node.0].kind {
            el.checked_override = Some(checked);
        }
    }

    pub fn focused(&self) -> Option<NodeId> {
        self.inner.borrow().focused
    }

    pub fn set_focused(&self, node: Option<NodeId>) {
        self.inner.borrow_mut().focused = node;
    }

    pub fn text_content(&self, node: NodeId) -> String {
        let mut out = String::new();
        self.inner.borrow().text_content(node, &mut out);
        out
    }

    pub fn inner_html(&self, node: NodeId) -> String {
        let inner = self.inner.borrow();
        let mut out = String::new();
        let target = match &inner.nodes[node.0].kind {
            NodeKind::Element(el) => el.template_contents.unwrap_or(node),
            _ => node,
        };
        for &child in &inner.nodes[target.0].children {
            inner.serialize_node(child, &mut out);
        }
        out
    }

    pub fn outer_html(&self, node: NodeId) -> String {
        let mut out = String::new();
        self.inner.borrow().serialize_node(node, &mut out);
        out
    }

    pub fn to_html(&self) -> String {
        self.outer_html(self.document_node())
    }

    pub fn is_connected(&self, mut node: NodeId) -> bool {
        let inner = self.inner.borrow();
        let doc = inner.document;
        while node != doc {
            match inner.nodes[node.0].parent {
                Some(parent) => node = parent,
                None => return false,
            }
        }
        true
    }

    pub fn ancestors(&self, mut node: NodeId) -> Vec<NodeId> {
        let inner = self.inner.borrow();
        let mut path = vec![node];
        while let Some(parent) = inner.nodes[node.0].parent {
            path.push(parent);
            node = parent;
        }
        path
    }

    pub fn listeners(&self, node: NodeId, event_name: &str) -> Vec<ListenerBinding> {
        let inner = self.inner.borrow();
        let NodeKind::Element(ref el) = inner.nodes[node.0].kind else {
            return Vec::new();
        };
        el.listeners
            .iter()
            .filter(|b| b.event == event_name)
            .cloned()
            .collect()
    }

    pub fn clone_subtree(&self, node: NodeId) -> NodeId {
        self.inner.borrow_mut().deep_clone(node)
    }
}
