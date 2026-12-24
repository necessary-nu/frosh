use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use crate::json::Json;
use crate::signal_hub::{SignalHold, forget_signal, hold_private_signal, publish_signal};

/// The id that all clones of a signal handle share.
///
/// A signal that was made in the browser is private while only its handles lead
/// to it. The last one to go takes it out of the hub. That ends when the signal
/// is serialized, for example as part of another signal's value, or when the
/// app asks for its id: JSON or JS may lead to it from then on.
#[derive(Debug)]
pub(crate) struct SignalId {
    name: String,
    is_private: AtomicBool,
    hold: OnceLock<SignalHold>,
}

impl PartialEq for SignalId {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl SignalId {
    pub(crate) fn new(name: String, is_private: bool) -> Arc<Self> {
        Arc::new(Self {
            name,
            is_private: AtomicBool::new(is_private),
            hold: OnceLock::new(),
        })
    }

    pub(crate) fn name(&self) -> &String {
        &self.name
    }

    /// Puts a private signal into the hub, where it stays with its handles.
    /// Returns `false` for a signal that something else has to keep.
    // [spec:frosh:req:islands.signal-lifetime+2]
    pub(crate) fn claim(&self, initial: impl FnOnce() -> Json) -> bool {
        let is_private = self.is_private.load(Ordering::Relaxed);
        if is_private {
            self.hold
                .get_or_init(|| hold_private_signal(&self.name, initial()));
        }
        is_private
    }

    pub(crate) fn publish(&self) -> bool {
        let was_private = self.is_private.swap(false, Ordering::Relaxed);
        if was_private {
            publish_signal(&self.name);
        }
        was_private
    }
}

impl Drop for SignalId {
    fn drop(&mut self) {
        if let Some(hold) = self.hold.take() {
            drop(hold);
            if *self.is_private.get_mut() {
                forget_signal(&self.name);
            }
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use dioxus::prelude::*;
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};

    use crate::json::Json;
    use crate::signal_hub::{
        read_hub_signal, replace_signals_from_state, set_external_signal_notifier,
        subscribe_hub_signal_with_id, unsubscribe_hub_signal, with_live_signals, with_live_values,
        write_hub_signal,
    };
    use crate::{ClientState, IslandLifecycle, IslandSignal};

    type Messages = Rc<RefCell<Vec<(String, Value)>>>;

    fn record_messages_to_js() -> Messages {
        let messages = Messages::default();
        let recorded = Rc::clone(&messages);
        set_external_signal_notifier(move |id, value| {
            recorded
                .borrow_mut()
                .push((id.to_owned(), value.read().unwrap()));
        });
        messages
    }

    // [spec:frosh:req:islands.signal-lifetime+2/test]
    #[test]
    fn remounted_components_take_their_signals_along() -> Result<(), String> {
        struct Report {
            while_mounted: Vec<Option<i32>>,
            after_unmount: Vec<Option<i32>>,
            told_js: Vec<(String, Value)>,
        }

        type Made = Rc<RefCell<Vec<String>>>;

        #[component]
        fn Counter() -> Element {
            let count = use_hook(|| IslandSignal::new(1));
            use_hook(|| {
                consume_context::<Made>()
                    .borrow_mut()
                    .push(count.id.name().clone())
            });
            count.set(2);
            let count = count.bind_signal();
            rsx! { "{count}" }
        }

        fn panel() -> Element {
            let is_open = IslandSignal::named("is_open", false).bind_signal();
            rsx! {
                if is_open() {
                    Counter {}
                }
            }
        }

        fn produce() -> Report {
            with_live_signals(run_page)
        }

        fn run_page() -> Report {
            let messages = record_messages_to_js();
            let made = Made::default();
            let mut vdom = VirtualDom::new(panel);
            let _island = IslandLifecycle::hydrate(&mut vdom);
            vdom.insert_any_root_context(Box::new(Rc::clone(&made)));
            vdom.rebuild_in_place();
            let mut show = |is_open: bool| {
                write_hub_signal("is_open", &is_open);
                vdom.render_immediate(&mut dioxus::dioxus_vdom::NoOpMutations);
                vdom.process_events();
            };
            let read = |id: &String| read_hub_signal(id);
            let while_mounted = (0..3).map(|_| {
                show(true);
                let value = made.borrow().last().and_then(read);
                show(false);
                value
            });
            let while_mounted = while_mounted.collect();
            let after_unmount = made.borrow().iter().map(read).collect();
            let mut told_js = messages.take();
            told_js.retain(|(id, _)| id != "is_open");
            Report {
                while_mounted,
                after_unmount,
                told_js,
            }
        }

        fn assert_report(
            Report {
                while_mounted,
                after_unmount,
                told_js,
            }: Report,
        ) -> Result<(), String> {
            if while_mounted != [Some(2); 3] {
                return Err(format!(
                    "a mounted component lost its signal: {while_mounted:?}"
                ));
            }
            if after_unmount != [None; 3] {
                return Err(format!("the hub gathers signals: {after_unmount:?}"));
            }
            if !told_js.is_empty() {
                return Err(format!("JS cannot use these signals: {told_js:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.signal-lifetime+2/test]
    #[test]
    fn a_signal_stays_while_something_leads_to_it() -> Result<(), String> {
        struct Report {
            through_a_handle: [Option<i32>; 2],
            through_a_listener: [Option<i32>; 2],
            through_a_value: [Option<i32>; 2],
            told_js: Vec<(String, Value)>,
            nested: String,
            is_same_signal: bool,
            for_a_slot: Option<Value>,
        }

        fn navigate() {
            replace_signals_from_state(&Default::default());
        }

        fn made_by_a_component(value: i32) -> IslandSignal<i32> {
            let signal = IslandSignal::new(0);
            signal.set(value);
            signal.clone()
        }

        fn produce() -> Report {
            with_live_signals(run_page)
        }

        fn run_page() -> Report {
            let messages = record_messages_to_js();
            let handle = made_by_a_component(1);
            let handle_id = handle.id.name().clone();
            navigate();
            let with_handle = read_hub_signal(&handle_id);
            drop(handle);

            let heard = made_by_a_component(2);
            let heard_id = heard.id.name().clone();
            let listener = subscribe_hub_signal_with_id("other", Json::default(), move |_| {
                heard.set(3);
            });
            navigate();
            let with_listener = read_hub_signal(&heard_id);
            unsubscribe_hub_signal("other", listener);

            let nested = made_by_a_component(4).id.name().clone();
            let gone = read_hub_signal::<i32>(&nested);
            let handle = made_by_a_component(4);
            let nested = handle.id.name().clone();
            let wire = handle.serialize(serde_json::value::Serializer).unwrap();
            let read_back = IslandSignal::<i32>::deserialize(wire.clone()).unwrap();
            let is_same_signal = read_back.id.eq(&handle.id);
            write_hub_signal("tasks", &[wire]);
            drop((handle, read_back));
            navigate();
            let tasks = ClientState {
                signals: [("tasks".to_owned(), Json::default())].into(),
                ..ClientState::default()
            };
            let for_a_slot = with_live_values(&tasks).signals.remove(&nested);
            let with_value = read_hub_signal(&nested).filter(|_| gone.is_none());
            write_hub_signal("tasks", &json!([]));
            navigate();
            Report {
                through_a_handle: [with_handle, read_hub_signal(&handle_id)],
                through_a_listener: [with_listener, read_hub_signal(&heard_id)],
                through_a_value: [with_value, read_hub_signal(&nested)],
                told_js: messages.take(),
                nested,
                is_same_signal,
                for_a_slot: for_a_slot.map(|value| value.read().unwrap()),
            }
        }

        fn assert_report(
            Report {
                through_a_handle,
                through_a_listener,
                through_a_value,
                told_js,
                nested,
                is_same_signal,
                for_a_slot,
            }: Report,
        ) -> Result<(), String> {
            if through_a_handle != [Some(1), None] {
                return Err(format!(
                    "a handle must keep its signal: {through_a_handle:?}"
                ));
            }
            if through_a_listener != [Some(2), None] {
                return Err(format!("so must one in a listener: {through_a_listener:?}"));
            }
            if through_a_value != [Some(4), None] {
                return Err(format!("so must a signal around it: {through_a_value:?}"));
            }
            if !is_same_signal || for_a_slot != Some(json!(4)) {
                return Err(format!("the reference leads elsewhere: {for_a_slot:?}"));
            }
            let tasks = |value| ("tasks".to_owned(), value);
            let value = (nested.clone(), json!(4));
            let list = tasks(json!([{ "$frosh_signal": nested }]));
            if told_js != [value, list, tasks(json!([]))] {
                return Err(format!(
                    "JS must get the value before the list: {told_js:?}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.signal-lifetime+2/test]
    #[test]
    fn an_island_keeps_signals_whose_id_is_known() -> Result<(), String> {
        struct Report {
            while_mounted: Option<i32>,
            after_unmount: Option<i32>,
            told_js: Vec<(String, Value)>,
            id: String,
        }

        fn produce() -> Report {
            with_live_signals(run_page)
        }

        fn run_page() -> Report {
            let messages = record_messages_to_js();
            let mut vdom = VirtualDom::new(|| rsx! {});
            let island = IslandLifecycle::hydrate(&mut vdom);
            let id = vdom.in_scope(ScopeId::ROOT, || {
                let signal = IslandSignal::new(1);
                signal.set(2);
                signal.id().to_owned()
            });
            replace_signals_from_state(&Default::default());
            write_hub_signal(&id, &3);
            let while_mounted = read_hub_signal(&id);
            island.teardown();
            replace_signals_from_state(&Default::default());
            Report {
                while_mounted,
                after_unmount: read_hub_signal(&id),
                told_js: messages.take(),
                id,
            }
        }

        fn assert_report(
            Report {
                while_mounted,
                after_unmount,
                told_js,
                id,
            }: Report,
        ) -> Result<(), String> {
            if (while_mounted, after_unmount) != (Some(3), None) {
                return Err(format!(
                    "the island must keep it: {while_mounted:?} {after_unmount:?}"
                ));
            }
            if told_js != [(id.clone(), json!(2)), (id, json!(3))] {
                return Err(format!("JS code may have the id by now: {told_js:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
