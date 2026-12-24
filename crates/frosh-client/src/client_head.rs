//! Keeps the document's head in step with the `Head`s of mounted islands.
//!
//! Dioxus renders the elements of such a `Head` into a container that is not in
//! the page. Clones of them go into `document.head`, because an element there
//! can be replaced by another island or a navigation at any time, which Dioxus
//! would not expect of its own nodes.

use std::any::Any;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use dioxus::prelude::MountedData;
use frosh_core::head::HeadHost;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{
    Element, HtmlCollection, HtmlHeadElement, HtmlTemplateElement, MutationObserver,
    MutationObserverInit,
};

#[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
// From the prototype, because the fields of a form hide what it has from the DOM.
const read = (node, name) => Reflect.get(Object.getPrototypeOf(node), name, node);
const call = (node, name, ...args) => read(node, name).apply(node, args);

// The name under which an element stands in for another. On the server
// `compute_head_dedup_key` in frosh-core gives the same names, and for a
// navigation `computeHeadKey` in js/page_head.js.
export function head_key(element) {
    const attribute = (name) => call(element, "getAttribute", name);
    const lowercase = (name) => attribute(name)?.replace(/[A-Z]/g, (letter) => letter.toLowerCase());
    const tag = read(element, "localName");
    if (tag === "title") return "title";
    const key = attribute("data-frosh-key") || attribute("key");
    if (key) return `key:${key}`;
    const id = attribute("id");
    if (id) return `id:${id}`;
    if (tag === "meta") {
        const kind = ["name", "property", "http-equiv"].find(attribute);
        const value = kind && lowercase(kind);
        // Every policy in the page applies, so one does not stand in for another.
        const is_policy = kind === "http-equiv" && value === "content-security-policy";
        if (kind && !is_policy) return `meta:${kind}:${value}`;
    }
    if (tag === "link" && lowercase("rel") === "canonical") return "link:canonical";
}

export function copy_of(element) {
    return call(element, "cloneNode", true);
}

// A nonce belongs to one response, and the browser hides it once it is in the page.
export function is_same_element(a, b) {
    const [left, right] = [a, b].map((element) => {
        const copy = copy_of(element);
        call(copy, "removeAttribute", "nonce");
        return copy;
    });
    return call(left, "isEqualNode", right);
}

export function has_same_tag(a, b) {
    return read(a, "localName") === read(b, "localName");
}

export function is_child_of(node, parent) {
    return read(node, "parentNode") === parent;
}

// `recordOf` in js/page_head.js tells what these records say. A navigation reads
// and changes them.
const records = () => (window.__froshHeadRecords ??= new WeakMap());

function record_of(node) {
    if (!records().has(node)) {
        const mark = read(node, "previousSibling");
        const is_from_island = mark?.nodeType === 8 && mark.data === "frosh-island-head";
        if (is_from_island) mark.remove();
        records().set(node, { users: 0, awaited: 0, below: is_from_island ? null : node });
    }
    return records().get(node);
}

function skip_unused(node) {
    while (node) {
        const { users, below } = record_of(node);
        if (users > 0 || below === node) return node;
        node = below;
    }
}

export function count_users(node) {
    return record_of(node).users;
}

export function add_user(node) {
    const record = record_of(node);
    if (record.awaited > 0) record.awaited -= 1;
    else record.users += 1;
}

export function remove_user(node) {
    record_of(node).users -= 1;
}

export function find_below(node) {
    return skip_unused(record_of(node).below);
}

// `stopScripts` in js/page_head.js tells why.
export function leave_page(node) {
    const { users, below } = record_of(node);
    const is_gone = users === 0 && below !== node && !read(node, "parentNode");
    if (is_gone && read(node, "localName") === "script") {
        // An image can be `document.implementation`.
        const implementation = Reflect.get(Document.prototype, "implementation", document);
        implementation.createHTMLDocument("").adoptNode(node);
    }
}

export function put_above(node, below) {
    records().set(node, { users: 1, awaited: 0, below: skip_unused(below) ?? null });
}
"#)]
extern "C" {
    // [spec:frosh:req:ssr.head-dedup+1]
    // [spec:frosh:req:partials.form-field-names+2]
    fn head_key(element: &Element) -> Option<String>;
    fn copy_of(element: &Element) -> Element;
    fn is_same_element(a: &Element, b: &Element) -> bool;
    fn has_same_tag(a: &Element, b: &Element) -> bool;
    fn is_child_of(node: &Element, parent: &Element) -> bool;
    fn count_users(node: &Element) -> u32;
    fn add_user(node: &Element);
    fn remove_user(node: &Element);
    fn find_below(node: &Element) -> Option<Element>;
    fn leave_page(node: &Element);
    fn put_above(node: &Element, below: Option<&Element>);
}

/// The head of one island.
#[derive(Default)]
pub(crate) struct DocumentHead {
    attached: RefCell<Vec<Weak<AttachedHead>>>,
}

impl DocumentHead {
    /// Takes the island's elements out of the head. One that was lost to a panic
    /// never does so itself.
    pub(crate) fn release(&self) {
        let attached = self.attached.take();
        for attached in attached.iter().filter_map(Weak::upgrade) {
            attached.release();
        }
    }
}

// [spec:frosh:req:islands.client-head+2]
impl HeadHost for DocumentHead {
    fn attach(&self, container: &MountedData) -> Option<Box<dyn Any>> {
        let container = container.downcast::<Element>()?.clone();
        let head = crate::own_markup::head_of(&web_sys::window()?.document()?)?;
        let template = container.parent_element()?;
        container.remove();
        let mut mirror = HeadMirror {
            head,
            island: template
                .closest("[data-frosh-island]")
                .ok()
                .flatten()
                .unwrap_or_else(|| template.clone()),
            container: container.clone(),
            placed: Vec::new(),
        };
        let template: &HtmlTemplateElement = template.unchecked_ref();
        mirror.claim(&template.content().children());
        let mirror = Rc::new(RefCell::new(mirror));
        let on_change = {
            let mirror = Rc::clone(&mirror);
            Closure::<dyn Fn()>::new(move || mirror.borrow_mut().sync())
        };
        let observer = MutationObserver::new(on_change.as_ref().unchecked_ref()).ok()?;
        let changes = MutationObserverInit::new();
        changes.set_child_list(true);
        changes.set_subtree(true);
        changes.set_attributes(true);
        changes.set_character_data(true);
        observer.observe_with_options(&container, &changes).ok()?;
        let attached = Rc::new(AttachedHead {
            mirror,
            observer,
            _on_change: on_change,
        });
        let mut all = self.attached.borrow_mut();
        all.retain(|attached| attached.strong_count() > 0);
        all.push(Rc::downgrade(&attached));
        Some(Box::new(attached))
    }
}

struct AttachedHead {
    mirror: Rc<RefCell<HeadMirror>>,
    observer: MutationObserver,
    _on_change: Closure<dyn Fn()>,
}

impl AttachedHead {
    fn release(&self) {
        self.observer.disconnect();
        self.mirror.borrow_mut().release_all();
    }
}

impl Drop for AttachedHead {
    fn drop(&mut self) {
        self.release();
    }
}

struct HeadMirror {
    head: HtmlHeadElement,
    island: Element,
    container: Element,
    placed: Vec<PlacedElement>,
}

/// An element that an island's `Head` has in the document's head.
struct PlacedElement {
    /// What it was cloned from, or `None` if the server sent it.
    source: Option<Element>,
    key: Option<String>,
    node: Element,
}

fn list(elements: &HtmlCollection) -> impl Iterator<Item = Element> {
    (0..elements.length()).filter_map(|index| elements.item(index))
}

/// The index of the element that stood for `source` so far.
fn find_previous(before: &[PlacedElement], source: &Element, key: Option<&str>) -> Option<usize> {
    if key.is_some() {
        return before
            .iter()
            .position(|placed| placed.key.as_deref() == key);
    }
    let find = |is_match: &dyn Fn(&PlacedElement) -> bool| {
        before
            .iter()
            .position(|placed| placed.key.is_none() && is_match(placed))
    };
    find(&|placed| placed.source.as_ref() == Some(source))
        .or_else(|| find(&|placed| is_same_element(&placed.node, source)))
        // The browser may have changed what the server rendered.
        .or_else(|| find(&|placed| placed.source.is_none() && has_same_tag(&placed.node, source)))
}

// [spec:frosh:req:islands.client-head+2]
impl HeadMirror {
    /// Takes over the elements that the server put in the head for the island.
    fn claim(&mut self, from_server: &HtmlCollection) {
        for element in list(from_server) {
            let key = head_key(&element);
            if let Some(node) = self.find_equal(&element, key.as_deref()) {
                add_user(&node);
                self.placed.push(PlacedElement {
                    source: None,
                    key,
                    node,
                });
            }
        }
    }

    fn sync(&mut self) {
        let mut before = std::mem::take(&mut self.placed);
        for source in list(&self.container.children()) {
            let key = head_key(&source);
            let previous = find_previous(&before, &source, key.as_deref());
            let previous = previous.map(|index| before.remove(index));
            if let Some(node) = self.place(&source, key.as_deref(), previous) {
                self.placed.push(PlacedElement {
                    source: Some(source),
                    key,
                    node,
                });
            }
        }
        for placed in before {
            self.release(&placed);
        }
    }

    /// Answers the element that has `source` in the head from now on, where
    /// `previous` had it before.
    fn place(
        &self,
        source: &Element,
        key: Option<&str>,
        previous: Option<PlacedElement>,
    ) -> Option<Element> {
        if let Some(previous) = &previous
            && self.holds(&previous.node)
            && is_same_element(&previous.node, source)
        {
            return Some(previous.node.clone());
        }
        if let Some(equal) = self.find_equal(source, key) {
            add_user(&equal);
            if let Some(previous) = &previous {
                self.release(previous);
            }
            return Some(equal);
        }

        let previous = previous.map(|placed| placed.node);
        let current = match key {
            Some(key) => self.find_keyed(key),
            None => previous.clone().filter(|node| self.is_only_ours(node)),
        };
        if let Some(previous) = &previous {
            remove_user(previous);
        }
        let clone = copy_of(source);
        put_above(&clone, current.as_ref());
        match &current {
            Some(current) => self.head.replace_child(&clone, current),
            None => self.head.append_child(&clone),
        }
        .ok()?;
        Some(clone)
    }

    fn find_equal(&self, element: &Element, key: Option<&str>) -> Option<Element> {
        match key {
            Some(key) => self
                .find_keyed(key)
                .filter(|node| is_same_element(node, element)),
            None => list(&self.head.children()).find(|node| is_same_element(node, element)),
        }
    }

    /// A page's own elements come after the shell's, so the last one counts.
    fn find_keyed(&self, key: &str) -> Option<Element> {
        list(&self.head.children())
            .filter(|node| head_key(node).as_deref() == Some(key))
            .last()
    }

    fn holds(&self, element: &Element) -> bool {
        is_child_of(element, &self.head)
    }

    fn is_only_ours(&self, node: &Element) -> bool {
        self.holds(node) && count_users(node) == 1 && find_below(node).is_none()
    }

    // [spec:frosh:req:partials.head-scripts+1]
    fn release_all(&mut self) {
        let is_page_left = !crate::own_markup::is_connected(&self.island);
        for placed in std::mem::take(&mut self.placed) {
            self.release(&placed);
            if is_page_left {
                leave_page(&placed.node);
            }
        }
    }

    fn release(&self, PlacedElement { key, node, .. }: &PlacedElement) {
        remove_user(node);
        if count_users(node) > 0 || !self.holds(node) {
            return;
        }
        match find_below(node) {
            Some(below) if below == *node => {}
            Some(below) => {
                let _ = self.head.replace_child(&below, node);
            }
            // The document keeps the last title it had.
            None if key.as_deref() == Some("title") => {}
            None => {
                let _ = self.head.remove_child(node);
            }
        }
    }
}

#[cfg(test)]
mod wasm_tests {
    use std::any::Any;

    use dioxus::html::RenderedElementBacking;
    use dioxus::prelude::MountedData;
    use frosh_core::head::{HeadHost, compute_head_dedup_key};
    use wasm_bindgen_test::wasm_bindgen_test as test;
    use web_sys::Element;

    use super::{DocumentHead, HeadMirror, head_key, list};
    use crate::own_markup::read_attribute;

    struct Container(Element);

    impl RenderedElementBacking for Container {
        fn as_any(&self) -> &dyn Any {
            &self.0
        }
    }

    fn mirror(html: &str) -> HeadMirror {
        let document = web_sys::window().unwrap().document().unwrap();
        let container = document.create_element("div").unwrap();
        container.set_inner_html(html);
        HeadMirror {
            head: document.head().unwrap(),
            island: document.body().unwrap().into(),
            container,
            placed: Vec::new(),
        }
    }

    // [spec:frosh:req:ssr.head-dedup+1/test]
    // [spec:frosh:req:partials.form-field-names+2/test]
    #[test]
    fn islands_name_head_elements_as_the_server_does() -> Result<(), String> {
        const NAMES: &str = include_str!("../../../js/head_identity.json");
        /// Where a browser and Rust could read or spell something in two ways.
        const UNUSUAL: [&str; 5] = [
            "<meta name='A &#38;lt; &quot;B&quot; &' content=\"x\">",
            "<meta name=\"\" property=\"p\" http-equiv=\"refresh\">",
            "<meta property=\"content-security-policy\">",
            "<link data-frosh-key=\"\" key=\"\" id=\"\" rel=\"CANONICAL\">",
            "<form id=\"f\"><input name=\"getAttribute\"><input name=\"localName\"></form>",
        ];

        struct Report {
            names: Vec<(String, Option<String>, Option<String>)>,
        }

        fn produce() -> Report {
            let document = web_sys::window().unwrap().document().unwrap();
            let name_of = |html: &str| {
                let holder = document.create_element("div").unwrap();
                holder.set_inner_html(html);
                head_key(&holder.first_element_child().unwrap())
            };
            let shared: Vec<(String, Option<String>)> = serde_json::from_str(NAMES).unwrap();
            let unusual = UNUSUAL.map(|html| (html.to_owned(), compute_head_dedup_key(html)));
            let names = shared.into_iter().chain(unusual).map(|(html, name)| {
                let found = name_of(&html);
                (html, name, found)
            });
            Report {
                names: names.collect(),
            }
        }

        fn assert_report(Report { names }: Report) -> Result<(), String> {
            if names.len() < 20 {
                return Err(format!("only {} elements were compared", names.len()));
            }
            for (html, name, found) in names {
                if name != found {
                    return Err(format!("expected {name:?} for {html}, got {found:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.client-head+2/test]
    #[test]
    fn head_mirror_replaces_updates_and_restores() -> Result<(), String> {
        struct Report {
            placed: String,
            updated: String,
            released: String,
            still_in_page: bool,
        }

        fn produce() -> Report {
            let mut mirror = mirror(
                "<title>Island</title><style>b {}</style><meta name=\"a\" content=\"1 &gt; 0\">",
            );
            let (head, container) = (mirror.head.clone(), mirror.container.clone());
            head.set_inner_html("<title>Page</title><style>b {}</style>");
            mirror.sync();
            let placed = head.inner_html();
            let title: Element = container.first_element_child().unwrap();
            title.set_text_content(Some("Renamed"));
            mirror.sync();
            let updated = head.inner_html();
            mirror.release_all();

            let document = web_sys::window().unwrap().document().unwrap();
            let template = document.create_element("template").unwrap();
            template.append_child(&container).unwrap();
            document.body().unwrap().append_child(&template).unwrap();
            let attached =
                DocumentHead::default().attach(&MountedData::new(Container(container.clone())));
            let still_in_page = container.is_connected();
            drop(attached);
            Report {
                placed,
                updated,
                released: head.inner_html(),
                still_in_page,
            }
        }

        fn assert_report(
            Report {
                placed,
                updated,
                released,
                still_in_page,
            }: Report,
        ) -> Result<(), String> {
            if still_in_page {
                return Err("the page would load what the container holds".to_owned());
            }
            let style = "<style>b {}</style>";
            if !placed.starts_with(&format!("<title>Island</title>{style}<meta ")) {
                return Err(format!("the island's head was not placed: {placed}"));
            }
            if !updated.starts_with(&format!("<title>Renamed</title>{style}<meta ")) {
                return Err(format!("the island's title was not updated: {updated}"));
            }
            if released != format!("<title>Page</title>{style}") {
                return Err(format!("the page's head was not restored: {released}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:partials.form-field-names+2/test]
    #[test]
    fn forms_reach_the_head_whatever_their_fields() -> Result<(), String> {
        /// The first is a name that Frosh once gave a property of its own.
        const FIELDS: [&str; 11] = [
            "__froshIslandHead",
            "cloneNode",
            "getAttribute",
            "isEqualNode",
            "localName",
            "nonce",
            "parentNode",
            "previousSibling",
            "remove",
            "removeAttribute",
            "tagName",
        ];

        struct Report {
            shared: Vec<Vec<String>>,
            sent: Vec<Vec<String>>,
        }

        fn form(title: &str) -> String {
            let fields = FIELDS.map(|name| format!("<input name=\"{name}\">"));
            format!("<form title=\"{title}\">{}</form>", fields.concat())
        }

        fn show(mirror: &mut HeadMirror, title: &str) -> Vec<String> {
            mirror.container.set_inner_html(&form(title));
            mirror.sync();
            titles(mirror)
        }

        fn titles(mirror: &HeadMirror) -> Vec<String> {
            let forms = mirror.head.children();
            let titles = list(&forms).map(|form| read_attribute(&form, "title"));
            titles.map(Option::unwrap_or_default).collect()
        }

        fn produce() -> Report {
            let [mut first, mut second, mut third] = [(); 3].map(|()| mirror(""));
            first.head.set_inner_html("");
            let mut shared = vec![
                show(&mut first, "one"),
                show(&mut second, "one"),
                show(&mut first, "two"),
                show(&mut first, "three"),
            ];
            second.release_all();
            shared.push(titles(&first));
            first.release_all();
            shared.push(titles(&first));

            let from_server = mirror(&form("server's"));
            let marked = format!("<!--frosh-island-head-->{}", form("server's"));
            third.head.set_inner_html(&marked);
            third.claim(&from_server.container.children());
            let mut sent = vec![show(&mut third, "browser's")];
            third.release_all();
            sent.push(titles(&third));
            Report { shared, sent }
        }

        fn assert_report(Report { shared, sent }: Report) -> Result<(), String> {
            let wanted: [&[&str]; 6] = [
                &["one"],
                &["one"],
                &["one", "two"],
                &["one", "three"],
                &["three"],
                &[],
            ];
            if shared != wanted {
                return Err(format!("two islands had these forms: {shared:?}"));
            }
            if sent != [&["browser's"][..], &[]] {
                return Err(format!("the server's form did not give way: {sent:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:partials.head-scripts+1/test]
    #[test]
    fn scripts_go_with_an_island_that_is_left() -> Result<(), String> {
        struct Report {
            stopped: Vec<(&'static str, bool)>,
        }

        fn produce() -> Report {
            let document = web_sys::window().unwrap().document().unwrap();
            let head = document.head().unwrap();
            let images = document.create_element("div").unwrap();
            images.set_inner_html("<img name=\"head\"><img name=\"implementation\">");
            document.body().unwrap().append_child(&images).unwrap();
            let script = "<script src=\"data:text/javascript,1\"></script>";
            let new_island = || {
                let island = document.create_element("form").unwrap();
                island.set_attribute("data-frosh-island", "Map").unwrap();
                let field = "<input name=\"isConnected\">";
                island.set_inner_html(&format!("<template>{script}</template>{field}"));
                document.body().unwrap().append_child(&island).unwrap();
                let container = document.create_element("div").unwrap();
                let template = island.first_element_child().unwrap();
                template.append_child(&container).unwrap();
                let attached =
                    DocumentHead::default().attach(&MountedData::new(Container(container)));
                (island, attached.unwrap())
            };
            let is_stopped = |is_page_left: bool, others: usize| {
                head.set_inner_html(&format!("<!--frosh-island-head-->{script}"));
                let mut islands: Vec<_> = (0..=others).map(|_| new_island()).collect();
                let placed = head.first_element_child().unwrap();
                let (island, attached) = islands.remove(0);
                if is_page_left {
                    island.remove();
                }
                drop(attached);
                placed.owner_document().as_ref() != Some(&document)
            };
            let stopped = vec![
                ("left with its page", is_stopped(true, 0)),
                ("taken back on the page", is_stopped(false, 0)),
                ("left, but another island has it", is_stopped(true, 1)),
            ];
            images.remove();
            Report { stopped }
        }

        fn assert_report(Report { stopped }: Report) -> Result<(), String> {
            for (case, is_stopped) in stopped {
                if is_stopped != (case == "left with its page") {
                    return Err(format!("{case}: stopped {is_stopped}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.client-head+2/test]
    #[test]
    fn islands_share_equal_head_elements() -> Result<(), String> {
        struct Report {
            both: String,
            one: String,
            none: String,
        }

        fn produce() -> Report {
            let mut first = mirror("<style>light</style>");
            let mut second = mirror("<style>dark</style>");
            let head = first.head.clone();
            head.set_inner_html("<!--frosh-island-head--><style>light</style>");
            first.claim(&first.container.children());
            first.container.set_inner_html("<style>dark</style>");
            first.sync();
            second.sync();
            let both = head.inner_html();
            first.release_all();
            let one = head.inner_html();
            second.release_all();
            Report {
                both,
                one,
                none: head.inner_html(),
            }
        }

        fn assert_report(Report { both, one, none }: Report) -> Result<(), String> {
            let dark = "<style>dark</style>";
            if (both.as_str(), one.as_str()) != (dark, dark) {
                return Err(format!("two islands have one sheet: {both}, then {one}"));
            }
            if !none.is_empty() {
                return Err(format!("no island is left to have it: {none}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
