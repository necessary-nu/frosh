use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use dioxus::prelude::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::island::FroshPageState;

type SubscriberFn = Rc<dyn Fn(&Value)>;
type ExternalNotifierFn = Rc<dyn Fn(&str, &Value)>;

struct SignalEntry {
    value: Value,
    subscribers: Vec<SubscriberFn>,
}

#[derive(Default)]
struct SignalHub {
    entries: HashMap<String, SignalEntry>,
    external_notifier: Option<ExternalNotifierFn>,
}

thread_local! {
    static SIGNAL_HUB: RefCell<SignalHub> = RefCell::new(SignalHub::default());
}

// [spec:frosh:req:islands.signal-sync]
pub fn seed_signals_from_state(state: &FroshPageState) {
    SIGNAL_HUB.with(|cell| {
        let mut hub = cell.borrow_mut();
        for (id, val) in &state.signals {
            hub.entries
                .entry(id.clone())
                .and_modify(|e| e.value = val.clone())
                .or_insert_with(|| SignalEntry {
                    value: val.clone(),
                    subscribers: Vec::new(),
                });
        }
    });
}

pub fn clear_signal_hub() {
    SIGNAL_HUB.with(|cell| {
        let mut hub = cell.borrow_mut();
        hub.entries.clear();
        hub.external_notifier = None;
    });
}

// [spec:frosh:req:islands.js-island]
pub fn set_external_signal_notifier<F>(notifier: F)
where
    F: Fn(&str, &Value) + 'static,
{
    SIGNAL_HUB.with(|cell| {
        cell.borrow_mut().external_notifier = Some(Rc::new(notifier));
    });
}

// [spec:frosh:req:islands.js-island]
pub fn write_hub_signal_from_external(id: &str, json_val: Value) {
    let listeners: Vec<SubscriberFn> = SIGNAL_HUB.with(|cell| {
        let mut hub = cell.borrow_mut();
        let entry = hub
            .entries
            .entry(id.to_owned())
            .or_insert_with(|| SignalEntry {
                value: json_val.clone(),
                subscribers: Vec::new(),
            });
        if entry.value == json_val {
            return Vec::new();
        }
        entry.value = json_val.clone();
        entry.subscribers.clone()
    });
    for sub in listeners {
        sub(&json_val);
    }
}

pub fn read_hub_signal<T: DeserializeOwned>(id: &str) -> Option<T> {
    SIGNAL_HUB.with(|cell| {
        cell.borrow()
            .entries
            .get(id)
            .and_then(|entry| serde_json::from_value(entry.value.clone()).ok())
    })
}

fn read_hub_raw(id: &str) -> Option<Value> {
    SIGNAL_HUB.with(|cell| cell.borrow().entries.get(id).map(|e| e.value.clone()))
}

// [spec:frosh:req:islands.signal-sync]
pub fn write_hub_signal<T: Serialize>(id: &str, value: &T) {
    let Ok(json_val) = serde_json::to_value(value) else {
        return;
    };
    let (listeners, notifier): (Vec<SubscriberFn>, Option<ExternalNotifierFn>) =
        SIGNAL_HUB.with(|cell| {
            let mut hub = cell.borrow_mut();
            let notifier = hub.external_notifier.clone();
            let entry = hub
                .entries
                .entry(id.to_owned())
                .or_insert_with(|| SignalEntry {
                    value: json_val.clone(),
                    subscribers: Vec::new(),
                });
            entry.value = json_val.clone();
            (entry.subscribers.clone(), notifier)
        });
    for sub in listeners {
        sub(&json_val);
    }
    if let Some(notify) = notifier {
        notify(id, &json_val);
    }
}

pub fn subscribe_hub_signal<F>(id: &str, initial: Value, listener: F)
where
    F: Fn(&Value) + 'static,
{
    SIGNAL_HUB.with(|cell| {
        let mut hub = cell.borrow_mut();
        let entry = hub
            .entries
            .entry(id.to_owned())
            .or_insert_with(|| SignalEntry {
                value: initial,
                subscribers: Vec::new(),
            });
        entry.subscribers.push(Rc::new(listener));
    });
}

#[derive(Serialize, Deserialize)]
struct SignalWireRef {
    #[serde(rename = "$frosh_signal")]
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    initial: Option<Value>,
}

// [spec:frosh:def:islands.shared-signal]
#[derive(Clone, Debug, PartialEq)]
pub struct IslandSignal<T> {
    id: String,
    initial: T,
}

impl<T> IslandSignal<T> {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn initial(&self) -> &T {
        &self.initial
    }
}

impl<T: Clone + Serialize + DeserializeOwned + 'static> IslandSignal<T> {
    pub fn new(initial: T) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let id = crate::island::next_signal_id();
        #[cfg(target_arch = "wasm32")]
        let id = {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static CLIENT_ID: AtomicUsize = AtomicUsize::new(0);
            format!("sig_c_{}", CLIENT_ID.fetch_add(1, Ordering::Relaxed))
        };
        Self::named(id, initial)
    }

    pub fn named(id: impl Into<String>, initial: T) -> Self {
        Self {
            id: id.into(),
            initial,
        }
    }

    pub fn get(&self) -> T {
        read_hub_signal::<T>(&self.id).unwrap_or_else(|| self.initial.clone())
    }

    // [spec:frosh:req:islands.signal-sync]
    pub fn set(&self, value: T) {
        write_hub_signal(&self.id, &value);
    }

    pub fn bind_signal(&self) -> Signal<T> {
        let initial = self.get();
        let sig = use_signal(move || initial);
        let id = self.id.clone();
        let effect_id = self.id.clone();
        let init_json = serde_json::to_value(&self.initial).unwrap_or(Value::Null);
        use_hook(move || {
            let runtime = dioxus::dioxus_core::Runtime::try_current();
            subscribe_hub_signal(&id, init_json, move |val| {
                if let Ok(parsed) = serde_json::from_value::<T>(val.clone()) {
                    let apply = || {
                        let current_json = serde_json::to_value(&*sig.peek()).ok();
                        if current_json.as_ref() != Some(val) {
                            let mut handle = sig;
                            handle.set(parsed);
                        }
                    };
                    if let Some(rt) = &runtime {
                        let _guard = dioxus::dioxus_core::RuntimeGuard::new(rt.clone());
                        apply();
                    } else {
                        apply();
                    }
                }
            });
        });
        use_effect(move || {
            let current = sig.read().clone();
            if let Ok(json_val) = serde_json::to_value(&current)
                && read_hub_raw(&effect_id).as_ref() != Some(&json_val)
            {
                write_hub_signal(&effect_id, &current);
            }
        });
        sig
    }
}

// [spec:frosh:req:islands.signal-sync]
impl<T: Serialize> Serialize for IslandSignal<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Ok(val) = serde_json::to_value(&self.initial) {
                crate::island::register_signal_value(self.id.clone(), val);
            }
        }
        SignalWireRef {
            id: self.id.clone(),
            initial: None,
        }
        .serialize(serializer)
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for IslandSignal<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = SignalWireRef::deserialize(deserializer)?;
        let initial = if let Some(val) = read_hub_signal::<T>(&wire.id) {
            val
        } else if let Some(inline) = wire.initial {
            serde_json::from_value(inline).map_err(serde::de::Error::custom)?
        } else {
            return Err(serde::de::Error::custom(format!(
                "missing signal `{}` in __FROSH_STATE__.signals",
                wire.id
            )));
        };
        Ok(Self {
            id: wire.id,
            initial,
        })
    }
}

// [spec:frosh:def:islands.control-flow-helpers]
#[component]
pub fn If(
    when: IslandSignal<bool>,
    children: Element,
    #[props(optional)] fallback: Option<Element>,
) -> Element {
    let active = when.bind_signal();
    if *active.read() {
        children
    } else if let Some(fb) = fallback {
        fb
    } else {
        rsx! {}
    }
}

// [spec:frosh:def:islands.control-flow-helpers]
#[component]
pub fn Each<T: Clone + PartialEq + Serialize + DeserializeOwned + 'static>(
    items: IslandSignal<Vec<T>>,
    render: Callback<T, Element>,
) -> Element {
    let list = items.bind_signal();
    let current = list.read().clone();
    rsx! {
        for item in current {
            {render.call(item)}
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::{Arc, Mutex};

    use dioxus::prelude::*;

    use super::{
        Each, If, IslandSignal, clear_signal_hub, seed_signals_from_state, subscribe_hub_signal,
    };
    use crate::island::collect_islands;

    // [spec:frosh:def:islands.shared-signal/test]
    // [spec:frosh:req:islands.signal-sync/test]
    #[test]
    fn island_signal_serializes_once_and_syncs_across_subscribers() {
        clear_signal_hub();
        let collected = collect_islands(|| {
            let sig = IslandSignal::named("counter_sig", 10i32);
            let ref_a = serde_json::to_value(&sig).unwrap();
            let ref_b = serde_json::to_value(&sig).unwrap();
            assert_eq!(ref_a["$frosh_signal"], "counter_sig");
            assert_eq!(ref_b["$frosh_signal"], "counter_sig");
            String::new()
        });

        assert_eq!(collected.state.signals.len(), 1);
        assert_eq!(collected.state.signals["counter_sig"], 10);

        seed_signals_from_state(&collected.state);
        let sig_a: IslandSignal<i32> =
            serde_json::from_value(serde_json::json!({"$frosh_signal": "counter_sig"})).unwrap();
        let sig_b: IslandSignal<i32> =
            serde_json::from_value(serde_json::json!({"$frosh_signal": "counter_sig"})).unwrap();
        assert_eq!(sig_a.get(), 10);
        assert_eq!(sig_b.get(), 10);

        let seen = Arc::new(Mutex::new(Vec::<i64>::new()));
        let seen_clone = Arc::clone(&seen);
        subscribe_hub_signal("counter_sig", serde_json::json!(10), move |val| {
            seen_clone
                .lock()
                .unwrap()
                .push(val.as_i64().unwrap_or_default());
        });

        sig_a.set(42);
        assert_eq!(sig_b.get(), 42);
        assert_eq!(*seen.lock().unwrap(), vec![42]);
    }

    // [spec:frosh:def:islands.control-flow-helpers/test]
    #[test]
    fn if_and_each_helpers_render_from_island_signals() {
        clear_signal_hub();

        fn demo() -> Element {
            let flag = IslandSignal::named("show_banner", true);
            let list = IslandSignal::named("tags", vec!["rust".to_owned(), "poem".to_owned()]);
            rsx! {
                div {
                    If {
                        when: flag,
                        fallback: rsx! { span { "hidden" } },
                        p { "visible" }
                    }
                    ul {
                        Each {
                            items: list,
                            render: move |tag: String| rsx! { li { "{tag}" } },
                        }
                    }
                }
            }
        }

        let mut vdom = VirtualDom::new(demo);
        vdom.rebuild_in_place();
        let html = dioxus_ssr::render(&vdom);
        assert!(html.contains("<p>visible</p>"));
        assert!(!html.contains("hidden"));
        assert!(html.contains("<li>rust</li>"));
        assert!(html.contains("<li>poem</li>"));
    }
}
