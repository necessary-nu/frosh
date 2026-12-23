use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::island::FroshPageState;
use crate::signal_ref::{from_wire, to_wire};

type SubscriberFn = Rc<dyn Fn(&Value)>;
type ExternalNotifierFn = Rc<dyn Fn(&str, &Value)>;

struct SignalEntry {
    value: Value,
    /// The value the server last rendered with, while it differs from `value`.
    rendered: Option<Value>,
    /// The `SignalHub::page` the value belongs to.
    page: u32,
    subscribers: Vec<(u64, SubscriberFn)>,
}

#[derive(Default)]
struct SignalHub {
    /// Counts client navigations, because a value left over from an earlier
    /// page must not reach an island of this one.
    page: u32,
    next_sub_id: u64,
    entries: HashMap<String, SignalEntry>,
    external_notifier: Option<ExternalNotifierFn>,
}

impl SignalHub {
    /// Returns the listeners to call if the value changed. They read signals,
    /// so call them outside `with_hub`.
    fn store(&mut self, id: &str, value: &Value) -> Option<Vec<SubscriberFn>> {
        let page = self.page;
        let Some(entry) = self.entries.get_mut(id) else {
            self.insert(id, value.clone());
            return Some(Vec::new());
        };
        entry.page = page;
        if entry.value == *value {
            return None;
        }
        entry.value = value.clone();
        let listeners = entry.subscribers.iter();
        Some(listeners.map(|(_, listener)| Rc::clone(listener)).collect())
    }

    fn insert(&mut self, id: &str, value: Value) -> &mut SignalEntry {
        let entry = SignalEntry {
            value,
            rendered: None,
            page: self.page,
            subscribers: Vec::new(),
        };
        self.entries
            .entry(id.to_owned())
            .insert_entry(entry)
            .into_mut()
    }
}

thread_local! {
    /// The live signals of the page this thread shows. A browser shows one
    /// page. A server thread renders pages for many visitors and has no hub,
    /// so that no value can travel from one visitor's page to another's.
    static SIGNAL_HUB: RefCell<Option<SignalHub>> =
        RefCell::new(crate::IS_BROWSER.then(SignalHub::default));
}

fn with_hub<R: Default>(f: impl FnOnce(&mut SignalHub) -> R) -> R {
    SIGNAL_HUB.with(|cell| cell.borrow_mut().as_mut().map(f).unwrap_or_default())
}

pub(crate) fn has_live_signals() -> bool {
    SIGNAL_HUB.with(|cell| cell.borrow().is_some())
}

pub(crate) fn is_in_hub(id: &str) -> bool {
    SIGNAL_HUB.with(|cell| {
        let hub = cell.borrow();
        hub.as_ref().is_some_and(|hub| hub.entries.contains_key(id))
    })
}

/// Gives `page` live signals, as a browser gives a page, and drops them when
/// it returns. This is for testing client behaviour natively. A response must
/// never be rendered inside it.
#[cfg(not(target_arch = "wasm32"))]
pub fn with_live_signals<R>(page: impl FnOnce() -> R) -> R {
    struct RestoreHub(Option<SignalHub>);
    impl Drop for RestoreHub {
        fn drop(&mut self) {
            SIGNAL_HUB.with(|cell| std::mem::swap(&mut *cell.borrow_mut(), &mut self.0));
        }
    }
    let _outer = RestoreHub(SIGNAL_HUB.replace(Some(SignalHub::default())));
    page()
}

/// Takes the signal values of server HTML that is about to hydrate. A signal
/// that is already live keeps its value: a late part of a page must not undo
/// what the visitor did in the part before it.
// [spec:frosh:req:islands.signal-sync+1]
pub fn seed_signals_from_state(state: &FroshPageState) {
    with_hub(|hub| {
        for (id, val) in &state.signals {
            let mut val = val.clone();
            from_wire(&mut val);
            match hub.entries.get_mut(id) {
                Some(entry) => entry.rendered = (entry.value != val).then_some(val),
                None => {
                    hub.insert(id, val);
                }
            }
        }
    });
}

/// Moves on to the page that a client navigation led to. The values sent with
/// it replace the live ones, in islands that stay as well. Any other signal
/// is live on the new page only if an island is still bound to it.
// [spec:frosh:req:partials.signal-values]
pub fn replace_signals_from_state(state: &FroshPageState) {
    let changed: Vec<_> = with_hub(|hub| {
        hub.page += 1;
        let page = hub.page;
        for entry in hub.entries.values_mut() {
            if !entry.subscribers.is_empty() {
                entry.page = page;
            }
        }
        let values = state.signals.iter();
        values
            .filter_map(|(id, value)| {
                let mut value = value.clone();
                from_wire(&mut value);
                Some((hub.store(id, &value)?, value))
            })
            .collect()
    });
    for (listeners, value) in changed {
        for listener in listeners {
            listener(&value);
        }
    }
}

// [spec:frosh:req:islands.js-island]
pub fn set_external_signal_notifier<F>(notifier: F)
where
    F: Fn(&str, &Value) + 'static,
{
    with_hub(|hub| hub.external_notifier = Some(Rc::new(notifier)));
}

// [spec:frosh:req:islands.js-island]
pub fn write_hub_signal_from_external(id: &str, mut json_val: Value) {
    from_wire(&mut json_val);
    let listeners = with_hub(|hub| hub.store(id, &json_val));
    for listener in listeners.into_iter().flatten() {
        listener(&json_val);
    }
}

pub fn read_hub_signal<T: DeserializeOwned>(id: &str) -> Option<T> {
    SIGNAL_HUB.with(|cell| {
        let hub = cell.borrow();
        T::deserialize(&hub.as_ref()?.entries.get(id)?.value).ok()
    })
}

pub(crate) fn read_rendered_signal<T: DeserializeOwned>(id: &str) -> Option<T> {
    SIGNAL_HUB.with(|cell| {
        let hub = cell.borrow();
        let entry = hub.as_ref()?.entries.get(id)?;
        T::deserialize(entry.rendered.as_ref().unwrap_or(&entry.value)).ok()
    })
}

pub(crate) fn write_hub_signal_value(id: &str, mut json_val: Value) {
    let changed = with_hub(|hub| Some((hub.store(id, &json_val)?, hub.external_notifier.clone())));
    let Some((listeners, notifier)) = changed else {
        return;
    };
    for listener in listeners {
        listener(&json_val);
    }
    if let Some(notify) = notifier {
        to_wire(&mut json_val, &mut |_, initial| Some(initial));
        notify(id, &json_val);
    }
}

/// A signal that was left behind on an earlier page has no live value.
pub(crate) fn live_value_after(id: &str, rendered: &Value) -> Option<Value> {
    with_hub(|hub| {
        let entry = hub.entries.get(id)?;
        let is_ahead = entry.page == hub.page && entry.value != *rendered;
        is_ahead.then(|| entry.value.clone())
    })
}

// [spec:frosh:req:islands.signal-sync+1]
pub fn write_hub_signal<T: Serialize>(id: &str, value: &T) {
    let Ok(json_val) = serde_json::to_value(value) else {
        return;
    };
    write_hub_signal_value(id, json_val);
}

pub fn subscribe_hub_signal<F>(id: &str, initial: Value, listener: F)
where
    F: Fn(&Value) + 'static,
{
    let _ = subscribe_hub_signal_with_id(id, initial, listener);
}

pub fn subscribe_hub_signal_with_id<F>(id: &str, initial: Value, listener: F) -> u64
where
    F: Fn(&Value) + 'static,
{
    with_hub(|hub| {
        hub.next_sub_id = hub.next_sub_id.wrapping_add(1);
        let sub_id = hub.next_sub_id;
        let entry = match hub.entries.get_mut(id) {
            Some(entry) => entry,
            None => hub.insert(id, initial),
        };
        entry.subscribers.push((sub_id, Rc::new(listener)));
        sub_id
    })
}

pub fn unsubscribe_hub_signal(id: &str, sub_id: u64) {
    with_hub(|hub| {
        if let Some(entry) = hub.entries.get_mut(id) {
            entry.subscribers.retain(|(sid, _)| *sid != sub_id);
        }
    });
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde::{Deserialize, Serialize};

    use super::{
        read_hub_signal, seed_signals_from_state, set_external_signal_notifier,
        subscribe_hub_signal, with_live_signals, write_hub_signal, write_hub_signal_from_external,
    };
    use crate::IslandSignal;
    use crate::island::FroshPageState;

    // [spec:frosh:req:islands.signal-references/test]
    #[test]
    fn both_hubs_agree_on_what_is_a_signal() -> Result<(), String> {
        #[derive(Clone, PartialEq, Serialize, Deserialize)]
        struct Task {
            note: serde_json::Value,
            done: IslandSignal<bool>,
        }

        struct Report {
            from_js: serde_json::Value,
            seeded: Vec<serde_json::Value>,
            to_js: Vec<serde_json::Value>,
            in_hub: serde_json::Value,
            forged: Result<IslandSignal<bool>, String>,
        }

        fn produce() -> Report {
            with_live_signals(run_page)
        }

        fn run_page() -> Report {
            let to_js = Arc::new(Mutex::new(Vec::new()));
            let to_js_ref = Arc::clone(&to_js);
            set_external_signal_notifier(move |_, value| {
                to_js_ref.lock().unwrap().push(value.clone());
            });
            let task = serde_json::json!({
                "note": { "$$frosh_signal": "done" },
                "done": { "$frosh_signal": "done" },
            });
            let state = FroshPageState::deserialize(serde_json::json!({
                "signals": { "done": false, "task": task },
            }))
            .unwrap();
            seed_signals_from_state(&state);
            let seeded = read_hub_signal::<Task>("task").unwrap();
            write_hub_signal("task", &seeded);
            let named = IslandSignal::named("done", true);
            let in_hub = named.serialize(serde_json::value::Serializer).unwrap();
            write_hub_signal(
                "tasks",
                &[
                    seeded.clone(),
                    Task {
                        done: IslandSignal::named("new", true),
                        ..seeded.clone()
                    },
                ],
            );
            write_hub_signal_from_external("task", serde_json::json!({ "$$$frosh_signal": 1 }));
            let forged = serde_json::json!({ "$frosh_signal": "done" });
            Report {
                from_js: read_hub_signal("task").unwrap(),
                seeded: vec![seeded.note, serde_json::json!(seeded.done.get())],
                to_js: to_js.lock().unwrap().clone(),
                in_hub,
                forged: IslandSignal::deserialize(forged).map_err(|err| err.to_string()),
            }
        }

        fn assert_report(
            Report {
                from_js,
                seeded,
                to_js,
                in_hub,
                forged,
            }: Report,
        ) -> Result<(), String> {
            let note = serde_json::json!({ "$frosh_signal": "done" });
            if seeded != [note, serde_json::json!(false)] {
                return Err(format!("the page's data or signal changed: {seeded:?}"));
            }
            let note = serde_json::json!({ "$$frosh_signal": "done" });
            let known = serde_json::json!({ "$frosh_signal": "done" });
            let new = serde_json::json!({ "$frosh_signal": "new", "initial": true });
            let tasks = serde_json::json!([
                { "note": note, "done": known },
                { "note": note, "done": new },
            ]);
            if to_js != [tasks] {
                return Err(format!("JS must see what is data: {to_js:?}"));
            }
            if from_js != serde_json::json!({ "$$frosh_signal": 1 }) {
                return Err(format!("JS data changed on its way: {from_js}"));
            }
            if in_hub.get("initial").is_some() {
                return Err(format!("the hub has the value of this signal: {in_hub}"));
            }
            if let Ok(signal) = forged {
                return Err(format!("plain JSON became a signal: {signal:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn write_hub_signal_skips_unchanged_notifications() -> Result<(), String> {
        struct Report {
            after_same_value: [usize; 2],
            after_new_value_twice: [usize; 2],
        }

        fn produce() -> Report {
            with_live_signals(run_page)
        }

        fn run_page() -> Report {
            let sub_hits = Arc::new(Mutex::new(0usize));
            let sub_ref = Arc::clone(&sub_hits);
            let ext_hits = Arc::new(Mutex::new(0usize));
            let ext_ref = Arc::clone(&ext_hits);
            let count_hits = || [*sub_hits.lock().unwrap(), *ext_hits.lock().unwrap()];

            set_external_signal_notifier(move |_, _| {
                *ext_ref.lock().unwrap() += 1;
            });
            subscribe_hub_signal("dedup_sig", serde_json::json!(10), move |_| {
                *sub_ref.lock().unwrap() += 1;
            });

            write_hub_signal("dedup_sig", &10i32);
            let after_same_value = count_hits();
            write_hub_signal("dedup_sig", &11i32);
            write_hub_signal("dedup_sig", &11i32);
            Report {
                after_same_value,
                after_new_value_twice: count_hits(),
            }
        }

        fn assert_report(
            Report {
                after_same_value,
                after_new_value_twice,
            }: Report,
        ) -> Result<(), String> {
            if after_same_value != [0, 0] {
                return Err(format!("an unchanged value notified: {after_same_value:?}"));
            }
            if after_new_value_twice != [1, 1] {
                return Err(format!(
                    "expected one notification each: {after_new_value_twice:?}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
