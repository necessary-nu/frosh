use std::any::Any;
use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use dioxus::html::PlatformEventData;
use frosh_core::page_events::{EventHost, EventSource, PageEvent, PageListener};

struct RegisteredListener {
    id: u64,
    island_id: u64,
    island_name: String,
    source: EventSource,
    event: String,
    listener: PageListener,
}

/// Shared window/document event bus backing `use_window_event` and
/// `use_document_event` across all islands on a page.
pub(crate) struct PageEventBus {
    next_id: Cell<u64>,
    listeners: RefCell<Vec<RegisteredListener>>,
    errors: Rc<RefCell<Vec<String>>>,
}

impl PageEventBus {
    pub(crate) fn new(errors: Rc<RefCell<Vec<String>>>) -> Self {
        Self {
            next_id: Cell::new(1),
            listeners: RefCell::new(Vec::new()),
            errors,
        }
    }

    pub(crate) fn remove_for_island(&self, island_id: u64) {
        self.listeners
            .borrow_mut()
            .retain(|entry| entry.island_id != island_id);
    }

    pub(crate) fn dispatch(
        &self,
        source: EventSource,
        event_name: &str,
        data: PlatformEventData,
    ) -> bool {
        let targets: Vec<(String, PageListener)> = self
            .listeners
            .borrow()
            .iter()
            .filter(|entry| entry.source == source && entry.event == event_name)
            .map(|entry| (entry.island_name.clone(), entry.listener.clone()))
            .collect();

        let page_event = PageEvent::new(data);
        for (island_name, listener) in targets {
            let result = catch_unwind(AssertUnwindSafe(|| {
                listener.call(page_event.clone());
            }));
            if let Err(payload) = result {
                frosh_core::restore_signals();
                let msg = payload_to_string(payload);
                self.errors.borrow_mut().push(format!(
                    "frosh: island `{island_name}` panicked in {event_name} page listener: {msg}"
                ));
                (listener.renew)();
            }
        }
        page_event.is_default_prevented()
    }
}

struct ListenerGuard {
    id: u64,
    bus: Rc<PageEventBus>,
}

impl Drop for ListenerGuard {
    fn drop(&mut self) {
        self.bus.listeners.borrow_mut().retain(|e| e.id != self.id);
    }
}

/// Per-island `EventHost` injected into each island's Dioxus root context.
pub(crate) struct IslandEventHost {
    island_id: u64,
    island_name: String,
    bus: Rc<PageEventBus>,
}

impl IslandEventHost {
    pub(crate) fn new(island_id: u64, island_name: String, bus: Rc<PageEventBus>) -> Self {
        Self {
            island_id,
            island_name,
            bus,
        }
    }
}

impl EventHost for IslandEventHost {
    fn listen(
        &self,
        source: EventSource,
        event: &str,
        listener: PageListener,
    ) -> Option<Box<dyn Any>> {
        let id = self.bus.next_id.get();
        self.bus.next_id.set(id + 1);
        self.bus.listeners.borrow_mut().push(RegisteredListener {
            id,
            island_id: self.island_id,
            island_name: self.island_name.clone(),
            source,
            event: event.to_owned(),
            listener,
        });
        Some(Box::new(ListenerGuard {
            id,
            bus: Rc::clone(&self.bus),
        }))
    }
}

pub(crate) fn payload_to_string(payload: Box<dyn Any + Send>) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "panic".to_owned())
}
