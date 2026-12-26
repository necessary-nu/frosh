use std::fmt;

use cssparser::{Parser as CssParser, ParserInput};
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::bloom::BloomFilter;
use selectors::context::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, QuirksMode,
    SelectorCaches,
};
use selectors::matching::{ElementSelectorFlags, matches_selector_list};
use selectors::parser::SelectorList;
use selectors::{Element, OpaqueElement};

use super::selector_types::{
    CssLocalName, CssString, TestPseudoClass, TestPseudoElement, TestSelectorImpl,
    TestSelectorParser,
};
use super::{DomInner, ElementData, NodeId, NodeKind};

#[derive(Clone, Copy)]
struct SelectorElement<'a> {
    inner: &'a DomInner,
    id: NodeId,
}

impl fmt::Debug for SelectorElement<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SelectorElement").field(&self.id).finish()
    }
}

impl<'a> SelectorElement<'a> {
    fn data(&self) -> Option<&'a ElementData> {
        match &self.inner.nodes[self.id.0].kind {
            NodeKind::Element(el) => Some(el),
            _ => None,
        }
    }

    fn is_disabled(&self) -> bool {
        let Some(el) = self.data() else {
            return false;
        };
        if !matches!(
            el.tag.as_str(),
            "button" | "fieldset" | "input" | "optgroup" | "option" | "select" | "textarea"
        ) {
            return false;
        }
        el.attrs
            .iter()
            .find(|(k, _)| k == "disabled")
            .is_some_and(|(_, v)| v != "false")
    }
}

impl Element for SelectorElement<'_> {
    type Impl = TestSelectorImpl;

    fn opaque(&self) -> OpaqueElement {
        OpaqueElement::new(&self.inner.nodes[self.id.0])
    }

    fn parent_element(&self) -> Option<Self> {
        let parent = self.inner.nodes[self.id.0].parent?;
        match self.inner.nodes[parent.0].kind {
            NodeKind::Element(_) => Some(Self {
                inner: self.inner,
                id: parent,
            }),
            _ => None,
        }
    }

    fn parent_node_is_shadow_root(&self) -> bool {
        false
    }

    fn containing_shadow_host(&self) -> Option<Self> {
        None
    }

    fn is_pseudo_element(&self) -> bool {
        false
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        let parent = self.inner.nodes[self.id.0].parent?;
        let siblings = &self.inner.nodes[parent.0].children;
        let idx = siblings.iter().position(|&c| c == self.id)?;
        siblings[..idx].iter().rev().find_map(|&sib| {
            matches!(self.inner.nodes[sib.0].kind, NodeKind::Element(_)).then_some(Self {
                inner: self.inner,
                id: sib,
            })
        })
    }

    fn next_sibling_element(&self) -> Option<Self> {
        let parent = self.inner.nodes[self.id.0].parent?;
        let siblings = &self.inner.nodes[parent.0].children;
        let idx = siblings.iter().position(|&c| c == self.id)?;
        siblings[idx + 1..].iter().find_map(|&sib| {
            matches!(self.inner.nodes[sib.0].kind, NodeKind::Element(_)).then_some(Self {
                inner: self.inner,
                id: sib,
            })
        })
    }

    fn first_element_child(&self) -> Option<Self> {
        self.inner.nodes[self.id.0]
            .children
            .iter()
            .find_map(|&child| {
                matches!(self.inner.nodes[child.0].kind, NodeKind::Element(_)).then_some(Self {
                    inner: self.inner,
                    id: child,
                })
            })
    }

    fn is_html_element_in_html_document(&self) -> bool {
        self.data().is_some_and(|el| el.namespace.is_none())
    }

    fn has_local_name(&self, local_name: &str) -> bool {
        self.data()
            .is_some_and(|el| el.tag.eq_ignore_ascii_case(local_name))
    }

    fn has_namespace(&self, ns: &str) -> bool {
        match self.data().and_then(|el| el.namespace.as_deref()) {
            None => ns.is_empty() || ns == "http://www.w3.org/1999/xhtml",
            Some(actual) => actual == ns,
        }
    }

    fn is_same_type(&self, other: &Self) -> bool {
        match (self.data(), other.data()) {
            (Some(a), Some(b)) => a.tag == b.tag && a.namespace == b.namespace,
            _ => false,
        }
    }

    fn attr_matches(
        &self,
        ns: &NamespaceConstraint<&CssLocalName>,
        local_name: &CssLocalName,
        operation: &AttrSelectorOperation<&CssString>,
    ) -> bool {
        match ns {
            NamespaceConstraint::Specific(url) if !url.0.is_empty() => return false,
            _ => {}
        }
        let Some(el) = self.data() else {
            return false;
        };
        let Some((_, val)) = el
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&local_name.0))
        else {
            return false;
        };
        operation.eval_str(val)
    }

    fn match_non_ts_pseudo_class(
        &self,
        pc: &TestPseudoClass,
        _context: &mut MatchingContext<TestSelectorImpl>,
    ) -> bool {
        match pc {
            TestPseudoClass::Checked => self.data().is_some_and(|el| {
                if let Some(checked) = el.checked_override {
                    return checked;
                }
                el.attrs
                    .iter()
                    .find(|(k, _)| k == "checked" || k == "selected")
                    .is_some_and(|(_, v)| v != "false")
            }),
            TestPseudoClass::Disabled => self.is_disabled(),
            TestPseudoClass::Enabled => {
                self.data().is_some_and(|el| {
                    matches!(
                        el.tag.as_str(),
                        "button"
                            | "fieldset"
                            | "input"
                            | "optgroup"
                            | "option"
                            | "select"
                            | "textarea"
                    )
                }) && !self.is_disabled()
            }
            TestPseudoClass::Focus => self.inner.focused == Some(self.id),
            TestPseudoClass::Link | TestPseudoClass::AnyLink => self.data().is_some_and(|el| {
                matches!(el.tag.as_str(), "a" | "area" | "link")
                    && el.attrs.iter().any(|(k, _)| k == "href")
            }),
        }
    }

    fn match_pseudo_element(
        &self,
        _pe: &TestPseudoElement,
        _context: &mut MatchingContext<TestSelectorImpl>,
    ) -> bool {
        false
    }

    fn apply_selector_flags(&self, _flags: ElementSelectorFlags) {}

    fn is_link(&self) -> bool {
        self.data().is_some_and(|el| {
            matches!(el.tag.as_str(), "a" | "area" | "link")
                && el.attrs.iter().any(|(k, _)| k == "href")
        })
    }

    fn is_html_slot_element(&self) -> bool {
        self.data().is_some_and(|el| el.tag == "slot")
    }

    fn has_id(&self, id: &CssLocalName, case_sensitivity: CaseSensitivity) -> bool {
        self.data().is_some_and(|el| {
            el.attrs
                .iter()
                .find(|(k, _)| k == "id")
                .is_some_and(|(_, v)| case_sensitivity.eq(v.as_bytes(), id.0.as_bytes()))
        })
    }

    fn has_class(&self, name: &CssLocalName, case_sensitivity: CaseSensitivity) -> bool {
        self.data().is_some_and(|el| {
            el.attrs
                .iter()
                .find(|(k, _)| k == "class")
                .is_some_and(|(_, v)| {
                    v.split_ascii_whitespace()
                        .any(|cls| case_sensitivity.eq(cls.as_bytes(), name.0.as_bytes()))
                })
        })
    }

    fn has_custom_state(&self, _name: &CssLocalName) -> bool {
        false
    }

    fn imported_part(&self, _name: &CssLocalName) -> Option<CssLocalName> {
        None
    }

    fn is_part(&self, _name: &CssLocalName) -> bool {
        false
    }

    fn is_empty(&self) -> bool {
        self.inner.nodes[self.id.0].children.iter().all(|&child| {
            match &self.inner.nodes[child.0].kind {
                NodeKind::Element(_) => false,
                NodeKind::Text(t) => t.is_empty(),
                _ => true,
            }
        })
    }

    fn is_root(&self) -> bool {
        self.inner.nodes[self.id.0]
            .parent
            .is_some_and(|p| matches!(self.inner.nodes[p.0].kind, NodeKind::Document))
    }

    fn add_element_unique_hashes(&self, _filter: &mut BloomFilter) -> bool {
        false
    }
}

fn parse_selector_list(selector: &str) -> Result<SelectorList<TestSelectorImpl>, String> {
    let mut input = ParserInput::new(selector);
    let mut parser = CssParser::new(&mut input);
    SelectorList::parse(
        &TestSelectorParser,
        &mut parser,
        selectors::parser::ParseRelative::No,
    )
    .map_err(|err| format!("invalid CSS selector `{selector}`: {err:?}"))
}

pub(crate) fn matches_node(inner: &DomInner, node: NodeId, selector: &str) -> Result<bool, String> {
    if !matches!(inner.nodes[node.0].kind, NodeKind::Element(_)) {
        return Ok(false);
    }
    let list = parse_selector_list(selector)?;
    let mut caches = SelectorCaches::default();
    let mut ctx = MatchingContext::new(
        MatchingMode::Normal,
        None,
        &mut caches,
        QuirksMode::NoQuirks,
        NeedsSelectorFlags::No,
        MatchingForInvalidation::No,
    );
    Ok(matches_selector_list(
        &list,
        &SelectorElement { inner, id: node },
        &mut ctx,
    ))
}

pub(crate) fn query_one(
    inner: &DomInner,
    root: NodeId,
    selector: &str,
) -> Result<Option<NodeId>, String> {
    let list = parse_selector_list(selector)?;
    let mut caches = SelectorCaches::default();
    let mut ctx = MatchingContext::new(
        MatchingMode::Normal,
        None,
        &mut caches,
        QuirksMode::NoQuirks,
        NeedsSelectorFlags::No,
        MatchingForInvalidation::No,
    );
    Ok(walk_find(inner, root, &list, &mut ctx))
}

pub(crate) fn query_all(
    inner: &DomInner,
    root: NodeId,
    selector: &str,
) -> Result<Vec<NodeId>, String> {
    let list = parse_selector_list(selector)?;
    let mut caches = SelectorCaches::default();
    let mut ctx = MatchingContext::new(
        MatchingMode::Normal,
        None,
        &mut caches,
        QuirksMode::NoQuirks,
        NeedsSelectorFlags::No,
        MatchingForInvalidation::No,
    );
    let mut results = Vec::new();
    walk_collect(inner, root, &list, &mut ctx, &mut results);
    Ok(results)
}

fn walk_find(
    inner: &DomInner,
    parent: NodeId,
    list: &SelectorList<TestSelectorImpl>,
    ctx: &mut MatchingContext<TestSelectorImpl>,
) -> Option<NodeId> {
    for &child in &inner.nodes[parent.0].children {
        if matches!(inner.nodes[child.0].kind, NodeKind::Element(_))
            && matches_selector_list(list, &SelectorElement { inner, id: child }, ctx)
        {
            return Some(child);
        }
        if let Some(found) = walk_find(inner, child, list, ctx) {
            return Some(found);
        }
    }
    None
}

fn walk_collect(
    inner: &DomInner,
    parent: NodeId,
    list: &SelectorList<TestSelectorImpl>,
    ctx: &mut MatchingContext<TestSelectorImpl>,
    out: &mut Vec<NodeId>,
) {
    for &child in &inner.nodes[parent.0].children {
        if matches!(inner.nodes[child.0].kind, NodeKind::Element(_))
            && matches_selector_list(list, &SelectorElement { inner, id: child }, ctx)
        {
            out.push(child);
        }
        walk_collect(inner, child, list, ctx, out);
    }
}
