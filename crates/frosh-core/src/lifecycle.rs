use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use dioxus::prelude::*;

type CleanupFn = Box<dyn FnOnce()>;

#[derive(Clone, Default)]
pub struct IslandLifecycle {
    cleanups: Rc<RefCell<Vec<CleanupFn>>>,
    is_hydrating: Rc<Cell<bool>>,
    held_signals: Rc<RefCell<HashSet<String>>>,
}

impl IslandLifecycle {
    /// Call this before the island's first render. That render has to repeat
    /// the values in the server's HTML, whatever the signals hold by then.
    pub fn hydrate(vdom: &mut VirtualDom) -> Self {
        let lifecycle = Self::default();
        lifecycle.is_hydrating.set(true);
        vdom.insert_any_root_context(Box::new(lifecycle.clone()));
        let is_hydrating = Rc::clone(&lifecycle.is_hydrating);
        vdom.in_scope(ScopeId::ROOT, || {
            dioxus::dioxus_vdom::queue_effect(move || is_hydrating.set(false));
        });
        lifecycle
    }

    pub(crate) fn is_hydrating(&self) -> bool {
        self.is_hydrating.get()
    }

    pub(crate) fn starts_to_hold(&self, signal_id: &str) -> bool {
        self.held_signals.borrow_mut().insert(signal_id.to_owned())
    }

    pub fn on_unmount(&self, f: impl FnOnce() + 'static) {
        self.cleanups.borrow_mut().push(Box::new(f));
    }

    pub fn teardown(&self) {
        let callbacks = std::mem::take(&mut *self.cleanups.borrow_mut());
        for cb in callbacks {
            cb();
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::{Arc, Mutex};

    use dioxus::prelude::*;

    use super::IslandLifecycle;
    use crate::signal::IslandSignal;
    use crate::signal_hub::{
        subscribe_hub_signal, subscribe_hub_signal_with_id, unsubscribe_hub_signal,
        with_live_signals, write_hub_signal, write_hub_signal_from_external,
    };

    #[test]
    fn lifecycle_teardown_unsubscribes_signal_hub() -> Result<(), String> {
        struct SignalLifecycleReport {
            before_teardown: String,
            after_teardown: String,
            local_events: usize,
            external_events: usize,
        }

        fn produce() -> SignalLifecycleReport {
            with_live_signals(run_page)
        }

        fn run_page() -> SignalLifecycleReport {
            fn bound_island() -> Element {
                let sig = IslandSignal::named("teardown_sig", 1i32);
                let val = sig.bind_signal();
                rsx! { span { "{val}" } }
            }

            let lifecycle = IslandLifecycle::default();
            let mut vdom = VirtualDom::new(bound_island);
            vdom.insert_any_root_context(Box::new(lifecycle.clone()));
            vdom.rebuild_in_place();

            let local_hits = Arc::new(Mutex::new(0usize));
            let local_ref = Arc::clone(&local_hits);
            subscribe_hub_signal("manual_sig", serde_json::json!(0), move |_| {
                *local_ref.lock().unwrap() += 1;
            });
            let ext_hits = Arc::new(Mutex::new(0usize));
            let ext_ref = Arc::clone(&ext_hits);
            let ext_id =
                subscribe_hub_signal_with_id("manual_sig", serde_json::json!(0), move |_| {
                    *ext_ref.lock().unwrap() += 1;
                });

            write_hub_signal("manual_sig", &2i32);
            unsubscribe_hub_signal("manual_sig", ext_id);
            write_hub_signal_from_external("manual_sig", serde_json::json!(3));

            let mut write_and_render = |value: i32| {
                write_hub_signal("teardown_sig", &value);
                vdom.render_immediate(&mut dioxus::dioxus_vdom::NoOpMutations);
                dioxus_ssr::render(&vdom)
            };
            let before_teardown = write_and_render(2);
            lifecycle.teardown();
            let after_teardown = write_and_render(3);

            SignalLifecycleReport {
                before_teardown,
                after_teardown,
                local_events: *local_hits.lock().unwrap(),
                external_events: *ext_hits.lock().unwrap(),
            }
        }

        fn assert_report(
            SignalLifecycleReport {
                before_teardown,
                after_teardown,
                local_events,
                external_events,
            }: SignalLifecycleReport,
        ) -> Result<(), String> {
            if before_teardown != "<span>2</span>" {
                return Err(format!("a live island missed a write: {before_teardown}"));
            }
            if after_teardown != "<span>2</span>" {
                return Err(format!("a removed island took a write: {after_teardown}"));
            }
            if local_events != 2 {
                return Err(format!(
                    "expected 2 local/external events, got {local_events}"
                ));
            }
            if external_events != 1 {
                return Err(format!(
                    "expected 1 event before unsubscribe, got {external_events}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
