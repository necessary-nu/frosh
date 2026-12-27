use std::collections::HashSet;

use super::{DomNode, ElementData, NodeId, NodeKind};

pub(crate) struct DomInner {
    pub(crate) nodes: Vec<DomNode>,
    pub(crate) document: NodeId,
    pub(crate) focused: Option<NodeId>,
    pub(crate) own_nodes: HashSet<NodeId>,
}

impl DomInner {
    pub(crate) fn new() -> Self {
        let doc = DomNode {
            id: NodeId(0),
            parent: None,
            children: Vec::new(),
            kind: NodeKind::Document,
        };
        Self {
            nodes: vec![doc],
            document: NodeId(0),
            focused: None,
            own_nodes: HashSet::new(),
        }
    }

    pub(crate) fn mark_own_tree(&mut self, root: NodeId) {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if !self.own_nodes.insert(id) {
                continue;
            }
            if let NodeKind::Element(ref el) = self.nodes[id.0].kind
                && let Some(tpl) = el.template_contents
            {
                stack.push(tpl);
            }
            stack.extend(self.nodes[id.0].children.iter().copied());
        }
    }

    pub(crate) fn alloc(&mut self, kind: NodeKind) -> NodeId {
        let id = NodeId(self.nodes.len());
        self.nodes.push(DomNode {
            id,
            parent: None,
            children: Vec::new(),
            kind,
        });
        id
    }

    pub(crate) fn create_element(&mut self, tag: &str, ns: Option<&str>) -> NodeId {
        let lower = if ns.is_none() || ns == Some("http://www.w3.org/1999/xhtml") {
            tag.to_ascii_lowercase()
        } else {
            tag.to_owned()
        };
        let template_contents = if lower == "template" {
            Some(self.alloc(NodeKind::DocumentFragment))
        } else {
            None
        };
        self.alloc(NodeKind::Element(ElementData {
            tag: lower,
            namespace: ns.map(ToOwned::to_owned),
            attrs: Vec::new(),
            value_override: None,
            checked_override: None,
            files: Vec::new(),
            template_contents,
            listeners: Vec::new(),
            island_owner: None,
        }))
    }

    pub(crate) fn detach(&mut self, child: NodeId) {
        if let Some(parent) = self.nodes[child.0].parent.take() {
            self.nodes[parent.0].children.retain(|&c| c != child);
        }
    }

    pub(crate) fn append_child(&mut self, parent: NodeId, child: NodeId) {
        self.detach(child);
        self.nodes[child.0].parent = Some(parent);
        self.nodes[parent.0].children.push(child);
    }

    pub(crate) fn insert_before(&mut self, anchor: NodeId, node: NodeId) {
        let Some(parent) = self.nodes[anchor.0].parent else {
            return;
        };
        self.detach(node);
        let pos = self.nodes[parent.0]
            .children
            .iter()
            .position(|&c| c == anchor);
        if let Some(idx) = pos {
            self.nodes[node.0].parent = Some(parent);
            self.nodes[parent.0].children.insert(idx, node);
        }
    }

    pub(crate) fn insert_after(&mut self, anchor: NodeId, node: NodeId) {
        let Some(parent) = self.nodes[anchor.0].parent else {
            return;
        };
        self.detach(node);
        let pos = self.nodes[parent.0]
            .children
            .iter()
            .position(|&c| c == anchor);
        if let Some(idx) = pos {
            self.nodes[node.0].parent = Some(parent);
            self.nodes[parent.0].children.insert(idx + 1, node);
        }
    }

    pub(crate) fn replace_with(&mut self, target: NodeId, replacements: &[NodeId]) {
        let Some(parent) = self.nodes[target.0].parent else {
            return;
        };
        for &rep in replacements {
            if rep != target {
                self.detach(rep);
            }
        }
        let Some(idx) = self.nodes[parent.0]
            .children
            .iter()
            .position(|&c| c == target)
        else {
            return;
        };
        self.nodes[target.0].parent = None;
        self.nodes[parent.0].children.remove(idx);
        for (offset, &rep) in replacements.iter().enumerate() {
            self.nodes[rep.0].parent = Some(parent);
            self.nodes[parent.0].children.insert(idx + offset, rep);
        }
    }

    pub(crate) fn deep_clone(&mut self, id: NodeId) -> NodeId {
        let (kind, children) = {
            let node = &self.nodes[id.0];
            (node.kind.clone(), node.children.clone())
        };
        let cloned_kind = match kind {
            NodeKind::Element(mut data) => {
                data.listeners.clear();
                if let Some(tpl) = data.template_contents {
                    data.template_contents = Some(self.deep_clone(tpl));
                }
                NodeKind::Element(data)
            }
            other => other,
        };
        let is_own = self.own_nodes.contains(&id);
        let new_id = self.alloc(cloned_kind);
        if is_own {
            self.own_nodes.insert(new_id);
        }
        for child in children {
            let cloned_child = self.deep_clone(child);
            self.append_child(new_id, cloned_child);
        }
        new_id
    }

    pub(crate) fn set_attr(&mut self, node: NodeId, name: &str, value: Option<&str>) {
        let NodeKind::Element(ref mut el) = self.nodes[node.0].kind else {
            return;
        };
        let key = name.to_ascii_lowercase();
        if key == "value" {
            el.value_override = value.map(ToOwned::to_owned);
        } else if key == "checked" {
            el.checked_override = Some(value.is_some_and(|v| v != "false"));
        }
        match value {
            Some(val) => {
                if let Some((_, existing)) = el.attrs.iter_mut().find(|(k, _)| k == &key) {
                    *existing = val.to_owned();
                } else {
                    el.attrs.push((key, val.to_owned()));
                }
            }
            None => {
                el.attrs.retain(|(k, _)| k != &key);
            }
        }
    }

    pub(crate) fn get_attr(&self, node: NodeId, name: &str) -> Option<&str> {
        let NodeKind::Element(ref el) = self.nodes[node.0].kind else {
            return None;
        };
        let key = name.to_ascii_lowercase();
        el.attrs
            .iter()
            .find(|(k, _)| k == &key)
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn text_content(&self, node: NodeId, out: &mut String) {
        match &self.nodes[node.0].kind {
            NodeKind::Text(t) => out.push_str(t),
            NodeKind::Comment(_) | NodeKind::Doctype { .. } => {}
            NodeKind::Document | NodeKind::DocumentFragment | NodeKind::Element(_) => {
                for &child in &self.nodes[node.0].children {
                    self.text_content(child, out);
                }
            }
        }
    }

    pub(crate) fn serialize_node(&self, node: NodeId, out: &mut String) {
        match &self.nodes[node.0].kind {
            NodeKind::Document | NodeKind::DocumentFragment => {
                for &child in &self.nodes[node.0].children {
                    self.serialize_node(child, out);
                }
            }
            NodeKind::Doctype { name } => {
                out.push_str("<!DOCTYPE ");
                out.push_str(name);
                out.push('>');
            }
            NodeKind::Text(text) => {
                let is_raw = self.nodes[node.0].parent.is_some_and(|p| {
                    matches!(
                        &self.nodes[p.0].kind,
                        NodeKind::Element(el) if matches!(el.tag.as_str(), "script" | "style")
                    )
                });
                if is_raw {
                    out.push_str(text);
                } else {
                    escape_html_text(text, out);
                }
            }
            NodeKind::Comment(text) => {
                out.push_str("<!--");
                out.push_str(text);
                out.push_str("-->");
            }
            NodeKind::Element(el) => {
                out.push('<');
                out.push_str(&el.tag);
                for (name, value) in &el.attrs {
                    out.push(' ');
                    out.push_str(name);
                    out.push_str("=\"");
                    escape_html_attr(value, out);
                    out.push('"');
                }
                out.push('>');
                if is_void_element(&el.tag) {
                    return;
                }
                if let Some(tpl) = el.template_contents {
                    for &child in &self.nodes[tpl.0].children {
                        self.serialize_node(child, out);
                    }
                } else {
                    for &child in &self.nodes[node.0].children {
                        self.serialize_node(child, out);
                    }
                }
                out.push_str("</");
                out.push_str(&el.tag);
                out.push('>');
            }
        }
    }
}

fn is_void_element(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn escape_html_text(input: &str, out: &mut String) {
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
}

fn escape_html_attr(input: &str, out: &mut String) {
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
}
