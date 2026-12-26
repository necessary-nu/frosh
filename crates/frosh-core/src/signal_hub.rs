#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::client_state::ClientState;
use crate::json::{Json, JsonRef};
use crate::lifecycle::IslandLifecycle;
use crate::signal_ref::{collect_signal_ids, from_wire, is_unnamed, to_wire};

/// Why a listener is called with the signal's value.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Cause {
    Change,
    /// Some code panicked, and may have left its copy of the signal borrowed.
    Panic,
}

type SubscriberFn = Rc<dyn Fn(&Json, Cause)>;
type ExternalNotifierFn = Rc<dyn Fn(&str, &Json)>;

struct SignalEntry {
    value: Json,
    /// The value the server last rendered with, while it differs from `value`.
    rendered: Option<Json>,
    /// The `SignalHub::page` the value belongs to.
    page: u32,
    /// How many islands on the page have the signal. They may read and write it
    /// without a component that is bound to it.
    holders: usize,
    /// JS cannot know this signal, and must not gather its values.
    is_private: bool,
    subscribers: Vec<(u64, SubscriberFn)>,
}

impl SignalEntry {
    fn is_in_use(&self) -> bool {
        self.holders > 0 || !self.subscribers.is_empty()
    }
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
    fn store(&mut self, id: &str, value: &Json) -> Option<Vec<SubscriberFn>> {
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

    fn insert(&mut self, id: &str, value: Json) -> &mut SignalEntry {
        let entry = SignalEntry {
            value,
            rendered: None,
            page: self.page,
            holders: 0,
            is_private: false,
            subscribers: Vec::new(),
        };
        self.entries
            .entry(id.to_owned())
            .insert_entry(entry)
            .into_mut()
    }

    /// No later response can ask for an unnamed signal of this page again, so
    /// it stays only while something on the page can still reach it.
    // [spec:frosh:req:islands.signal-lifetime+2]
    fn drop_unused(&mut self, sent: &BTreeMap<String, Json>) {
        let is_kept = |id: &str, entry: &SignalEntry| {
            !is_unnamed(id) || entry.is_in_use() || sent.contains_key(id)
        };
        if self.entries.iter().all(|(id, entry)| is_kept(id, entry)) {
            return;
        }
        let kept = self.entries.iter().filter(|(id, entry)| is_kept(id, entry));
        let mut used: HashSet<String> = kept.map(|(id, _)| id.clone()).collect();
        let mut unread: Vec<String> = used.iter().cloned().collect();
        while let Some(id) = unread.pop() {
            let mut nested = HashSet::new();
            if let Some(entry) = self.entries.get(&id) {
                collect_signal_ids(entry.value.as_ref(), &mut nested);
            }
            for id in nested {
                if used.insert(id.clone()) {
                    unread.push(id);
                }
            }
        }
        self.entries.retain(|id, _| used.contains(id));
    }
}

thread_local! {
    /// The live signals of the page this thread shows. A browser shows one
    /// page. A server thread renders pages for many visitors and has no hub,
    /// so that no value can travel from one visitor's page to another's.
    static SIGNAL_HUB: RefCell<Option<SignalHub>> =
        RefCell::new(crate::IS_BROWSER.then(SignalHub::default));
    #[cfg(not(target_arch = "wasm32"))]
    static ACTIVE_PAGE_ID: Cell<u64> = const { Cell::new(0) };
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
    struct RestoreHub(Option<SignalHub>, u64);
    impl Drop for RestoreHub {
        fn drop(&mut self) {
            SIGNAL_HUB.with(|cell| std::mem::swap(&mut *cell.borrow_mut(), &mut self.0));
            ACTIVE_PAGE_ID.set(self.1);
        }
    }
    let _outer = RestoreHub(
        SIGNAL_HUB.replace(Some(SignalHub::default())),
        ACTIVE_PAGE_ID.replace(0),
    );
    page()
}

/// Persistent per-page signal hub for native headless tests.
///
/// Each `TestPage` owns a `PageSignals` instance and calls [`PageSignals::enter`]
/// around client island work so multiple pages in the same test stay isolated.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub struct PageSignals {
    id: u64,
    hub: Rc<RefCell<Option<SignalHub>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for PageSignals {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl PageSignals {
    pub fn new() -> Self {
        static NEXT_PAGE_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_PAGE_ID.fetch_add(1, Ordering::Relaxed),
            hub: Rc::new(RefCell::new(Some(SignalHub::default()))),
        }
    }

    /// Activates this page's signal hub on the current thread for the duration
    /// of `f`, restoring whatever hub was active before (even across panics).
    /// Safe to call re-entrantly for the same page.
    pub fn enter<R>(&self, f: impl FnOnce() -> R) -> R {
        if ACTIVE_PAGE_ID.get() == self.id {
            return f();
        }
        struct Guard {
            owner: Rc<RefCell<Option<SignalHub>>>,
            outer_hub: Option<SignalHub>,
            outer_id: u64,
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                let current = SIGNAL_HUB.replace(self.outer_hub.take());
                *self.owner.borrow_mut() = current;
                ACTIVE_PAGE_ID.set(self.outer_id);
            }
        }
        let mine = self.hub.borrow_mut().take();
        let outer_hub = SIGNAL_HUB.replace(mine);
        let outer_id = ACTIVE_PAGE_ID.replace(self.id);
        let _guard = Guard {
            owner: Rc::clone(&self.hub),
            outer_hub,
            outer_id,
        };
        f()
    }
}

/// Takes the signal values of server HTML that is about to hydrate. A signal
/// that is already live keeps its value: a late part of a page must not undo
/// what the visitor did in the part before it.
// [spec:frosh:req:islands.signal-sync+1]
pub fn seed_signals_from_state(state: &ClientState) {
    with_hub(|hub| {
        for (id, val) in &state.signals {
            let val = from_wire(val.as_ref());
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
/// is live on the new page only if an island that stayed has it.
// [spec:frosh:req:partials.signal-values]
pub fn replace_signals_from_state(state: &ClientState) {
    let changed: Vec<_> = with_hub(|hub| {
        hub.page += 1;
        let page = hub.page;
        for entry in hub.entries.values_mut() {
            if entry.is_in_use() {
                entry.page = page;
            }
        }
        let values = state.signals.iter();
        let changed = values
            .filter_map(|(id, value)| {
                let value = from_wire(value.as_ref());
                Some((hub.store(id, &value)?, value))
            })
            .collect();
        hub.drop_unused(&state.signals);
        changed
    });
    for (listeners, value) in changed {
        for listener in listeners {
            listener(&value, Cause::Change);
        }
    }
}

/// Keeps signals until it is dropped, even while no component is bound to them.
#[derive(Debug, Default)]
pub struct SignalHold {
    ids: Vec<String>,
}

impl SignalHold {
    /// Seed the signals first: one that the hub does not have is not held.
    // [spec:frosh:req:islands.signal-lifetime+2]
    pub fn new<'a>(ids: impl IntoIterator<Item = &'a String>) -> Self {
        with_hub(|hub| {
            let mut held = Vec::new();
            for id in ids {
                if let Some(entry) = hub.entries.get_mut(id) {
                    entry.holders += 1;
                    held.push(id.clone());
                }
            }
            Self { ids: held }
        })
    }
}

impl Drop for SignalHold {
    fn drop(&mut self) {
        with_hub(|hub| {
            for id in &self.ids {
                if let Some(entry) = hub.entries.get_mut(id) {
                    entry.holders = entry.holders.saturating_sub(1);
                }
            }
        });
    }
}

pub(crate) fn hold_signal(id: &String, island: &IslandLifecycle) {
    if is_in_hub(id) {
        let mut held = island.held_signals.borrow_mut();
        held.entry(id.clone())
            .or_insert_with(|| SignalHold::new([id]));
    }
}

pub(crate) fn hold_private_signal(id: &String, initial: Json) -> SignalHold {
    with_hub(|hub| {
        if !hub.entries.contains_key(id) {
            hub.insert(id, initial).is_private = true;
        }
    });
    SignalHold::new([id])
}

pub(crate) fn forget_signal(id: &str) {
    with_hub(|hub| {
        if hub.entries.get(id).is_some_and(|entry| !entry.is_in_use()) {
            hub.entries.remove(id);
        }
    });
}

fn tell_js(notify: &ExternalNotifierFn, id: &str, value: &Json) {
    let value = to_wire(value.as_ref(), &mut |_, initial| Some(initial));
    notify(id, &value);
}

/// Call this before JS sees a reference to the signal, which has no value in it.
pub(crate) fn publish_signal(id: &str) {
    let known = with_hub(|hub| {
        let entry = hub.entries.get_mut(id)?;
        entry.is_private = false;
        Some((entry.value.clone(), hub.external_notifier.clone()?))
    });
    if let Some((value, notify)) = known {
        tell_js(&notify, id, &value);
    }
}

/// The JS hub drops signals that a closed slot still needs, and has to take
/// them over from here when the slot opens. That includes signals that are
/// inside the value of another.
// [spec:frosh:req:islands.signal-lifetime+2]
pub fn with_live_values(state: &ClientState) -> ClientState {
    let mut live = ClientState {
        js_islands: state.js_islands.clone(),
        ..ClientState::default()
    };
    with_hub(|hub| {
        let mut unread: Vec<String> = state.signals.keys().cloned().collect();
        while let Some(id) = unread.pop() {
            let Some(entry) = hub.entries.get(&id) else {
                if let Some(value) = state.signals.get(&id) {
                    live.signals.insert(id, value.clone());
                }
                continue;
            };
            let mut nested = HashSet::new();
            collect_signal_ids(entry.value.as_ref(), &mut nested);
            let value = to_wire(entry.value.as_ref(), &mut |id, initial| {
                (!hub.entries.contains_key(id)).then_some(initial)
            });
            live.signals.insert(id, value);
            let is_new = |id: &String| !live.signals.contains_key(id);
            unread.extend(nested.into_iter().filter(is_new));
        }
    });
    live
}

// [spec:frosh:req:islands.js-island]
pub fn set_external_signal_notifier<F>(notifier: F)
where
    F: Fn(&str, &Json) + 'static,
{
    with_hub(|hub| hub.external_notifier = Some(Rc::new(notifier)));
}

// [spec:frosh:req:islands.js-island]
pub fn write_hub_signal_from_external(id: &str, json_val: JsonRef<'_>) {
    let json_val = from_wire(json_val);
    let listeners = with_hub(|hub| hub.store(id, &json_val));
    for listener in listeners.into_iter().flatten() {
        listener(&json_val, Cause::Change);
    }
}

pub fn read_hub_signal<T: DeserializeOwned>(id: &str) -> Option<T> {
    SIGNAL_HUB.with(|cell| {
        let hub = cell.borrow();
        hub.as_ref()?.entries.get(id)?.value.read().ok()
    })
}

pub(crate) fn read_rendered_signal<T: DeserializeOwned>(id: &str) -> Option<T> {
    SIGNAL_HUB.with(|cell| {
        let hub = cell.borrow();
        let entry = hub.as_ref()?.entries.get(id)?;
        entry.rendered.as_ref().unwrap_or(&entry.value).read().ok()
    })
}

pub(crate) fn write_hub_signal_value(id: &str, json_val: Json) {
    let changed = with_hub(|hub| {
        let listeners = hub.store(id, &json_val)?;
        let is_private = hub.entries.get(id)?.is_private;
        let notifier = hub.external_notifier.clone();
        Some((listeners, notifier.filter(|_| !is_private)))
    });
    let Some((listeners, notifier)) = changed else {
        return;
    };
    for listener in listeners {
        listener(&json_val, Cause::Change);
    }
    if let Some(notify) = notifier {
        tell_js(&notify, id, &json_val);
    }
}

/// Nothing unwinds in the browser, so what the code that panicked had borrowed
/// of a signal stays borrowed. The hub has the last whole value of each. Call
/// this from the panic hook, before anything else can run.
// [spec:frosh:req:islands.later-panics+3]
pub fn restore_signals() {
    let signals = SIGNAL_HUB.with(|cell| {
        let hub = cell.try_borrow().ok()?;
        let entries = hub.as_ref()?.entries.values();
        let in_use = entries.filter(|entry| !entry.subscribers.is_empty());
        let signals = in_use.map(|entry| (entry.value.clone(), entry.subscribers.clone()));
        Some(signals.collect::<Vec<_>>())
    });
    for (value, subscribers) in signals.into_iter().flatten() {
        for (_, listener) in subscribers {
            listener(&value, Cause::Panic);
        }
    }
}

/// A signal that was left behind on an earlier page has no live value.
pub(crate) fn live_value_after(id: &str, rendered: &Json) -> Option<Json> {
    with_hub(|hub| {
        let entry = hub.entries.get(id)?;
        let is_ahead = entry.page == hub.page && entry.value != *rendered;
        is_ahead.then(|| entry.value.clone())
    })
}

// [spec:frosh:req:islands.signal-sync+1]
pub fn write_hub_signal<T: Serialize>(id: &str, value: &T) {
    let Ok(json_val) = Json::of(value) else {
        return;
    };
    write_hub_signal_value(id, json_val);
}

pub fn subscribe_hub_signal<F>(id: &str, initial: Json, listener: F)
where
    F: Fn(&Json) + 'static,
{
    let _ = subscribe_hub_signal_with_id(id, initial, listener);
}

pub fn subscribe_hub_signal_with_id<F>(id: &str, initial: Json, listener: F) -> u64
where
    F: Fn(&Json) + 'static,
{
    bind_hub_signal(id, initial, move |value, cause| {
        if cause == Cause::Change {
            listener(value);
        }
    })
}

pub(crate) fn bind_hub_signal<F>(id: &str, initial: Json, listener: F) -> u64
where
    F: Fn(&Json, Cause) + 'static,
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
    // Dropped outside `with_hub`, since a listener can own a signal's last handle.
    let _listener = with_hub(|hub| {
        let entry = hub.entries.get_mut(id)?;
        let index = entry
            .subscribers
            .iter()
            .position(|(sid, _)| *sid == sub_id)?;
        Some(entry.subscribers.remove(index))
    });
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde::{Deserialize, Serialize};

    use super::{
        SignalHold, hold_signal, read_hub_signal, replace_signals_from_state,
        seed_signals_from_state, set_external_signal_notifier, subscribe_hub_signal,
        subscribe_hub_signal_with_id, unsubscribe_hub_signal, with_hub, with_live_signals,
        with_live_values, write_hub_signal, write_hub_signal_from_external,
    };
    use crate::json::Json;
    use crate::{ClientState, IslandLifecycle, IslandSignal};

    fn state_with(signals: serde_json::Value) -> ClientState {
        let state = serde_json::json!({ "signals": signals });
        ClientState::read(Json::of(&state).unwrap().as_ref())
    }

    // [spec:frosh:req:islands.signal-references+1/test]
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
                to_js_ref.lock().unwrap().push(value.read().unwrap());
            });
            let task = serde_json::json!({
                "note": { "$$frosh_signal": "done" },
                "done": { "$frosh_signal": "done" },
            });
            seed_signals_from_state(&state_with(
                serde_json::json!({ "done": false, "task": task }),
            ));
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
            let from_js = Json::of(&serde_json::json!({ "$$$frosh_signal": 1 })).unwrap();
            write_hub_signal_from_external("task", from_js.as_ref());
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

    // [spec:frosh:req:islands.signal-lifetime+2/test]
    #[test]
    fn navigations_drop_signals_that_nothing_has() -> Result<(), String> {
        struct Report {
            hub_sizes: Vec<usize>,
            kept: Vec<Option<i32>>,
            released: Vec<Option<i32>>,
            for_js: serde_json::Value,
        }

        fn produce() -> Report {
            with_live_signals(run_page)
        }

        fn visit(signals: serde_json::Value) {
            replace_signals_from_state(&state_with(signals));
        }

        fn run_page() -> Report {
            let [held, bound, nested] = [1, 2, 3].map(IslandSignal::new);
            for signal in [&held, &bound] {
                write_hub_signal(signal.id(), &(signal.get() * 10));
            }
            let kept_island = IslandLifecycle::default();
            hold_signal(&held.id().to_owned(), &kept_island);
            hold_signal(&held.id().to_owned(), &kept_island);
            let binding = subscribe_hub_signal_with_id(bound.id(), Json::default(), |_| {});
            write_hub_signal("tasks", &[&nested]);
            write_hub_signal(nested.id(), &30);
            let read = || [&held, &bound, &nested].map(|signal| read_hub_signal(signal.id()));

            let mut hub_sizes = Vec::new();
            for page in 0..3 {
                let shown = IslandSignal::new(page).id().to_owned();
                visit(serde_json::json!({ &shown: page }));
                let _island = SignalHold::new([&shown, &"unknown".to_owned()]);
                hub_sizes.push(with_hub(|hub| hub.entries.len()));
            }
            let kept = read().to_vec();
            let sent = serde_json::json!({ "tasks": [], "not_live": 7 });
            let for_js = with_live_values(&state_with(sent));
            kept_island.teardown();
            unsubscribe_hub_signal(bound.id(), binding);
            visit(serde_json::json!({ "tasks": [] }));
            Report {
                hub_sizes,
                kept,
                released: read().to_vec(),
                for_js: serde_json::json!([for_js.signals, nested.id()]),
            }
        }

        fn assert_report(
            Report {
                hub_sizes,
                kept,
                released,
                for_js,
            }: Report,
        ) -> Result<(), String> {
            if hub_sizes != [5, 5, 5] {
                return Err(format!("the hub grows with each page: {hub_sizes:?}"));
            }
            if kept != [Some(10), Some(20), Some(30)] {
                return Err(format!("an island that stayed lost a value: {kept:?}"));
            }
            if released != [None, None, None] {
                return Err(format!("nothing has these signals: {released:?}"));
            }
            let nested = for_js[1].as_str().unwrap_or_default();
            let tasks = serde_json::json!([{ "$frosh_signal": nested }]);
            if for_js[0] != serde_json::json!({ "tasks": tasks, nested: 30, "not_live": 7 }) {
                return Err(format!("JS must get the live values: {for_js}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.signal-lifetime+2/test]
    #[test]
    fn islands_let_go_of_former_signals() -> Result<(), String> {
        struct Report {
            before: Vec<Option<i32>>,
            after: Vec<Option<i32>>,
            unmounted: Vec<Option<i32>>,
        }

        fn produce() -> Report {
            with_live_signals(run_page)
        }

        fn run_page() -> Report {
            let signals = [1, 2, 3].map(IslandSignal::new);
            let ids = signals.each_ref().map(|signal| signal.id().to_owned());
            let island = IslandLifecycle::default();
            for (id, value) in ids.iter().zip(1..) {
                write_hub_signal(id, &value);
                hold_signal(id, &island);
            }
            let binding = subscribe_hub_signal_with_id(&ids[1], Json::default(), |_| {});
            let visit = || {
                replace_signals_from_state(&ClientState::default());
                signals
                    .each_ref()
                    .map(|signal| read_hub_signal(signal.id()))
                    .to_vec()
            };
            let before = visit();
            island.let_go_of(&ids[..2]);
            let after = visit();
            unsubscribe_hub_signal(&ids[1], binding);
            island.teardown();
            Report {
                before,
                after,
                unmounted: visit(),
            }
        }

        fn assert_report(
            Report {
                before,
                after,
                unmounted,
            }: Report,
        ) -> Result<(), String> {
            if before != [Some(1), Some(2), Some(3)] {
                return Err(format!("the island lost a signal: {before:?}"));
            }
            if after != [None, Some(2), Some(3)] {
                return Err(format!("only the first has no use left: {after:?}"));
            }
            if unmounted != [None; 3] {
                return Err(format!("the island is gone: {unmounted:?}"));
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
            subscribe_hub_signal("dedup_sig", Json::of(&10).unwrap(), move |_| {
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

    #[test]
    fn page_signals_isolate_pages_and_support_reentrant_entry() -> Result<(), String> {
        let page_a = super::PageSignals::new();
        let page_b = super::PageSignals::new();

        page_a.enter(|| {
            write_hub_signal("shared", &1i32);
            page_a.enter(|| {
                if read_hub_signal::<i32>("shared") != Some(1) {
                    panic!("re-entrant enter lost signal value");
                }
                write_hub_signal("shared", &2i32);
            });
        });

        page_b.enter(|| {
            if read_hub_signal::<i32>("shared").is_some() {
                panic!("page_b saw page_a signal");
            }
            write_hub_signal("shared", &99i32);
        });

        let a_val = page_a.enter(|| read_hub_signal::<i32>("shared"));
        let b_val = page_b.enter(|| read_hub_signal::<i32>("shared"));
        let outside = read_hub_signal::<i32>("shared");
        if (a_val, b_val, outside) != (Some(2), Some(99), None) {
            return Err(format!(
                "expected (Some(2), Some(99), None), got ({a_val:?}, {b_val:?}, {outside:?})"
            ));
        }
        Ok(())
    }
}
