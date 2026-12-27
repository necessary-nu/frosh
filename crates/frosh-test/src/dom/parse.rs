use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use html5ever::tendril::{StrTendril, TendrilSink as _};
use html5ever::{ParseOpts, parse_fragment};
use markup5ever::interface::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use markup5ever::{Attribute, LocalName, Namespace, QualName, ns};

use super::{DomInner, ElementData, NodeId, NodeKind, TestDocument};

pub(crate) struct DomSink {
    inner: Rc<RefCell<DomInner>>,
    names: RefCell<Vec<Option<QualName>>>,
}

impl DomSink {
    pub(crate) fn new(inner: Rc<RefCell<DomInner>>) -> Self {
        let len = inner.borrow().nodes.len();
        Self {
            inner,
            names: RefCell::new(vec![None; len]),
        }
    }

    fn record_name(&self, id: NodeId, name: Option<QualName>) {
        let mut names = self.names.borrow_mut();
        if names.len() <= id.0 {
            names.resize(id.0 + 1, None);
        }
        names[id.0] = name;
    }

    fn alloc(&self, kind: NodeKind, name: Option<QualName>) -> NodeId {
        let id = self.inner.borrow_mut().alloc(kind);
        self.record_name(id, name);
        id
    }
}

fn append_to_text_node(inner: &mut DomInner, id: NodeId, text: &str) -> bool {
    if let NodeKind::Text(ref mut existing) = inner.nodes[id.0].kind {
        existing.push_str(text);
        true
    } else {
        false
    }
}

impl TreeSink for DomSink {
    type Output = ();
    type Handle = NodeId;
    type ElemName<'a>
        = OwnedElemName
    where
        Self: 'a;

    fn finish(self) -> Self::Output {}

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Self::Handle {
        self.inner.borrow().document
    }

    fn elem_name<'a>(&'a self, target: &'a Self::Handle) -> Self::ElemName<'a> {
        let names = self.names.borrow();
        let qn = names
            .get(target.0)
            .and_then(|n| n.as_ref())
            .cloned()
            .unwrap_or_else(|| QualName::new(None, ns!(html), LocalName::from("")));
        OwnedElemName(qn)
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        flags: ElementFlags,
    ) -> Self::Handle {
        let template_contents = if flags.template {
            Some(self.alloc(NodeKind::DocumentFragment, None))
        } else {
            None
        };
        let ns_str = if name.ns == ns!(html) {
            None
        } else {
            Some(name.ns.as_ref().to_owned())
        };
        let tag = name.local.as_ref().to_owned();
        let attrs = attrs
            .into_iter()
            .map(|a| (a.name.local.as_ref().to_owned(), a.value.to_string()))
            .collect();
        self.alloc(
            NodeKind::Element(ElementData {
                tag,
                namespace: ns_str,
                attrs,
                value_override: None,
                checked_override: None,
                files: Vec::new(),
                template_contents,
                listeners: Vec::new(),
                island_owner: None,
            }),
            Some(name),
        )
    }

    fn create_comment(&self, text: StrTendril) -> Self::Handle {
        self.alloc(NodeKind::Comment(text.to_string()), None)
    }

    fn create_pi(&self, _target: StrTendril, data: StrTendril) -> Self::Handle {
        self.alloc(NodeKind::Comment(data.to_string()), None)
    }

    fn append(&self, parent: &Self::Handle, child: NodeOrText<Self::Handle>) {
        match child {
            NodeOrText::AppendText(text) => {
                let mut inner = self.inner.borrow_mut();
                if let Some(&last) = inner.nodes[parent.0].children.last()
                    && append_to_text_node(&mut inner, last, &text)
                {
                    return;
                }
                drop(inner);
                let node = self.alloc(NodeKind::Text(text.to_string()), None);
                self.inner.borrow_mut().append_child(*parent, node);
            }
            NodeOrText::AppendNode(node) => {
                self.inner.borrow_mut().append_child(*parent, node);
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Self::Handle,
        prev_element: &Self::Handle,
        child: NodeOrText<Self::Handle>,
    ) {
        let has_parent = self.inner.borrow().nodes[element.0].parent.is_some();
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        _public_id: StrTendril,
        _system_id: StrTendril,
    ) {
        let doc = self.get_document();
        let node = self.alloc(
            NodeKind::Doctype {
                name: name.to_string(),
            },
            None,
        );
        self.inner.borrow_mut().append_child(doc, node);
    }

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        match &self.inner.borrow().nodes[target.0].kind {
            NodeKind::Element(el) => el.template_contents.unwrap_or(*target),
            _ => *target,
        }
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Self::Handle, new_node: NodeOrText<Self::Handle>) {
        let node = match new_node {
            NodeOrText::AppendText(text) => {
                let mut inner = self.inner.borrow_mut();
                if let Some(parent) = inner.nodes[sibling.0].parent
                    && let Some(pos) = inner.nodes[parent.0]
                        .children
                        .iter()
                        .position(|&c| c == *sibling)
                    && pos > 0
                {
                    let prev = inner.nodes[parent.0].children[pos - 1];
                    if append_to_text_node(&mut inner, prev, &text) {
                        return;
                    }
                }
                drop(inner);
                self.alloc(NodeKind::Text(text.to_string()), None)
            }
            NodeOrText::AppendNode(node) => node,
        };
        self.inner.borrow_mut().insert_before(*sibling, node);
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<Attribute>) {
        let mut inner = self.inner.borrow_mut();
        if let NodeKind::Element(ref mut el) = inner.nodes[target.0].kind {
            for attr in attrs {
                let key = attr.name.local.as_ref().to_owned();
                if !el.attrs.iter().any(|(k, _)| k == &key) {
                    el.attrs.push((key, attr.value.to_string()));
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        self.inner.borrow_mut().detach(*target);
    }

    fn reparent_children(&self, node: &Self::Handle, new_parent: &Self::Handle) {
        let mut inner = self.inner.borrow_mut();
        let children = std::mem::take(&mut inner.nodes[node.0].children);
        for child in children {
            inner.nodes[child.0].parent = Some(*new_parent);
            inner.nodes[new_parent.0].children.push(child);
        }
    }
}

#[derive(Debug)]
pub(crate) struct OwnedElemName(QualName);

impl markup5ever::interface::ElemName for OwnedElemName {
    fn ns(&self) -> &Namespace {
        &self.0.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.0.local
    }
}

pub(crate) fn parse_html_fragment(
    doc: &TestDocument,
    context_tag: &str,
    html: &str,
) -> Vec<NodeId> {
    let frag_doc = TestDocument::empty();
    let sink = DomSink::new(Rc::clone(&frag_doc.inner));
    let context_name = QualName::new(None, ns!(html), LocalName::from(context_tag));
    parse_fragment(sink, ParseOpts::default(), context_name, Vec::new(), false).one(html);

    let root = frag_doc.document_node();
    let top_nodes = {
        let inner = frag_doc.inner.borrow();
        let first_children = &inner.nodes[root.0].children;
        // html5ever wraps fragment output in a synthetic `<html>` root element.
        if first_children.len() == 1
            && matches!(
                &inner.nodes[first_children[0].0].kind,
                NodeKind::Element(el) if el.tag == "html"
            )
        {
            inner.nodes[first_children[0].0].children.clone()
        } else {
            first_children.clone()
        }
    };

    let frag_inner = frag_doc.inner.borrow();
    let mut dst = doc.inner.borrow_mut();
    top_nodes
        .into_iter()
        .map(|node| copy_node_between(&frag_inner, node, &mut dst))
        .collect()
}

fn copy_node_between(src: &DomInner, node: NodeId, dst: &mut DomInner) -> NodeId {
    let cloned_kind = match &src.nodes[node.0].kind {
        NodeKind::Element(el) => {
            let mut copy = el.clone();
            copy.listeners.clear();
            copy.template_contents = el
                .template_contents
                .map(|tpl| copy_node_between(src, tpl, dst));
            NodeKind::Element(copy)
        }
        other => other.clone(),
    };
    let new_id = dst.alloc(cloned_kind);
    for &child in &src.nodes[node.0].children {
        let copied_child = copy_node_between(src, child, dst);
        dst.append_child(new_id, copied_child);
    }
    new_id
}
