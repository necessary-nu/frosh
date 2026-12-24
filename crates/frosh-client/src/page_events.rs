//! Listens to the window and the document for islands.

use std::any::Any;
use std::cell::RefCell;

use dioxus::html::web::{event_type_matches, virtual_event_from_websys_event};
use frosh_core::page_events::{EventHost, EventSource, PageEvent, PageListener};
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use web_sys::{Element, Event};

#[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
// From the prototypes, because a form named like a member of the document hides it.
const { addEventListener, removeEventListener } = EventTarget.prototype;

export function start_listening(on_window, name, listener) {
    addEventListener.call(on_window ? window : document, name, listener);
}

export function stop_listening(on_window, name, listener) {
    removeEventListener.call(on_window ? window : document, name, listener);
}

export function element_of(event) {
    const { target } = event;
    if (target instanceof Element) return target;
    return Reflect.get(Document.prototype, "documentElement", document);
}
"#)]
extern "C" {
    fn start_listening(on_window: bool, name: &str, listener: &JsValue);
    fn stop_listening(on_window: bool, name: &str, listener: &JsValue);
    fn element_of(event: &Event) -> Element;
}

thread_local! {
    /// The island whose listener runs. It stays when the listener panics.
    static RUNNING: RefCell<Option<(u32, PageListener)>> = const { RefCell::new(None) };
    static PANICKED: RefCell<Vec<PageListener>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct PageEvents {
    pub(crate) mount_id: u32,
}

/// `Fn`, since wasm-bindgen would not call an `FnMut` again after a panic.
struct Listening {
    on_window: bool,
    name: String,
    listener: Closure<dyn Fn(Event)>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        stop_listening(self.on_window, &self.name, self.listener.as_ref());
    }
}

// [spec:frosh:req:islands.page-events]
impl EventHost for PageEvents {
    fn listen(
        &self,
        source: EventSource,
        event: &str,
        listener: PageListener,
    ) -> Option<Box<dyn Any>> {
        let mount_id = self.mount_id;
        let on_window = source == EventSource::Window;
        let name = event.to_owned();
        let on_event = move |raw: Event| {
            // Autofill sends a `keydown` that is no `KeyboardEvent`. To Dioxus,
            // `resize` is an event of its own, of elements.
            if name != "resize" && !event_type_matches(&name, &raw) {
                return;
            }
            let element = element_of(&raw);
            let event = PageEvent::new(virtual_event_from_websys_event(raw.clone(), element));
            let outer = RUNNING.replace(Some((mount_id, listener.clone())));
            listener.call(event.clone());
            RUNNING.replace(outer);
            if event.is_default_prevented() {
                raw.prevent_default();
            }
        };
        let listening = Listening {
            on_window,
            name: event.to_owned(),
            listener: Closure::new(on_event),
        };
        start_listening(on_window, event, listening.listener.as_ref());
        Some(Box::new(listening))
    }
}

/// Call this at each panic. Answers whose listener ran, if one did.
pub(crate) fn end_running_listener() -> Option<(u32, PageListener)> {
    RUNNING.take()
}

/// For the listener of an island that goes on.
pub(crate) fn renew_later(listener: PageListener) {
    PANICKED.with_borrow_mut(|panicked| panicked.push(listener));
}

pub(crate) fn renew_listeners() {
    for listener in PANICKED.take() {
        (listener.renew)();
    }
}
