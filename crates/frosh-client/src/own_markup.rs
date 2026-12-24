//! Tells the markup that the server sent from the same in HTML that an island
//! or another script puts on the page.
//!
//! `js/own_markup.js` does this for the runtime. A page without client
//! navigation or JavaScript islands does not load that one.

use web_sys::{Document, Element, HtmlHeadElement, Node, NodeList};

#[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
const OWN_ELEMENTS = [
    "[data-frosh-island]",
    "[data-frosh-js-island]",
    "[data-frosh-slot-target]",
    "template[data-frosh-client-head]",
    "template[data-frosh-slot]",
].join();

// These read what a node has from the DOM. In the document, `node[name]` may be an
// image, form or frame with that name instead, and in a form a field.
const read = (node, name) => Reflect.get(Object.getPrototypeOf(node), name, node);

export function find_all(root, selector) {
    return read(root, "querySelectorAll").call(root, selector);
}

export function head_of(page) {
    return read(page, "head");
}

export function is_connected(node) {
    return read(node, "isConnected");
}

export function read_attribute(element, name) {
    return read(element, "getAttribute").call(element, name);
}

export function write_attribute(element, name, value) {
    read(element, "setAttribute").call(element, name, value);
}

export function mark_own(root) {
    const own = (window.__froshOwnNodes ??= new WeakSet());
    for (const element of find_all(root, OWN_ELEMENTS)) own.add(element);
    const comments = read(document, "createTreeWalker").call(document, root, NodeFilter.SHOW_COMMENT);
    while (comments.nextNode()) own.add(comments.currentNode);
}

export function mark_page() {
    if (window.__froshOwnNodes?.has(document)) return;
    mark_own(document);
    window.__froshOwnNodes.add(document);
}

export function mark_node(node) {
    window.__froshOwnNodes?.add(node);
}

export function is_own(node) {
    return window.__froshOwnNodes?.has(node) === true;
}
"#)]
// [spec:frosh:req:security.inserted-html+1]
// [spec:frosh:req:partials.form-field-names+2]
extern "C" {
    pub(crate) fn find_all(root: &Node, selector: &str) -> NodeList;
    pub(crate) fn head_of(page: &Document) -> Option<HtmlHeadElement>;
    pub(crate) fn is_connected(node: &Node) -> bool;
    pub(crate) fn read_attribute(element: &Element, name: &str) -> Option<String>;
    pub(crate) fn write_attribute(element: &Element, name: &str, value: &str);
    pub(crate) fn mark_own(root: &Node);
    pub(crate) fn mark_page();
    pub(crate) fn mark_node(node: &Node);
    pub(crate) fn is_own(node: &Node) -> bool;
}

#[cfg(test)]
pub(crate) fn set_server_html(element: &Element, html: &str) {
    element.set_inner_html(html);
    mark_own(element);
}
