//! Tells the markup that the server sent from the same in HTML that an island
//! or another script puts on the page.
//!
//! `js/own_markup.js` does this for the runtime. A page without client
//! navigation or JavaScript islands does not load that one.

use web_sys::Node;

#[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
const OWN_ELEMENTS = [
    "[data-frosh-island]",
    "[data-frosh-js-island]",
    "[data-frosh-slot-target]",
    "template[data-frosh-client-head]",
    "template[data-frosh-slot]",
].join();

export function mark_own(root) {
    const own = (window.__froshOwnNodes ??= new WeakSet());
    for (const element of root.querySelectorAll(OWN_ELEMENTS)) own.add(element);
    const comments = document.createTreeWalker(root, NodeFilter.SHOW_COMMENT);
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
// [spec:frosh:req:security.inserted-html]
extern "C" {
    pub(crate) fn mark_own(root: &Node);
    pub(crate) fn mark_page();
    pub(crate) fn mark_node(node: &Node);
    pub(crate) fn is_own(node: &Node) -> bool;
}

#[cfg(test)]
pub(crate) fn set_server_html(element: &web_sys::Element, html: &str) {
    element.set_inner_html(html);
    mark_own(element);
}
