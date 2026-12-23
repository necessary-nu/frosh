use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use dioxus::prelude::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::island::FroshPageState;
use crate::lifecycle::IslandLifecycle;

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

/// Takes the signal values of server HTML that is about to hydrate. A signal
/// that is already live keeps its value: a late part of a page must not undo
/// what the visitor did in the part before it.
// [spec:frosh:req:islands.signal-sync+1]
pub fn seed_signals_from_state(state: &FroshPageState) {
    with_hub(|hub| {
        for (id, val) in &state.signals {
            match hub.entries.get_mut(id) {
                Some(entry) => entry.rendered = (entry.value != *val).then(|| val.clone()),
                None => {
                    hub.insert(id, val.clone());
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
            .filter_map(|(id, value)| Some((hub.store(id, value)?, value)))
            .collect()
    });
    for (listeners, value) in changed {
        for listener in listeners {
            listener(value);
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
pub fn write_hub_signal_from_external(id: &str, json_val: Value) {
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

fn read_rendered_signal<T: DeserializeOwned>(id: &str) -> Option<T> {
    SIGNAL_HUB.with(|cell| {
        let hub = cell.borrow();
        let entry = hub.as_ref()?.entries.get(id)?;
        T::deserialize(entry.rendered.as_ref().unwrap_or(&entry.value)).ok()
    })
}

fn write_hub_signal_value(id: &str, json_val: Value) {
    let changed = with_hub(|hub| Some((hub.store(id, &json_val)?, hub.external_notifier.clone())));
    let Some((listeners, notifier)) = changed else {
        return;
    };
    for listener in listeners {
        listener(&json_val);
    }
    if let Some(notify) = notifier {
        notify(id, &json_val);
    }
}

/// A signal that was left behind on an earlier page has no live value.
fn live_value_after(id: &str, rendered: &Value) -> Option<Value> {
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
pub(crate) fn count_subscribers(id: &str) -> usize {
    with_hub(|hub| {
        hub.entries
            .get(id)
            .map_or(0, |entry| entry.subscribers.len())
    })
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

    // [spec:frosh:req:islands.signal-isolation]
    pub fn get(&self) -> T {
        read_hub_signal::<T>(&self.id).unwrap_or_else(|| self.initial.clone())
    }

    // [spec:frosh:req:islands.signal-sync+1]
    pub fn set(&self, value: T) {
        write_hub_signal(&self.id, &value);
    }

    // [spec:frosh:req:islands.signal-sync+1]
    // [spec:frosh:req:islands.signal-isolation]
    pub fn bind_signal(&self) -> Signal<T> {
        if !has_live_signals() {
            return use_signal(|| self.initial.clone());
        }
        // Hydration takes the server's HTML as it is, so the first render has
        // to repeat the server's value. The live one follows as an update.
        let is_hydrating = use_hook(|| {
            let lifecycle = try_consume_context::<IslandLifecycle>();
            Rc::new(Cell::new(lifecycle.is_some_and(|l| l.is_hydrating())))
        });
        let mut sig = use_signal(|| {
            if is_hydrating.get() {
                self.initial.clone()
            } else {
                self.get()
            }
        });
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
                    is_hydrating.set(false);
                    return;
                }
                serde_json::to_value(&*current).ok()
            };
            let Some(current_json) = current_json else {
                return;
            };
            if is_hydrating.replace(false)
                && let Some(live) = live_value_after(&effect_id, &current_json)
                && let Ok(live) = T::deserialize(live)
            {
                from_hub.set(true);
                sig.set(live);
                return;
            }
            writing_from_effect.set(true);
            write_hub_signal_value(&effect_id, current_json);
            writing_from_effect.set(false);
        });
        sig
    }
}

// [spec:frosh:req:islands.signal-sync+1]
impl<T: Serialize> Serialize for IslandSignal<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let initial = serde_json::to_value(&self.initial).map_err(serde::ser::Error::custom)?;
        SignalWireRef {
            id: self.id.clone(),
            initial: Some(initial),
        }
        .serialize(serializer)
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for IslandSignal<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = SignalWireRef::deserialize(deserializer)?;
        let initial = if let Some(inline) = wire.initial {
            serde_json::from_value(inline).map_err(serde::de::Error::custom)?
        } else if let Some(val) = read_rendered_signal::<T>(&wire.id) {
            val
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

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use std::sync::{Arc, Mutex};

    use dioxus::prelude::*;
    use serde::Deserialize;

    use super::{
        Each, If, IslandLifecycle, IslandSignal, read_hub_signal, replace_signals_from_state,
        seed_signals_from_state, set_external_signal_notifier, subscribe_hub_signal,
        with_live_signals, write_hub_signal, write_hub_signal_from_external,
    };
    use crate::JsIsland;
    use crate::island::{FroshPageState, collect_islands};

    // [spec:frosh:def:islands.shared-signal/test]
    // [spec:frosh:req:islands.signal-sync+1/test]
    #[test]
    fn island_signal_serializes_once_and_syncs_across_subscribers() {
        let collected = collect_islands(|| {
            let sig = IslandSignal::named("counter_sig", 10i32);
            dioxus_ssr::render_element(rsx! {
                JsIsland { module: "A", props: serde_json::json!({ "sig": sig }) }
                JsIsland { module: "B", props: serde_json::json!({ "sig": sig }) }
            })
        });

        for island in &collected.state.js_islands {
            let expected = serde_json::json!({ "sig": { "$frosh_signal": "counter_sig" } });
            assert_eq!(island.props, expected);
        }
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

    #[component]
    fn Reader(shared: IslandSignal<i32>) -> Element {
        let value = shared.bind_signal();
        rsx! { "{value}" }
    }

    struct Hydrated {
        dom: VirtualDom,
        lifecycle: IslandLifecycle,
        first_html: String,
    }

    fn hydrate(mut dom: VirtualDom) -> Hydrated {
        let lifecycle = IslandLifecycle::hydrate(&mut dom);
        dom.rebuild_in_place();
        let first_html = dioxus_ssr::render(&dom);
        let mut island = Hydrated {
            dom,
            lifecycle,
            first_html,
        };
        island.settle();
        island
    }

    impl Hydrated {
        fn settle(&mut self) -> String {
            self.dom.process_events();
            self.dom
                .render_immediate(&mut dioxus::dioxus_vdom::NoOpMutations);
            dioxus_ssr::render(&self.dom)
        }
    }

    fn state_of(signals: serde_json::Value) -> FroshPageState {
        FroshPageState::deserialize(serde_json::json!({ "signals": signals })).unwrap()
    }

    fn reader(wire: serde_json::Value) -> VirtualDom {
        let shared = IslandSignal::deserialize(wire).unwrap();
        VirtualDom::new_with_props(Reader, ReaderProps { shared })
    }

    // [spec:frosh:req:islands.signal-sync+1/test]
    #[test]
    fn late_islands_adopt_the_live_signal_value() -> Result<(), String> {
        struct Report {
            unhydrated: String,
            late: [String; 2],
            conflicting: [String; 2],
            mounted_later: String,
        }

        #[component]
        fn Panel(shared: IslandSignal<i32>) -> Element {
            let mut is_open = use_signal(|| false);
            use_effect(move || is_open.set(true));
            rsx! {
                if is_open() {
                    FirstValue { shared }
                }
            }
        }

        #[component]
        fn FirstValue(shared: IslandSignal<i32>) -> Element {
            let value = shared.bind_signal();
            let first = use_hook(|| *value.peek());
            rsx! { "{first}" }
        }

        fn produce() -> Report {
            with_live_signals(run_page)
        }

        fn run_page() -> Report {
            let state = state_of(serde_json::json!({ "late_shared": 1 }));
            seed_signals_from_state(&state);
            write_hub_signal_from_external("late_shared", serde_json::json!(5));

            seed_signals_from_state(&state);
            let wire = serde_json::json!({ "$frosh_signal": "late_shared" });
            let mut unhydrated = reader(wire.clone());
            unhydrated.rebuild_in_place();
            let mut late = hydrate(reader(wire.clone()));
            let mut conflicting = hydrate(reader(serde_json::json!({
                "$frosh_signal": "late_shared",
                "initial": 2,
            })));
            let shared = IslandSignal::deserialize(wire).unwrap();
            let mut panel = hydrate(VirtualDom::new_with_props(Panel, PanelProps { shared }));
            Report {
                unhydrated: dioxus_ssr::render(&unhydrated),
                late: [late.settle(), late.first_html],
                conflicting: [conflicting.settle(), conflicting.first_html],
                mounted_later: panel.settle(),
            }
        }

        fn assert_report(
            Report {
                unhydrated,
                late,
                conflicting,
                mounted_later,
            }: Report,
        ) -> Result<(), String> {
            if late != ["5", "1"] {
                return Err(format!("expected the server's 1, then 5: {late:?}"));
            }
            if conflicting != ["5", "2"] {
                return Err(format!("expected this island's 2, then 5: {conflicting:?}"));
            }
            if [&unhydrated, &mounted_later] != ["5", "5"] {
                return Err(format!(
                    "only hydration may start from an old value: {unhydrated} {mounted_later}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:partials.signal-values/test]
    #[test]
    fn navigation_brings_the_servers_signal_values() -> Result<(), String> {
        struct Report {
            kept: String,
            incoming: [String; 2],
            left_behind: [String; 2],
            still_bound: [String; 2],
        }

        fn named_reader(id: &str, initial: i32) -> VirtualDom {
            let shared = IslandSignal::named(id, initial);
            VirtualDom::new_with_props(Reader, ReaderProps { shared })
        }

        fn produce() -> Report {
            with_live_signals(run_page)
        }

        fn run_page() -> Report {
            let cart = serde_json::json!({ "$frosh_signal": "cart" });
            seed_signals_from_state(&state_of(serde_json::json!({ "cart": 3 })));
            let mut kept = hydrate(reader(cart.clone()));
            let _theme = hydrate(named_reader("theme", 0));
            let step = hydrate(named_reader("step", 0));
            for id in ["cart", "theme", "step"] {
                write_hub_signal(id, &9);
            }
            step.lifecycle.teardown();

            let next_page = state_of(serde_json::json!({ "cart": 4 }));
            replace_signals_from_state(&next_page);
            seed_signals_from_state(&next_page);
            let mut incoming = hydrate(reader(cart));
            let mut step = hydrate(named_reader("step", 1));
            let mut theme = hydrate(named_reader("theme", 1));
            Report {
                kept: kept.settle(),
                incoming: [incoming.settle(), incoming.first_html],
                left_behind: [step.settle(), step.first_html],
                still_bound: [theme.settle(), theme.first_html],
            }
        }

        fn assert_report(
            Report {
                kept,
                incoming,
                left_behind,
                still_bound,
            }: Report,
        ) -> Result<(), String> {
            if kept != "4" || incoming != ["4", "4"] {
                return Err(format!("the server's 4 is lost: {kept} {incoming:?}"));
            }
            if left_behind != ["1", "1"] {
                return Err(format!("an old page's value came back: {left_behind:?}"));
            }
            if still_bound != ["9", "1"] {
                return Err(format!("expected 1, then the kept 9: {still_bound:?}"));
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
