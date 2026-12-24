use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use dioxus::prelude::*;

use crate::signal_hub::SignalHold;

type CleanupFn = Box<dyn FnOnce()>;

#[derive(Clone, Default)]
pub struct IslandLifecycle {
    cleanups: Rc<RefCell<BTreeMap<u64, CleanupFn>>>,
    next_cleanup: Rc<Cell<u64>>,
    is_hydrating: Rc<Cell<bool>>,
    pub(crate) held_signals: Rc<RefCell<HashMap<String, SignalHold>>>,
}

impl IslandLifecycle {
    /// Call this before the island's first render. That render has to repeat
    /// the values in the server's HTML, whatever the signals hold by then.
    pub fn hydrate(vdom: &mut VirtualDom) -> Self {
        let lifecycle = Self::start(vdom);
        lifecycle.is_hydrating.set(true);
        let is_hydrating = Rc::clone(&lifecycle.is_hydrating);
        vdom.in_scope(ScopeId::ROOT, || {
            dioxus::dioxus_vdom::queue_effect(move || is_hydrating.set(false));
        });
        lifecycle
    }

    /// For an island whose first render makes its elements.
    pub fn start(vdom: &mut VirtualDom) -> Self {
        let lifecycle = Self::default();
        vdom.insert_any_root_context(Box::new(lifecycle.clone()));
        lifecycle
    }

    pub(crate) fn is_hydrating(&self) -> bool {
        self.is_hydrating.get()
    }

    /// For the signals of props that the island has no more. A component that
    /// is still bound to one keeps it.
    // [spec:frosh:req:islands.signal-lifetime+2]
    pub fn let_go_of<'a>(&self, signal_ids: impl IntoIterator<Item = &'a String>) {
        let mut held = self.held_signals.borrow_mut();
        for id in signal_ids {
            held.remove(id);
        }
    }

    /// A component that can go before its island must pass the returned id to
    /// `clean_up`, or the island gathers a cleanup each time it is mounted.
    pub fn on_unmount(&self, f: impl FnOnce() + 'static) -> u64 {
        let id = self.next_cleanup.get();
        self.next_cleanup.set(id + 1);
        self.cleanups.borrow_mut().insert(id, Box::new(f));
        id
    }

    pub(crate) fn clean_up(&self, id: u64) {
        let cleanup = self.cleanups.borrow_mut().remove(&id);
        if let Some(cleanup) = cleanup {
            cleanup();
        }
    }

    pub fn teardown(&self) {
        let cleanups = std::mem::take(&mut *self.cleanups.borrow_mut());
        for cleanup in cleanups.into_values() {
            cleanup();
        }
        self.held_signals.take();
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::{Arc, Mutex};

    use dioxus::prelude::*;

    use super::IslandLifecycle;
    use crate::json::Json;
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
            subscribe_hub_signal("manual_sig", Json::default(), move |_| {
                *local_ref.lock().unwrap() += 1;
            });
            let ext_hits = Arc::new(Mutex::new(0usize));
            let ext_ref = Arc::clone(&ext_hits);
            let ext_id = subscribe_hub_signal_with_id("manual_sig", Json::default(), move |_| {
                *ext_ref.lock().unwrap() += 1;
            });

            write_hub_signal("manual_sig", &2i32);
            unsubscribe_hub_signal("manual_sig", ext_id);
            write_hub_signal_from_external("manual_sig", Json::of(&3).unwrap().as_ref());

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

    #[test]
    fn remounted_components_leave_no_cleanups_behind() -> Result<(), String> {
        struct Report {
            cleanups: Vec<usize>,
            reopened: String,
            after_teardown: String,
        }

        #[component]
        fn Reader() -> Element {
            let count = IslandSignal::named("count", 1).bind_signal();
            rsx! { "{count}" }
        }

        fn panel() -> Element {
            let is_open = IslandSignal::named("is_open", true).bind_signal();
            rsx! {
                if is_open() {
                    Reader {}
                }
            }
        }

        fn produce() -> Report {
            with_live_signals(run_page)
        }

        fn run_page() -> Report {
            let mut vdom = VirtualDom::new(panel);
            let island = IslandLifecycle::hydrate(&mut vdom);
            vdom.rebuild_in_place();
            let mut write_and_render = |id: &str, value: serde_json::Value| {
                write_hub_signal(id, &value);
                vdom.render_immediate(&mut dioxus::dioxus_vdom::NoOpMutations);
                dioxus_ssr::render(&vdom)
            };
            let cleanups = (0..3).map(|_| {
                write_and_render("is_open", false.into());
                write_and_render("is_open", true.into());
                island.cleanups.borrow().len()
            });
            let cleanups = cleanups.collect();
            let reopened = write_and_render("count", 2.into());
            island.teardown();
            Report {
                cleanups,
                reopened,
                after_teardown: write_and_render("count", 3.into()),
            }
        }

        fn assert_report(
            Report {
                cleanups,
                reopened,
                after_teardown,
            }: Report,
        ) -> Result<(), String> {
            if cleanups[0] != cleanups[2] {
                return Err(format!("the island gathers cleanups: {cleanups:?}"));
            }
            if [reopened.as_str(), &after_teardown] != ["2", "2"] {
                return Err(format!(
                    "expected one write to arrive: {reopened} {after_teardown}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
