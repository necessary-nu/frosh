//! Keeps the document's head in step with the `Head`s of mounted islands.
//!
//! Dioxus renders the elements of such a `Head` into a container that is not in
//! the page. Clones of them go into `document.head`, because an element there
//! can be replaced by another island or a navigation at any time, which Dioxus
//! would not expect of its own nodes.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

use dioxus::prelude::MountedData;
use frosh_core::head::{HeadHost, compute_head_dedup_key};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{Element, HtmlHeadElement, MutationObserver, MutationObserverInit};

pub(crate) struct DocumentHead;

// [spec:frosh:req:islands.client-head+1]
impl HeadHost for DocumentHead {
    fn attach(&self, container: &MountedData) -> Option<Box<dyn Any>> {
        let container = container.downcast::<Element>()?.clone();
        let head = web_sys::window()?.document()?.head()?;
        container.remove();
        let mirror = Rc::new(RefCell::new(HeadMirror {
            head,
            container: container.clone(),
            placed: Vec::new(),
        }));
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
        Some(Box::new(AttachedHead {
            mirror,
            observer,
            _on_change: on_change,
        }))
    }
}

struct AttachedHead {
    mirror: Rc<RefCell<HeadMirror>>,
    observer: MutationObserver,
    _on_change: Closure<dyn Fn()>,
}

impl Drop for AttachedHead {
    fn drop(&mut self) {
        self.observer.disconnect();
        self.mirror.borrow_mut().release_all();
    }
}

struct HeadMirror {
    head: HtmlHeadElement,
    container: Element,
    placed: Vec<PlacedElement>,
}

/// An element that an island's `Head` put in the document's head.
struct PlacedElement {
    source: Element,
    key: Option<String>,
    node: Element,
    replaced: Option<Element>,
}

fn dedup_key(element: &Element) -> Option<String> {
    let shallow = element.clone_node().ok()?.dyn_into::<Element>().ok()?;
    compute_head_dedup_key(&shallow.outer_html())
}

/// A nonce belongs to one response, and the browser hides it once it is in the
/// page.
fn is_same_element(a: &Element, b: &Element) -> bool {
    let without_nonce = |element: &Element| {
        let copy = element.clone_node_with_deep(true).ok()?;
        let _ = copy.unchecked_ref::<Element>().remove_attribute("nonce");
        Some(copy)
    };
    without_nonce(a).is_some_and(|a| a.is_equal_node(without_nonce(b).as_ref()))
}

impl HeadMirror {
    fn sync(&mut self) {
        let mut before = std::mem::take(&mut self.placed);
        let sources = self.container.children();
        for source in (0..sources.length()).filter_map(|idx| sources.item(idx)) {
            let key = dedup_key(&source);
            let previous = before.iter().position(|placed| {
                self.holds(&placed.node)
                    && match (&key, &placed.key) {
                        (None, None) => placed.source.is_same_node(Some(&source)),
                        (key, placed) => key == placed,
                    }
            });
            let previous = previous.map(|idx| before.remove(idx));
            if let Some(placed) = self.place(source, key, previous) {
                self.placed.push(placed);
            }
        }
        for placed in before {
            self.release(placed);
        }
    }

    fn place(
        &self,
        source: Element,
        key: Option<String>,
        previous: Option<PlacedElement>,
    ) -> Option<PlacedElement> {
        let was_placed = previous.is_some();
        let (current, replaced) = match previous {
            Some(placed) => (Some(placed.node), placed.replaced),
            None => (self.find_existing(&source, key.as_deref()), None),
        };
        if let Some(current) = &current
            && is_same_element(current, &source)
        {
            return Some(PlacedElement {
                source,
                key,
                node: current.clone(),
                replaced,
            });
        }
        let clone: Element = source.clone_node_with_deep(true).ok()?.unchecked_into();
        let placed = match &current {
            Some(current) => self.head.replace_child(&clone, current),
            None => self.head.append_child(&clone),
        };
        placed.ok()?;
        Some(PlacedElement {
            source,
            key,
            node: clone,
            replaced: if was_placed { replaced } else { current },
        })
    }

    /// What the server or another island has in the head for the same thing.
    /// An element without a key is only that when it is equal in full.
    fn find_existing(&self, source: &Element, key: Option<&str>) -> Option<Element> {
        let children = self.head.children();
        (0..children.length())
            .filter_map(|idx| children.item(idx))
            .find(|child| match key {
                Some(key) => dedup_key(child).as_deref() == Some(key),
                None => {
                    is_same_element(child, source)
                        && !self.placed.iter().any(|placed| placed.node == *child)
                }
            })
    }

    fn holds(&self, element: &Element) -> bool {
        element.parent_node().as_ref() == Some(self.head.as_ref())
    }

    fn release_all(&mut self) {
        for placed in std::mem::take(&mut self.placed) {
            self.release(placed);
        }
    }

    fn release(&self, placed: PlacedElement) {
        if !self.holds(&placed.node) {
            return;
        }
        if let Some(replaced) = &placed.replaced {
            let _ = self.head.replace_child(replaced, &placed.node);
        } else if placed.key.as_deref() != Some("title") {
            placed.node.remove();
        }
    }
}

#[cfg(test)]
mod wasm_tests {
    use std::any::Any;

    use dioxus::html::RenderedElementBacking;
    use dioxus::prelude::MountedData;
    use frosh_core::head::HeadHost;
    use wasm_bindgen_test::wasm_bindgen_test as test;
    use web_sys::Element;

    use super::{DocumentHead, HeadMirror};

    struct Container(Element);

    impl RenderedElementBacking for Container {
        fn as_any(&self) -> &dyn Any {
            &self.0
        }
    }

    // [spec:frosh:req:islands.client-head+1/test]
    #[test]
    fn head_mirror_replaces_updates_and_restores() -> Result<(), String> {
        struct Report {
            placed: String,
            updated: String,
            released: String,
            still_in_page: bool,
        }

        fn produce() -> Report {
            let document = web_sys::window().unwrap().document().unwrap();
            let head = document.head().unwrap();
            head.set_inner_html("<title>Page</title><style>b {}</style>");
            let container = document.create_element("div").unwrap();
            container.set_inner_html(
                "<title>Island</title><style>b {}</style><meta name=\"a\" content=\"1 &gt; 0\">",
            );
            let mut mirror = HeadMirror {
                head: head.clone(),
                container: container.clone(),
                placed: Vec::new(),
            };
            mirror.sync();
            let placed = head.inner_html();
            let title: Element = container.first_element_child().unwrap();
            title.set_text_content(Some("Renamed"));
            mirror.sync();
            let updated = head.inner_html();
            mirror.release_all();

            document.body().unwrap().append_child(&container).unwrap();
            let attached = DocumentHead.attach(&MountedData::new(Container(container.clone())));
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
            if released != "<title>Page</title>" {
                return Err(format!("the page's head was not restored: {released}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
