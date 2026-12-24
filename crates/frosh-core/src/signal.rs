use std::cell::{Cell, RefCell};
use std::panic::Location;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dioxus::dioxus_vdom::{ReactiveContext, Runtime, Subscribers, current_scope_id};
use dioxus::prelude::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::json::{Json, JsonError};
use crate::lifecycle::IslandLifecycle;
use crate::signal_hub::{
    Cause, bind_hub_signal, has_live_signals, hold_signal, is_in_hub, live_value_after,
    read_hub_signal, read_rendered_signal, unsubscribe_hub_signal, write_hub_signal,
    write_hub_signal_value,
};
use crate::signal_id::SignalId;
use crate::signal_ref::{SIGNAL_KEY, is_unnamed, read_ref, serialize_ref};

/// There is none in a timer or another callback that runs outside Dioxus.
fn current_island() -> Option<IslandLifecycle> {
    Runtime::try_current()?.try_current_scope_id()?;
    try_consume_context()
}

/// What ties a component to the signal it shows.
struct Binding {
    id: Arc<SignalId>,
    lifecycle: IslandLifecycle,
    cleanup: u64,
}

impl Binding {
    fn end(self) {
        self.lifecycle.clean_up(self.cleanup);
    }
}

/// Who reads the island's copy of a signal. A signal cannot tell while it is
/// borrowed.
type Followers = Rc<RefCell<Subscribers>>;

/// Whether the island's copy has the hub's value, and nothing to share. Each
/// write clears it at once, since the effect that shares the value runs once for
/// all writes before it.
fn use_in_step<T: 'static>(copy: Signal<T>) -> Arc<AtomicBool> {
    use_hook(|| {
        let in_step = Arc::new(AtomicBool::new(false));
        let written = Arc::clone(&in_step);
        let on_write = move || written.store(false, Ordering::Relaxed);
        ReactiveContext::new_with_callback(on_write, current_scope_id(), Location::caller())
            .run_in(|| drop(copy.read()));
        in_step
    })
}

/// Sets the island's copy, also when a panic has left it borrowed.
// [spec:frosh:req:islands.later-panics+3]
fn replace_value<T: 'static>(mut copy: Signal<T>, value: T, followers: &Followers) {
    if !copy.is_borrowed() {
        copy.set(value);
    } else if copy.restore(value, &followers.borrow()).is_ok() {
        followers.replace(copy.subscribers());
    }
}

// [spec:frosh:def:islands.shared-signal]
#[derive(Clone, Debug, PartialEq)]
pub struct IslandSignal<T> {
    pub(crate) id: Arc<SignalId>,
    initial: T,
}

impl<T> IslandSignal<T> {
    /// Whoever gets the id can use the signal without a handle to it, so the
    /// island keeps the signal from then on.
    // [spec:frosh:req:islands.signal-lifetime+2]
    pub fn id(&self) -> &str {
        if self.id.publish()
            && let Some(island) = current_island()
        {
            hold_signal(self.id.name(), &island);
        }
        self.id.name()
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
        Self {
            id: SignalId::new(id, has_live_signals()),
            initial,
        }
    }

    pub fn named(id: impl Into<String>, initial: T) -> Self {
        Self {
            id: SignalId::new(id.into(), false),
            initial,
        }
    }

    // [spec:frosh:req:islands.signal-isolation]
    pub fn get(&self) -> T {
        read_hub_signal::<T>(self.id.name()).unwrap_or_else(|| self.initial.clone())
    }

    // [spec:frosh:req:islands.signal-sync+1]
    pub fn set(&self, value: T) {
        let is_kept = self.id.claim(|| self.initial_json());
        write_hub_signal(self.id.name(), &value);
        if !is_kept && let Some(island) = current_island() {
            hold_signal(self.id.name(), &island);
        }
    }

    fn initial_json(&self) -> Json {
        Json::of(&self.initial).unwrap_or_default()
    }

    // [spec:frosh:req:islands.signal-sync+1]
    // [spec:frosh:req:islands.signal-isolation]
    // [spec:frosh:req:partials.kept-island-props]
    pub fn bind_signal(&self) -> Signal<T> {
        if !has_live_signals() {
            return use_signal(|| self.initial.clone());
        }
        // Hydration takes the server's HTML as it is, so the first render has
        // to repeat the server's value. The live one follows as an update.
        let is_hydrating = use_hook(|| {
            Rc::new(Cell::new(
                current_island().is_some_and(|l| l.is_hydrating()),
            ))
        });
        let mut sig = use_signal(|| {
            if is_hydrating.get() {
                self.initial.clone()
            } else {
                self.get()
            }
        });
        let followers: Followers = use_hook(|| Rc::new(RefCell::new(sig.subscribers())));
        let in_step = use_in_step(sig);
        let writing_from_effect = use_hook(|| Rc::new(Cell::new(false)));
        let binding = use_hook(|| Rc::new(RefCell::new(None::<Binding>)));
        let has_other_signal = binding.borrow().as_ref().is_none_or(|bound| {
            // A signal without a name that a render made for itself is another
            // one each time.
            let is_made_here = is_unnamed(self.id.name()) && Arc::strong_count(&self.id) == 1;
            bound.id != self.id && !is_made_here
        });
        if has_other_signal {
            let id = Arc::clone(&self.id);
            let init_json = self.initial_json();
            let sub_in_step = Arc::clone(&in_step);
            let sub_writing = Rc::clone(&writing_from_effect);
            let runtime = dioxus::dioxus_vdom::Runtime::try_current();
            let is_kept = id.claim(|| init_json.clone());
            let sub_id = bind_hub_signal(id.name(), init_json, move |val, cause| {
                let is_known = match cause {
                    Cause::Change => sub_writing.get(),
                    Cause::Panic => !sig.is_borrowed(),
                };
                if is_known {
                    return;
                }
                if let Ok(parsed) = val.read() {
                    let apply = || {
                        replace_value(sig, parsed, &followers);
                        sub_in_step.store(true, Ordering::Relaxed);
                    };
                    if let Some(rt) = &runtime {
                        let _guard = dioxus::dioxus_vdom::RuntimeGuard::new(rt.clone());
                        apply();
                    } else {
                        apply();
                    }
                }
            });
            // Without an island, this one lives and ends with the component.
            let lifecycle = current_island().unwrap_or_default();
            if !is_kept {
                hold_signal(id.name(), &lifecycle);
            }
            let bound_id = Arc::clone(&id);
            let cleanup = lifecycle.on_unmount(move || unsubscribe_hub_signal(id.name(), sub_id));
            let former = binding.replace(Some(Binding {
                id: bound_id,
                lifecycle,
                cleanup,
            }));
            if let Some(former) = former {
                former.end();
                is_hydrating.set(false);
                let live = self.get();
                let shown = Json::of(&*sig.peek()).ok();
                if shown != Json::of(&live).ok() {
                    sig.set(live);
                    in_step.store(true, Ordering::Relaxed);
                }
            }
        }
        let bound = Rc::clone(&binding);
        use_drop(move || {
            if let Some(bound) = bound.take() {
                bound.end();
            }
        });
        use_effect(move || {
            let current_json = {
                let current = sig.read();
                if in_step.swap(false, Ordering::Relaxed) {
                    is_hydrating.set(false);
                    return;
                }
                Json::of(&*current).ok()
            };
            let id = binding.borrow().as_ref().map(|bound| Arc::clone(&bound.id));
            let (Some(current_json), Some(id)) = (current_json, id) else {
                return;
            };
            if is_hydrating.replace(false)
                && let Some(live) = live_value_after(id.name(), &current_json)
                && let Ok(live) = live.read()
            {
                sig.set(live);
                in_step.store(true, Ordering::Relaxed);
                return;
            }
            writing_from_effect.set(true);
            write_hub_signal_value(id.name(), current_json);
            writing_from_effect.set(false);
        });
        sig
    }
}

// [spec:frosh:req:islands.signal-sync+1]
impl<T: Serialize> Serialize for IslandSignal<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.id.publish();
        let initial = match is_in_hub(self.id.name()) {
            true => None,
            false => Some(marked_json(&self.initial).map_err(serde::ser::Error::custom)?),
        };
        serialize_ref(serializer, SIGNAL_KEY, self.id.name(), initial)
    }
}

/// On the server the value becomes part of a `Value`, and only `serde_json`
/// knows how to write its own types into one, such as `RawValue`.
fn marked_json(value: &impl Serialize) -> Result<Json, JsonError> {
    #[cfg(not(target_arch = "wasm32"))]
    let value = &serde_json::to_value(value).map_err(serde::ser::Error::custom)?;
    Json::of(value)
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for IslandSignal<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let json = Json::deserialize(deserializer)?;
        let Some((name, initial)) = read_ref(json.as_ref(), SIGNAL_KEY)
            .and_then(|(id, initial)| Some((id.as_str()?.to_owned(), initial)))
        else {
            return Err(serde::de::Error::custom(
                "expected a signal that `IslandSignal` made, and got other data",
            ));
        };
        let initial = if let Some(inline) = initial {
            T::deserialize(inline).map_err(serde::de::Error::custom)?
        } else if let Some(val) = read_rendered_signal::<T>(&name) {
            val
        } else {
            return Err(serde::de::Error::custom(format!(
                "missing signal `{name}` in __FROSH_STATE__.signals"
            )));
        };
        Ok(Self {
            id: SignalId::new(name, false),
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
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    use dioxus::prelude::*;
    use serde::Serialize;

    use super::{Each, If, IslandLifecycle, IslandSignal};
    use crate::island::collect_islands;
    use crate::json::Json;
    use crate::signal_hub::{
        is_in_hub, read_hub_signal, replace_signals_from_state, seed_signals_from_state,
        subscribe_hub_signal, subscribe_hub_signal_with_id, unsubscribe_hub_signal,
        with_live_signals, write_hub_signal, write_hub_signal_from_external,
    };
    use crate::signal_ref::from_wire;
    use crate::{ClientState, JsIsland};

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
            seed_signals_from_state(&state_of(collected.state));
            let wire = serde_json::json!({ "$frosh_signal": "counter_sig" });
            let [sig_a, sig_b] = [wire.clone(), wire].map(read_signal);
            assert_eq!(sig_a.get(), 10);
            assert_eq!(sig_b.get(), 10);

            let seen = Arc::new(Mutex::new(Vec::<i64>::new()));
            let seen_clone = Arc::clone(&seen);
            subscribe_hub_signal("counter_sig", Json::default(), move |val| {
                seen_clone.lock().unwrap().push(val.read().unwrap());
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

    fn state_of(page: impl Serialize) -> ClientState {
        ClientState::read(Json::of(&page).unwrap().as_ref())
    }

    fn state_with(signals: serde_json::Value) -> ClientState {
        state_of(serde_json::json!({ "signals": signals }))
    }

    fn read_signal(wire: serde_json::Value) -> IslandSignal<i32> {
        let wire = Json::of(&wire).unwrap();
        from_wire(wire.as_ref()).read().unwrap()
    }

    // [spec:frosh:req:islands.signal-sync+1/test]
    #[test]
    fn writes_right_after_a_change_are_shared() -> Result<(), String> {
        struct Report {
            shown: String,
            shared: Option<i32>,
        }

        /// The changes come before the island's effects have run.
        fn produce(change: fn(Signal<i32>)) -> Report {
            with_live_signals(|| {
                let mut dom = VirtualDom::new(|| {
                    let count = IslandSignal::named("count", 1).bind_signal();
                    consume_context::<Rc<Cell<Option<Signal<i32>>>>>().set(Some(count));
                    rsx! { "{count}" }
                });
                let made = Rc::new(Cell::new(None));
                dom.insert_any_root_context(Box::new(Rc::clone(&made)));
                let mut island = hydrate(dom);
                island.settle();
                change(made.take().unwrap());
                for _ in 0..3 {
                    island.settle();
                }
                Report {
                    shown: island.settle(),
                    shared: read_hub_signal("count"),
                }
            })
        }

        fn assert_report(Report { shown, shared }: Report) -> Result<(), String> {
            if shown != "6" || shared != Some(6) {
                return Err(format!("the island shows {shown}, others get {shared:?}"));
            }
            Ok(())
        }

        assert_report(produce(|mut own| {
            write_hub_signal("count", &5);
            own.set(6);
        }))?;
        assert_report(produce(|mut own| {
            own.set(5);
            write_hub_signal("count", &6);
        }))
    }

    /// Leaking a guard stands for a panic in the browser, which does not unwind.
    // [spec:frosh:req:islands.later-panics+3/test]
    #[test]
    fn a_panic_leaves_shared_signals_whole() -> Result<(), String> {
        type Copy = Signal<Vec<i32>>;
        type Made = Rc<Cell<Option<Copy>>>;

        struct Report {
            /// What the island whose handler panicked shows, and the other one,
            /// if the panic hook ran.
            restored: Option<[String; 2]>,
            after_other: [String; 2],
            after_own: [String; 2],
            /// What a listener that is no island was told.
            heard: Vec<Vec<i32>>,
        }

        #[component]
        fn Total(list: Copy) -> Element {
            let total = use_memo(move || list.iter().map(|x| *x).sum::<i32>());
            rsx! { "{total}" }
        }

        #[component]
        fn Cart() -> Element {
            let list = IslandSignal::named("cart", vec![1]).bind_signal();
            consume_context::<Made>().set(Some(list));
            rsx! { Total { list } }
        }

        fn mount() -> (Hydrated, Copy) {
            let mut dom = VirtualDom::new(Cart);
            let made = Made::default();
            dom.insert_any_root_context(Box::new(Rc::clone(&made)));
            (hydrate(dom), made.take().unwrap())
        }

        fn produce(leave_borrowed: fn(Copy), is_told: bool) -> Report {
            with_live_signals(|| {
                let (mut first, mut own) = mount();
                let (mut second, mut other) = mount();
                // An effect of one island runs after its render, and then changes the other.
                let mut show = || {
                    for _ in 0..3 {
                        let _ = (first.settle(), second.settle());
                    }
                    [first.settle(), second.settle()]
                };
                let set = |copy: &mut Copy, value| copy.set(vec![value]);
                let heard = Rc::new(RefCell::new(Vec::new()));
                let hears = Rc::clone(&heard);
                let listener =
                    subscribe_hub_signal_with_id("cart", Json::default(), move |value| {
                        hears.borrow_mut().push(value.read().unwrap());
                    });
                leave_borrowed(own);
                let restored = is_told.then(|| {
                    crate::restore_signals();
                    show()
                });
                set(&mut other, 20);
                let after_other = show();
                set(&mut own, 300);
                let after_own = show();
                unsubscribe_hub_signal("cart", listener);
                Report {
                    restored,
                    after_other,
                    after_own,
                    heard: heard.take(),
                }
            })
        }

        fn assert_report(
            Report {
                restored,
                after_other,
                after_own,
                heard,
            }: Report,
        ) -> Result<(), String> {
            if restored.as_ref().is_some_and(|shown| *shown != ["1", "1"]) {
                return Err(format!("expected the last whole value: {restored:?}"));
            }
            if after_other != ["20", "20"] || after_own != ["300", "300"] {
                return Err(format!(
                    "the islands went apart: {after_other:?}, {after_own:?}"
                ));
            }
            if heard != [[20], [300]] {
                return Err(format!("the listener was told {heard:?}"));
            }
            Ok(())
        }

        let while_writing = |mut copy: Copy| {
            let mut list = copy.write();
            list.push(1000);
            std::mem::forget(list);
        };
        let while_reading = |copy: Copy| std::mem::forget(copy.read());
        for is_told in [true, false] {
            assert_report(produce(while_writing, is_told))?;
            assert_report(produce(while_reading, is_told))?;
        }
        Ok(())
    }

    // [spec:frosh:req:islands.signal-lifetime+2/test]
    #[test]
    fn components_drop_the_signal_they_leave() -> Result<(), String> {
        struct Report {
            left: Option<i32>,
            shown: Vec<String>,
            ids_in_hub: usize,
        }

        type Made = Rc<RefCell<Vec<String>>>;

        #[component]
        fn Picker() -> Element {
            let round = IslandSignal::named("round", 0).bind_signal();
            let shared = use_memo(move || Rc::new(IslandSignal::new(round() * 10)));
            let shared = IslandSignal::clone(&shared());
            consume_context::<Made>()
                .borrow_mut()
                .push(shared.id.name().clone());
            rsx! {
                Reader { shared }
                Clicker {}
            }
        }

        #[component]
        fn Clicker() -> Element {
            let clicks = IslandSignal::named("clicks", 0).bind_signal();
            let mut made_here = IslandSignal::new(0).bind_signal();
            use_effect(move || made_here.set(clicks()));
            rsx! { " {made_here}" }
        }

        fn produce() -> Report {
            with_live_signals(|| {
                let mut dom = VirtualDom::new(Picker);
                let made = Made::default();
                dom.insert_any_root_context(Box::new(Rc::clone(&made)));
                let mut island = hydrate(dom);
                let mut shown = vec![island.settle()];
                for (id, value) in [("round", 1), ("clicks", 2), ("clicks", 3)] {
                    write_hub_signal(id, &value);
                    (0..4).for_each(|_| drop(island.settle()));
                    shown.push(island.settle());
                }
                let mut made = made.take();
                made.dedup();
                let ids_in_hub = made.iter().filter(|id| is_in_hub(id));
                Report {
                    left: read_hub_signal(&made[0]),
                    shown,
                    ids_in_hub: ids_in_hub.count(),
                }
            })
        }

        fn assert_report(
            Report {
                left,
                shown,
                ids_in_hub,
            }: Report,
        ) -> Result<(), String> {
            if shown != ["0 0", "10 0", "10 2", "10 3"] {
                return Err(format!("the components showed {shown:?}"));
            }
            if (left, ids_in_hub) != (None, 1) {
                return Err(format!("the hub kept {left:?}, {ids_in_hub} in all"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:partials.kept-island-props/test]
    #[test]
    fn components_follow_a_prop_to_another_signal() -> Result<(), String> {
        struct Report {
            shown: Vec<String>,
            writes: [Option<i32>; 2],
        }

        #[component]
        fn Adder(shared: IslandSignal<i32>) -> Element {
            let mut value = shared.bind_signal();
            let mut added = IslandSignal::named("added", 0).bind_signal();
            use_effect(move || {
                if added() > 0 {
                    value += added.replace(0);
                }
            });
            rsx! { "{value}" }
        }

        fn page() -> Element {
            let id = IslandSignal::named("id", "first".to_owned()).bind_signal();
            rsx! { Adder { shared: IslandSignal::named(id(), 0) } }
        }

        fn produce() -> Report {
            with_live_signals(|| {
                seed_signals_from_state(&state_with(
                    serde_json::json!({ "id": "first", "first": 1, "second": 20, "added": 0 }),
                ));
                let mut island = hydrate(VirtualDom::new(page));
                let mut shown = vec![island.settle()];
                for (id, value) in [
                    ("id", serde_json::json!("second")),
                    ("first", serde_json::json!(5)),
                    ("second", serde_json::json!(30)),
                    ("added", serde_json::json!(1)),
                ] {
                    write_hub_signal(id, &value);
                    island.settle();
                    shown.push(island.settle());
                }
                Report {
                    shown,
                    writes: ["first", "second"].map(read_hub_signal),
                }
            })
        }

        fn assert_report(Report { shown, writes }: Report) -> Result<(), String> {
            if shown != ["1", "20", "20", "30", "31"] {
                return Err(format!("the component showed {shown:?}"));
            }
            if writes != [Some(5), Some(31)] {
                return Err(format!("its write went to another signal: {writes:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    fn reader(wire: serde_json::Value) -> VirtualDom {
        let shared = read_signal(wire);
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
            let state = state_with(serde_json::json!({ "late_shared": 1 }));
            seed_signals_from_state(&state);
            write_hub_signal_from_external("late_shared", Json::of(&5).unwrap().as_ref());

            seed_signals_from_state(&state);
            let wire = serde_json::json!({ "$frosh_signal": "late_shared" });
            let mut unhydrated = reader(wire.clone());
            unhydrated.rebuild_in_place();
            let mut late = hydrate(reader(wire.clone()));
            let mut conflicting = hydrate(reader(serde_json::json!({
                "$frosh_signal": "late_shared",
                "initial": 2,
            })));
            let shared = read_signal(wire);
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
            seed_signals_from_state(&state_with(serde_json::json!({ "cart": 3 })));
            let mut kept = hydrate(reader(cart.clone()));
            let _theme = hydrate(named_reader("theme", 0));
            let step = hydrate(named_reader("step", 0));
            for id in ["cart", "theme", "step"] {
                write_hub_signal(id, &9);
            }
            step.lifecycle.teardown();

            let next_page = state_with(serde_json::json!({ "cart": 4 }));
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

    // [spec:frosh:req:islands.signal-lifetime+2/test]
    #[test]
    fn a_kept_island_keeps_unbound_signals() -> Result<(), String> {
        struct Report {
            closed: String,
            reopened: String,
            only_set: i32,
            after_unmount: [Option<i32>; 2],
        }

        #[component]
        fn Panel(shared: IslandSignal<i32>) -> Element {
            let is_open = IslandSignal::named("is_open", true).bind_signal();
            rsx! {
                if is_open() {
                    Reader { shared }
                }
            }
        }

        fn produce() -> Report {
            with_live_signals(run_page)
        }

        fn run_page() -> Report {
            let [shared, only_set] = [1, 1].map(IslandSignal::new);
            let props = PanelProps {
                shared: shared.clone(),
            };
            let mut panel = hydrate(VirtualDom::new_with_props(Panel, props));
            panel.dom.in_scope(ScopeId::APP, || only_set.set(2));
            write_hub_signal(shared.id.name(), &5);
            write_hub_signal("is_open", &false);
            let closed = panel.settle();

            replace_signals_from_state(&ClientState::default());
            write_hub_signal("is_open", &true);
            let reopened = panel.settle();
            let only_set_value = only_set.get();

            let ids = [&shared, &only_set].map(|signal| signal.id.name().clone());
            panel.lifecycle.teardown();
            drop((panel, shared, only_set));
            Report {
                closed,
                reopened,
                only_set: only_set_value,
                after_unmount: ids.map(|id| read_hub_signal(&id)),
            }
        }

        fn assert_report(
            Report {
                closed,
                reopened,
                only_set,
                after_unmount,
            }: Report,
        ) -> Result<(), String> {
            if closed != "<!---->" && !closed.is_empty() {
                return Err(format!("the panel did not close: {closed}"));
            }
            if (reopened.as_str(), only_set) != ("5", 2) {
                return Err(format!("the island lost a value: {reopened} {only_set}"));
            }
            if after_unmount != [None, None] {
                return Err(format!("the island is gone: {after_unmount:?}"));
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
