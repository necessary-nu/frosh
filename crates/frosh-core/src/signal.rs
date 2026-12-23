use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use dioxus::prelude::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::island::FroshPageState;

type SubscriberFn = Rc<dyn Fn(&Value)>;
type ExternalNotifierFn = Rc<dyn Fn(&str, &Value)>;
type CleanupFn = Box<dyn FnOnce()>;

#[derive(Clone, Default)]
pub struct IslandLifecycle {
    cleanups: Rc<RefCell<Vec<CleanupFn>>>,
}

impl IslandLifecycle {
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

struct SignalEntry {
    value: Value,
    /// The value the server last rendered with, while it differs from `value`.
    rendered: Option<Value>,
    subscribers: Vec<(u64, SubscriberFn)>,
}

#[derive(Default)]
struct SignalHub {
    next_sub_id: u64,
    entries: HashMap<String, SignalEntry>,
    external_notifier: Option<ExternalNotifierFn>,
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

fn has_live_signals() -> bool {
    SIGNAL_HUB.with(|cell| cell.borrow().is_some())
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

// [spec:frosh:req:islands.signal-sync]
pub fn seed_signals_from_state(state: &FroshPageState) {
    with_hub(|hub| {
        for (id, val) in &state.signals {
            if let Some(entry) = hub.entries.get_mut(id) {
                // The islands bound to a signal own its value: replacing it
                // behind them would hand the next island a different one.
                entry.rendered = None;
                if entry.subscribers.is_empty() {
                    entry.value = val.clone();
                } else if entry.value != *val {
                    entry.rendered = Some(val.clone());
                }
            } else {
                hub.entries.insert(
                    id.clone(),
                    SignalEntry {
                        value: val.clone(),
                        rendered: None,
                        subscribers: Vec::new(),
                    },
                );
            }
        }
    });
}

// [spec:frosh:req:islands.js-island]
pub fn set_external_signal_notifier<F>(notifier: F)
where
    F: Fn(&str, &Value) + 'static,
{
    with_hub(|hub| hub.external_notifier = Some(Rc::new(notifier)));
}

// [spec:frosh:req:islands.js-island]
pub fn write_hub_signal_from_external(id: &str, json_val: Value) {
    let dispatch: Option<(Vec<SubscriberFn>, Value)> = with_hub(|hub| {
        if let Some(entry) = hub.entries.get_mut(id) {
            if entry.value == json_val {
                return None;
            }
            if entry.subscribers.is_empty() {
                entry.value = json_val;
                return None;
            }
            entry.value = json_val.clone();
            let subs = entry
                .subscribers
                .iter()
                .map(|(_, sub)| Rc::clone(sub))
                .collect();
            Some((subs, json_val))
        } else {
            hub.entries.insert(
                id.to_owned(),
                SignalEntry {
                    value: json_val,
                    rendered: None,
                    subscribers: Vec::new(),
                },
            );
            None
        }
    });
    if let Some((listeners, val)) = dispatch {
        for sub in listeners {
            sub(&val);
        }
    }
}

pub fn read_hub_signal<T: DeserializeOwned>(id: &str) -> Option<T> {
    SIGNAL_HUB.with(|cell| {
        let hub = cell.borrow();
        T::deserialize(&hub.as_ref()?.entries.get(id)?.value).ok()
    })
}

fn read_rendered_signal<T: DeserializeOwned>(id: &str) -> Option<T> {
    SIGNAL_HUB.with(|cell| {
        let hub = cell.borrow();
        T::deserialize(hub.as_ref()?.entries.get(id)?.rendered.as_ref()?).ok()
    })
}

fn write_hub_signal_value(id: &str, json_val: Value) {
    let dispatch: Option<(Vec<SubscriberFn>, Option<ExternalNotifierFn>, Value)> =
        with_hub(|hub| {
            let notifier = hub.external_notifier.clone();
            if let Some(entry) = hub.entries.get_mut(id) {
                if entry.value == json_val {
                    return None;
                }
                if entry.subscribers.is_empty() && notifier.is_none() {
                    entry.value = json_val;
                    return None;
                }
                entry.value = json_val.clone();
                let subs = entry
                    .subscribers
                    .iter()
                    .map(|(_, sub)| Rc::clone(sub))
                    .collect();
                Some((subs, notifier, json_val))
            } else if notifier.is_none() {
                hub.entries.insert(
                    id.to_owned(),
                    SignalEntry {
                        value: json_val,
                        rendered: None,
                        subscribers: Vec::new(),
                    },
                );
                None
            } else {
                hub.entries.insert(
                    id.to_owned(),
                    SignalEntry {
                        value: json_val.clone(),
                        rendered: None,
                        subscribers: Vec::new(),
                    },
                );
                Some((Vec::new(), notifier, json_val))
            }
        });
    if let Some((listeners, notifier, val)) = dispatch {
        for sub in listeners {
            sub(&val);
        }
        if let Some(notify) = notifier {
            notify(id, &val);
        }
    }
}

// [spec:frosh:req:islands.signal-sync]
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
        if let Some(entry) = hub.entries.get_mut(id) {
            entry.subscribers.push((sub_id, Rc::new(listener)));
        } else {
            hub.entries.insert(
                id.to_owned(),
                SignalEntry {
                    value: initial,
                    rendered: None,
                    subscribers: vec![(sub_id, Rc::new(listener))],
                },
            );
        }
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
    rendered: Option<T>,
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
            rendered: None,
        }
    }

    // [spec:frosh:req:islands.signal-isolation]
    pub fn get(&self) -> T {
        read_hub_signal::<T>(&self.id).unwrap_or_else(|| self.initial.clone())
    }

    // [spec:frosh:req:islands.signal-sync]
    pub fn set(&self, value: T) {
        write_hub_signal(&self.id, &value);
    }

    // [spec:frosh:req:islands.signal-sync]
    // [spec:frosh:req:islands.signal-isolation]
    pub fn bind_signal(&self) -> Signal<T> {
        if !has_live_signals() {
            return use_signal(|| self.initial.clone());
        }
        // Hydration takes the server's HTML as it is, so the first render has
        // to repeat the server's value. The live one follows as an update.
        let is_behind = use_hook(|| Rc::new(Cell::new(self.rendered.is_some())));
        let initial = self.rendered.clone().unwrap_or_else(|| self.get());
        let mut sig = use_signal(move || initial);
        let from_hub = use_hook(|| Rc::new(Cell::new(false)));
        let writing_from_effect = use_hook(|| Rc::new(Cell::new(false)));
        let id = self.id.clone();
        let drop_id = self.id.clone();
        let effect_id = self.id.clone();
        let init_json = serde_json::to_value(&self.initial).unwrap_or(Value::Null);
        let sub_from_hub = Rc::clone(&from_hub);
        let sub_writing = Rc::clone(&writing_from_effect);
        let sub_id = use_hook(move || {
            let runtime = dioxus::dioxus_vdom::Runtime::try_current();
            let sub_id = subscribe_hub_signal_with_id(&id, init_json, move |val| {
                if sub_writing.get() {
                    return;
                }
                if let Ok(parsed) = T::deserialize(val) {
                    let apply = || {
                        sub_from_hub.set(true);
                        let mut handle = sig;
                        handle.set(parsed);
                    };
                    if let Some(rt) = &runtime {
                        let _guard = dioxus::dioxus_vdom::RuntimeGuard::new(rt.clone());
                        apply();
                    } else {
                        apply();
                    }
                }
            });
            if let Some(lifecycle) = try_consume_context::<IslandLifecycle>() {
                let teardown_id = id.clone();
                lifecycle.on_unmount(move || unsubscribe_hub_signal(&teardown_id, sub_id));
            }
            sub_id
        });
        use_drop(move || {
            unsubscribe_hub_signal(&drop_id, sub_id);
        });
        use_effect(move || {
            let current_json = {
                let current = sig.read();
                if from_hub.replace(false) {
                    return;
                }
                serde_json::to_value(&*current).ok()
            };
            if is_behind.replace(false)
                && let Some(live) = read_hub_signal::<T>(&effect_id)
            {
                from_hub.set(true);
                sig.set(live);
                return;
            }
            if let Some(json_val) = current_json {
                writing_from_effect.set(true);
                write_hub_signal_value(&effect_id, json_val);
                writing_from_effect.set(false);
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
            rendered: read_rendered_signal(&wire.id),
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

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use std::sync::{Arc, Mutex};

    use dioxus::prelude::*;
    use serde::Deserialize;

    use super::{
        Each, If, IslandLifecycle, IslandSignal, read_hub_signal, seed_signals_from_state,
        set_external_signal_notifier, subscribe_hub_signal, subscribe_hub_signal_with_id,
        unsubscribe_hub_signal, with_hub, with_live_signals, write_hub_signal,
        write_hub_signal_from_external,
    };
    use crate::island::collect_islands;

    // [spec:frosh:def:islands.shared-signal/test]
    // [spec:frosh:req:islands.signal-sync/test]
    #[test]
    fn island_signal_serializes_once_and_syncs_across_subscribers() {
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

        with_live_signals(|| {
            seed_signals_from_state(&collected.state);
            let sig_a: IslandSignal<i32> =
                serde_json::from_value(serde_json::json!({"$frosh_signal": "counter_sig"}))
                    .unwrap();
            let sig_b: IslandSignal<i32> =
                serde_json::from_value(serde_json::json!({"$frosh_signal": "counter_sig"}))
                    .unwrap();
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
        });
    }

    // [spec:frosh:req:islands.signal-sync/test]
    #[test]
    fn late_islands_adopt_the_live_signal_value() -> Result<(), String> {
        struct Report {
            live_after_reseed: i32,
            hydrated: String,
            settled: String,
        }

        #[component]
        fn Late(shared: IslandSignal<i32>) -> Element {
            let value = shared.bind_signal();
            rsx! { "{value}" }
        }

        fn produce() -> Report {
            with_live_signals(run_page)
        }

        fn run_page() -> Report {
            let state = collect_islands(|| {
                let shared = IslandSignal::named("late_shared", 1i32);
                serde_json::to_value(&shared).unwrap().to_string()
            })
            .state;
            seed_signals_from_state(&state);
            subscribe_hub_signal("late_shared", serde_json::json!(1), |_| {});
            write_hub_signal_from_external("late_shared", serde_json::json!(5));

            seed_signals_from_state(&state);
            let wire = serde_json::json!({ "$frosh_signal": "late_shared" });
            let shared = IslandSignal::<i32>::deserialize(wire).unwrap();
            let live_after_reseed = shared.get();
            let mut vdom = VirtualDom::new_with_props(Late, LateProps { shared });
            vdom.rebuild_in_place();
            let hydrated = dioxus_ssr::render(&vdom);
            vdom.process_events();
            vdom.render_immediate(&mut dioxus::dioxus_vdom::NoOpMutations);
            Report {
                live_after_reseed,
                hydrated,
                settled: dioxus_ssr::render(&vdom),
            }
        }

        fn assert_report(
            Report {
                live_after_reseed,
                hydrated,
                settled,
            }: Report,
        ) -> Result<(), String> {
            if live_after_reseed != 5 {
                return Err(format!(
                    "re-seeding replaced a live value: {live_after_reseed}"
                ));
            }
            if hydrated != "1" {
                return Err(format!(
                    "hydration must repeat the server's 1, got {hydrated}"
                ));
            }
            if settled != "5" {
                return Err(format!("the island never adopted the live 5: {settled}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:def:islands.control-flow-helpers/test]
    #[test]
    fn if_and_each_helpers_render_from_island_signals() {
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

    #[test]
    fn lifecycle_teardown_unsubscribes_signal_hub() -> Result<(), String> {
        struct SignalLifecycleReport {
            before_teardown: usize,
            after_teardown: usize,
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

            let count_subscribers = || {
                with_hub(|hub| {
                    hub.entries
                        .get("teardown_sig")
                        .map_or(0, |e| e.subscribers.len())
                })
            };
            let before_teardown = count_subscribers();
            lifecycle.teardown();
            let after_teardown = count_subscribers();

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
            if before_teardown != 1 {
                return Err(format!(
                    "expected 1 subscriber before teardown, got {before_teardown}"
                ));
            }
            if after_teardown != 0 {
                return Err(format!(
                    "expected 0 subscribers after teardown, got {after_teardown}"
                ));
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

    // [spec:frosh:req:islands.signal-isolation/test]
    #[test]
    fn signals_live_only_as_long_as_their_page() -> Result<(), String> {
        struct Report {
            on_server: [i32; 2],
            in_page: [i32; 2],
            after_page: Option<i32>,
        }

        fn set_and_read() -> i32 {
            let visits = IslandSignal::named("visits", 1i32);
            visits.set(visits.get() + 1);
            visits.get()
        }

        fn produce() -> Report {
            Report {
                on_server: [set_and_read(), set_and_read()],
                in_page: with_live_signals(|| [set_and_read(), set_and_read()]),
                after_page: read_hub_signal("visits"),
            }
        }

        fn assert_report(
            Report {
                on_server,
                in_page,
                after_page,
            }: Report,
        ) -> Result<(), String> {
            if on_server != [1, 1] {
                return Err(format!("the server kept a written value: {on_server:?}"));
            }
            if in_page != [2, 3] {
                return Err(format!("a page lost its live value: {in_page:?}"));
            }
            if let Some(value) = after_page {
                return Err(format!("a value outlived its page: {value}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
