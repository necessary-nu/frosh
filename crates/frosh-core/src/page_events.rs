use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use dioxus::dioxus_vdom::{Runtime, current_scope_id, schedule_update};
use dioxus::html::PlatformEventData;
use dioxus::prelude::*;

use crate::lifecycle::IslandLifecycle;

type Handler = Box<dyn FnMut(PageEvent)>;

/// What an event happens on, outside any island.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EventSource {
    Window,
    Document,
}

/// Listens to the events of the page. `frosh-client` provides it in the root
/// context of every island.
pub trait EventHost {
    /// Tells `listener` of each `event` until the returned value is dropped.
    fn listen(
        &self,
        source: EventSource,
        event: &str,
        listener: PageListener,
    ) -> Option<Box<dyn Any>>;
}

/// An event of the window or the document.
#[derive(Clone)]
pub struct PageEvent {
    data: Rc<PlatformEventData>,
    is_default_prevented: Rc<Cell<bool>>,
}

impl PageEvent {
    pub fn new(data: PlatformEventData) -> Self {
        Self {
            data: Rc::new(data),
            is_default_prevented: Rc::default(),
        }
    }

    /// What the event says, as the handler of an element gets it. The type has
    /// to fit the event: `event.data::<KeyboardData>()` in one for `keydown`.
    pub fn data<T: for<'a> From<&'a PlatformEventData>>(&self) -> T {
        T::from(&self.data)
    }

    pub fn prevent_default(&self) {
        self.is_default_prevented.set(true);
    }

    pub fn is_default_prevented(&self) -> bool {
        self.is_default_prevented.get()
    }
}

/// The handler that a component has for an event of the page.
#[derive(Clone)]
pub struct PageListener {
    /// Empty while the handler runs, and after it has panicked in the browser.
    handler: Rc<RefCell<Option<Handler>>>,
    runtime: Rc<Runtime>,
    scope: ScopeId,
    /// Call this after the handler has panicked. The next render brings another.
    pub renew: Arc<dyn Fn() + Send + Sync>,
}

impl PageListener {
    pub fn call(&self, event: PageEvent) {
        let handler = self.handler.borrow_mut().take();
        if let Some(mut handler) = handler {
            self.runtime.in_scope(self.scope, || handler(event));
            self.handler.borrow_mut().get_or_insert(handler);
        }
    }
}

/// Calls `handler` for each `event` of the window, such as `"resize"`, while the
/// component is on the page. Nothing happens on the server.
///
/// ```
/// use frosh_core::use_window_event;
/// use dioxus::prelude::*;
///
/// #[component]
/// fn Menu() -> Element {
///     let mut is_open = use_signal(|| true);
///     use_window_event("keydown", move |event| {
///         if event.data::<KeyboardData>().key() == Key::Named(NamedKey::Escape) {
///             is_open.set(false);
///         }
///     });
///     rsx! { if is_open() { "Press Escape to close" } }
/// }
/// ```
pub fn use_window_event(event: &'static str, handler: impl FnMut(PageEvent) + 'static) {
    use_page_event(EventSource::Window, event, handler);
}

/// As [`use_window_event`], for events of the document, such as
/// `"visibilitychange"`.
pub fn use_document_event(event: &'static str, handler: impl FnMut(PageEvent) + 'static) {
    use_page_event(EventSource::Document, event, handler);
}

// [spec:frosh:req:islands.page-events]
fn use_page_event(
    source: EventSource,
    event: &'static str,
    handler: impl FnMut(PageEvent) + 'static,
) {
    let current = use_hook(|| Rc::new(RefCell::new(None::<Handler>)));
    current.replace(Some(Box::new(handler)));
    let island = use_hook(|| try_consume_context::<IslandLifecycle>().unwrap_or_default());
    let cleanup = use_hook(|| Rc::new(Cell::new(None)));

    let (listens_in, started) = (island.clone(), Rc::clone(&cleanup));
    use_effect(move || {
        let Some(host) = try_consume_context::<Rc<dyn EventHost>>() else {
            return;
        };
        let listener = PageListener {
            handler: Rc::clone(&current),
            runtime: Runtime::current(),
            scope: current_scope_id(),
            renew: schedule_update(),
        };
        let listening = host.listen(source, event, listener);
        // An island that is lost is never dropped, but it is unmounted.
        started.set(Some(listens_in.on_unmount(move || drop(listening))));
    });
    use_drop(move || {
        if let Some(cleanup) = cleanup.take() {
            island.clean_up(cleanup);
        }
    });
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::any::Any;
    use std::cell::RefCell;
    use std::rc::Rc;

    use dioxus::dioxus_vdom::NoOpMutations;
    use dioxus::html::PlatformEventData;
    use dioxus::prelude::*;

    use super::{EventHost, EventSource, PageEvent, PageListener};
    use super::{use_document_event, use_window_event};
    use crate::lifecycle::IslandLifecycle;

    /// Stands for the browser.
    #[derive(Clone, Default)]
    struct Page(Rc<RefCell<Vec<(EventSource, String, PageListener)>>>);

    struct Listening(Page, usize);

    impl Drop for Listening {
        fn drop(&mut self) {
            self.0.0.borrow_mut().remove(self.1);
        }
    }

    impl EventHost for Page {
        fn listen(
            &self,
            source: EventSource,
            event: &str,
            listener: PageListener,
        ) -> Option<Box<dyn Any>> {
            let mut listeners = self.0.borrow_mut();
            listeners.push((source, event.to_owned(), listener));
            Some(Box::new(Listening(self.clone(), listeners.len() - 1)))
        }
    }

    impl Page {
        /// Answers how many listeners there were, and whether one prevented it.
        fn send(&self, source: EventSource, name: &str) -> (usize, bool) {
            let listeners = self.0.borrow().clone();
            let wanted = listeners
                .iter()
                .filter(|(on, event, _)| *on == source && event == name);
            let event = PageEvent::new(PlatformEventData::new(Box::new(())));
            let told = wanted.map(|(_, _, listener)| listener.call(event.clone()));
            (told.count(), event.is_default_prevented())
        }
    }

    // [spec:frosh:req:islands.page-events/test]
    #[test]
    fn listeners_live_as_long_as_their_component() -> Result<(), String> {
        struct Report {
            on_the_server: String,
            shown: Vec<String>,
            told: Vec<(usize, bool)>,
            left_after_unmount: usize,
        }

        #[component]
        fn Resized(times: Signal<i32>) -> Element {
            let seen = times();
            // Each render brings a handler that has what the render saw.
            use_window_event("resize", move |event| {
                times.set(seen + 1);
                event.prevent_default();
            });
            rsx! { "{seen}" }
        }

        fn island() -> Element {
            let times = use_signal(|| 0);
            let mut is_shown = use_signal(|| true);
            use_document_event("visibilitychange", move |_| is_shown.toggle());
            rsx! {
                if is_shown() {
                    Resized { times }
                } else {
                    "hidden"
                }
            }
        }

        fn produce() -> Report {
            let mut dom = VirtualDom::new(island);
            dom.rebuild_in_place();
            let on_the_server = dioxus_ssr::render(&dom);

            let page = Page::default();
            let mut dom = VirtualDom::new(island);
            let lifecycle = IslandLifecycle::hydrate(&mut dom);
            dom.insert_any_root_context(Box::new(Rc::new(page.clone()) as Rc<dyn EventHost>));
            dom.rebuild_in_place();
            let mut settle = || {
                for _ in 0..2 {
                    dom.process_events();
                    dom.render_immediate(&mut NoOpMutations);
                }
                dioxus_ssr::render(&dom)
            };
            settle();
            let events = [
                (EventSource::Window, "resize"),
                (EventSource::Window, "resize"),
                (EventSource::Document, "visibilitychange"),
                (EventSource::Window, "resize"),
            ];
            let (told, shown) = events
                .into_iter()
                .map(|(source, name)| (page.send(source, name), settle()))
                .unzip();
            lifecycle.teardown();
            Report {
                on_the_server,
                shown,
                told,
                left_after_unmount: page.0.borrow().len(),
            }
        }

        fn assert_report(
            Report {
                on_the_server,
                shown,
                told,
                left_after_unmount,
            }: Report,
        ) -> Result<(), String> {
            if on_the_server != "0" {
                return Err(format!("the server shows {on_the_server}"));
            }
            if shown != ["1", "2", "hidden", "hidden"] {
                return Err(format!("the island shows {shown:?}"));
            }
            if told != [(1, true), (1, true), (1, false), (0, false)] {
                return Err(format!("unexpected listeners: {told:?}"));
            }
            if left_after_unmount != 0 {
                return Err(format!("{left_after_unmount} outlive the island"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
