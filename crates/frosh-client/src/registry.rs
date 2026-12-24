#[cfg(target_arch = "wasm32")]
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
#[cfg(target_arch = "wasm32")]
use std::rc::Rc;

use dioxus::dioxus_vdom::ComponentFunction;
#[cfg(target_arch = "wasm32")]
use dioxus::dioxus_vdom::Runtime;
use dioxus::prelude::*;
#[cfg(target_arch = "wasm32")]
use dioxus_web::WebMountHandle;
#[cfg(target_arch = "wasm32")]
use frosh_core::head::HeadHost;
use frosh_core::island::FroshPageState;
#[cfg(target_arch = "wasm32")]
use frosh_core::island::IslandInstance;
#[cfg(target_arch = "wasm32")]
use frosh_core::page_events::EventHost;
#[cfg(target_arch = "wasm32")]
use frosh_core::slot::{SlotHost, read_slots_of};
use serde_json::Value;

#[cfg(target_arch = "wasm32")]
use crate::client_head::DocumentHead;
#[cfg(target_arch = "wasm32")]
use crate::live_props::LiveProps;
#[cfg(target_arch = "wasm32")]
use crate::own_markup::{
    find_all, is_connected, is_own, mark_page, read_attribute, write_attribute,
};
#[cfg(target_arch = "wasm32")]
use crate::page_events::{self, PageEvents};
#[cfg(target_arch = "wasm32")]
use crate::restart::Former;
#[cfg(target_arch = "wasm32")]
use crate::slot_reviver::{IslandSlots, IslandSource};

#[cfg(target_arch = "wasm32")]
type IslandMounter =
    Box<dyn Fn(Value, web_sys::Element, &Rc<IslandSource>, Start) -> Result<(), String>>;

#[cfg(target_arch = "wasm32")]
enum Start {
    Hydrate,
    Again {
        former: Rc<Former>,
        /// When the island broke, in milliseconds.
        breaks: Vec<f64>,
    },
}

/// Gives a mounted island the props and slots of a later response.
#[cfg(target_arch = "wasm32")]
type IslandUpdater =
    Box<dyn Fn(&Rc<MountedIsland>, Value, &Rc<IslandSource>) -> Result<(), String>>;

#[cfg(not(target_arch = "wasm32"))]
type IslandMounter = Box<dyn Fn(Value) -> Result<String, String>>;

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
// These read what a node has from the DOM. In a form, `node[name]` may be a field
// with that name instead.
const read = (node, name) => Reflect.get(Object.getPrototypeOf(node), name, node);
const call = (node, name, ...args) => read(node, name).apply(node, args);

// Answers the islands in `root`, which can be one itself.
export function islands_in(root) {
    const isElement = root instanceof Element;
    if (!isElement && !(root instanceof Document)) return [];
    const islands = "[data-frosh-island][data-frosh-id]";
    const itself = isElement && call(root, "matches", islands) ? [root] : [];
    return [...itself, ...call(root, "querySelectorAll", islands)];
}

export function sync_ssr_form_values(root) {
    for (const ta of call(root, "querySelectorAll", "textarea[value]")) {
        const attr = ta.getAttribute("value");
        if (attr !== null && ta.value === "") {
            ta.value = attr;
        }
    }
    for (const sel of call(root, "querySelectorAll", "select[value]")) {
        const attr = sel.getAttribute("value");
        if (attr !== null && sel.value !== attr) {
            sel.value = attr;
        }
    }
}

export function install_wasm_island_unmounter(fn_val) {
    if (typeof window !== "undefined") {
        window.__froshUnmountWasmIsland = fn_val;
    }
}

export function mount_id_of(el) {
    return el.__froshMountId;
}

export function attach_wasm_island_cleanup(el, mount_id) {
    if (!el) return;
    el.__froshMountId = mount_id;
    el.__froshCleanup = () => {
        if (typeof window !== "undefined" && typeof window.__froshUnmountWasmIsland === "function") {
            window.__froshUnmountWasmIsland(mount_id);
        }
    };
}

let resume_tasks;

export function install_task_resumer(fn_val) {
    resume_tasks = fn_val;
}

// Answers the mount id of the island whose listener the browser is calling.
export function handling_island() {
    const place = window.event?.currentTarget;
    if (!(place instanceof Element)) return;
    return call(place, "closest", "[data-frosh-island]")?.__froshMountId;
}

export function report_error(message) {
    console.error(message);
}

export function report_restart(message) {
    console.warn(message);
}

export function report_panic(message) {
    console.error(message);
    // The panic also ended the run of the queue that all islands share, with
    // the work behind it still waiting.
    setTimeout(() => resume_tasks?.(), 0);
}

export function abandon_island(el) {
    el.__froshCleanup = null;
    // Only the island's own task could take its event listeners away. Dioxus
    // finds the handler of an event by this attribute, and has none without it.
    for (const node of [el, ...call(el, "querySelectorAll", "[data-dioxus-id]")]) {
        if (call(node, "closest", "[data-frosh-island]") === el) {
            call(node, "removeAttribute", "data-dioxus-id");
        }
    }
    // Not to be tried again when a later part of the page arrives.
    call(el, "setAttribute", "data-frosh-hydrated", "failed");
}
"#)]
extern "C" {
    fn islands_in(root: &web_sys::Node) -> Vec<web_sys::Element>;
    fn sync_ssr_form_values(root: &web_sys::Element);
    fn install_wasm_island_unmounter(fn_val: &wasm_bindgen::JsValue);
    fn mount_id_of(el: &web_sys::Element) -> Option<u32>;
    fn attach_wasm_island_cleanup(el: &web_sys::Element, mount_id: u32);
    fn install_task_resumer(fn_val: &wasm_bindgen::JsValue);
    fn handling_island() -> Option<u32>;
    fn report_error(message: &str);
    fn report_restart(message: &str);
    fn report_panic(message: &str);
    fn abandon_island(el: &web_sys::Element);
}

#[cfg(target_arch = "wasm32")]
struct MountedIsland {
    name: String,
    element: web_sys::Element,
    mount_id: u32,
    /// An option only so that `drop` can take it.
    handle: Option<WebMountHandle>,
    /// What the log says of a panic at this stage.
    failure: Cell<&'static str>,
    has_panicked: Cell<bool>,
    /// An event handler has panicked, and may have left a signal borrowed.
    has_failed_handler: Cell<bool>,
    runtime: Rc<Runtime>,
    has_rendered: Cell<bool>,
    /// The current props.
    wire: RefCell<Value>,
    slots: Rc<IslandSlots>,
    head: Rc<DocumentHead>,
    breaks: Vec<f64>,
    update: IslandUpdater,
}

/// An island that breaks more often within a minute is not started again. It
/// would send its requests each time, for example.
#[cfg(target_arch = "wasm32")]
const MOST_RESTARTS: usize = 3;

#[cfg(target_arch = "wasm32")]
impl MountedIsland {
    /// Call `settle` after the render that may fail.
    fn expect_render(&self, failure: &'static str) {
        write_attribute(&self.element, "data-frosh-hydrated", "pending");
        self.failure.set(failure);
    }

    fn settle(&self) {
        if !self.has_panicked.get() {
            write_attribute(&self.element, "data-frosh-hydrated", "1");
            self.failure.set("stopped working");
            self.has_rendered.set(true);
            if let Some(former) = self.slots.take_former() {
                former.unmount_closed_slots();
                report_restart(&format!(
                    "frosh: island `{}` has started again, without the state it had",
                    self.name
                ));
            }
        }
    }

    /// Answers whether a panic has ended the island, or will in a later render.
    fn is_broken(&self) -> bool {
        let has_failed_handler = self.has_failed_handler.replace(false);
        self.has_panicked.get() || (has_failed_handler && self.runtime.has_borrowed_values())
    }

    // [spec:frosh:req:islands.slot-events+1]
    fn give_up(&self) {
        unmount_island_by_id(self.mount_id);
        if let Some(former) = self.slots.take_former() {
            former.put_back(&self.element);
        }
        abandon_island(&self.element);
    }

    // [spec:frosh:req:islands.restart]
    fn start_again(self: Rc<Self>) {
        let now = web_sys::js_sys::Date::now();
        let mut breaks = self.breaks.clone();
        breaks.retain(|at| now - at < 60_000.0);
        breaks.push(now);
        let is_shown = is_connected(&self.element);
        if !self.has_rendered.get() || breaks.len() > MOST_RESTARTS || !is_shown {
            self.give_up();
            return;
        }
        unmount_island_by_id(self.mount_id);
        self.head.release();
        let former = Rc::new(Former::take_from(&self.element));
        let (name, element) = (self.name.clone(), self.element.clone());
        let (wire, source) = (self.wire.borrow().clone(), self.slots.source());
        // One that still runs has to stop before the new one renders.
        drop(self);
        let again = Start::Again {
            former: Rc::clone(&former),
            breaks,
        };
        let started = GLOBAL_REGISTRY.with_borrow(|registry| {
            let mounters = registry.as_ref().map(|registry| &registry.mounters);
            match mounters.and_then(|mounters| mounters.get(&name)) {
                Some(mounter) => mounter(wire, element.clone(), &source, again),
                None => Err("it is not registered".to_owned()),
            }
        });
        if let Err(err) = started {
            report_error(&format!(
                "frosh: island `{name}` failed to start again: {err}"
            ));
            former.put_back(&element);
            abandon_island(&element);
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for MountedIsland {
    fn drop(&mut self) {
        if self.has_panicked.get() {
            // Its task panicked, and waking it would panic again.
            std::mem::forget(self.handle.take());
        }
    }
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static ISLANDS: RefCell<HashMap<u32, Rc<MountedIsland>>> = RefCell::new(HashMap::new());
}

/// A panic cannot be caught in the browser. The island that ran is lost, and
/// starts again afterwards. None ran if an event handler panicked, and its island
/// goes on, with its shared signals as they were. The current runtime of Dioxus
/// cannot tell which one that is: a panic leaves it behind, so it would name an
/// island for every later panic.
// [spec:frosh:req:islands.hydration-isolation]
// [spec:frosh:req:islands.later-panics+3]
#[cfg(target_arch = "wasm32")]
fn report_panics() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let listening = page_events::end_running_listener();
        let island = ISLANDS.with(|cell| {
            let islands = cell.try_borrow().ok()?;
            let lost = islands.values().find(|island| {
                let is_running = island
                    .handle
                    .as_ref()
                    .is_some_and(WebMountHandle::is_running);
                is_running && !island.has_panicked.get()
            });
            if let Some(lost) = lost {
                lost.has_panicked.set(true);
                return Some(format!("island `{}` {}: ", lost.name, lost.failure.get()));
            }
            let handling = match listening {
                Some((mount_id, listener)) => {
                    page_events::renew_later(listener);
                    mount_id
                }
                None => handling_island()?,
            };
            let handling = islands.get(&handling)?;
            handling.has_failed_handler.set(true);
            Some(format!(
                "island `{}` failed to handle an event: ",
                handling.name
            ))
        });
        report_panic(&format!("frosh: {}{info}", island.unwrap_or_default()));
        previous(info);
        frosh_core::restore_signals();
    }));
}

// [spec:frosh:req:islands.later-panics+3]
#[cfg(target_arch = "wasm32")]
fn resume_after_panic() {
    let broken: Vec<_> = ISLANDS.with_borrow(|islands| {
        let broken = islands.values().filter(|island| island.is_broken());
        broken.cloned().collect()
    });
    for island in broken {
        island.start_again();
    }
    page_events::renew_listeners();
    wasm_bindgen_futures::spawn_local(async {});
}

thread_local! {
    static NEXT_MOUNT_ID: std::cell::Cell<u32> = const { std::cell::Cell::new(1) };
    static ISLAND_LIFECYCLES: std::cell::RefCell<HashMap<u32, frosh_core::IslandLifecycle>> =
        std::cell::RefCell::new(HashMap::new());
}

fn store_island_lifecycle(lifecycle: frosh_core::IslandLifecycle) -> u32 {
    let mount_id = NEXT_MOUNT_ID.with(|cell| {
        let id = cell.get();
        cell.set(id.wrapping_add(1).max(1));
        id
    });
    ISLAND_LIFECYCLES.with(|cell| {
        cell.borrow_mut().insert(mount_id, lifecycle);
    });
    mount_id
}

pub fn unmount_island_by_id(mount_id: u32) {
    let lifecycle = ISLAND_LIFECYCLES.with(|cell| cell.borrow_mut().remove(&mount_id));
    if let Some(lc) = lifecycle {
        lc.teardown();
    }
}

#[derive(Default)]
pub struct IslandRegistry {
    mounters: HashMap<String, IslandMounter>,
}

impl IslandRegistry {
    pub fn contains(&self, name: &str) -> bool {
        self.mounters.contains_key(name)
    }

    // [spec:frosh:req:islands.real-hydration]
    // [spec:frosh:req:islands.slot-events+1]
    // [spec:frosh:req:security.event-ids]
    #[cfg(target_arch = "wasm32")]
    pub fn register<P, M, D, C>(&mut self, name: impl Into<String>, decode: D, component: C)
    where
        P: Clone + 'static,
        M: 'static,
        D: Fn(Value) -> Result<P, serde_json::Error> + 'static,
        C: ComponentFunction<P, M> + Copy + 'static,
    {
        let name: String = name.into();
        let decode = Rc::new(move |mut wire: Value, source: &Rc<IslandSource>| {
            frosh_core::signal_ref::from_wire(&mut wire);
            let source = Rc::clone(source);
            read_slots_of(source, || decode(wire)).map_err(|e| e.to_string())
        });
        self.mounters.insert(
            name.clone(),
            Box::new(move |wire, root_el, source, start| {
                let props = decode(wire.clone(), source)?;
                let (live_props, mut vdom) = LiveProps::mount(component, props);
                let is_hydrating = matches!(start, Start::Hydrate);
                let (lifecycle, former, breaks) = match start {
                    Start::Hydrate => {
                        sync_ssr_form_values(&root_el);
                        let lifecycle = frosh_core::IslandLifecycle::hydrate(&mut vdom);
                        (lifecycle, None, Vec::new())
                    }
                    Start::Again { former, breaks } => {
                        let lifecycle = frosh_core::IslandLifecycle::start(&mut vdom);
                        (lifecycle, Some(former), breaks)
                    }
                };
                let slots = Rc::new(IslandSlots::new(source, former));
                let unmounted = Rc::clone(&slots);
                lifecycle.on_unmount(move || unmounted.release_signals());
                vdom.insert_any_root_context(Box::new(Rc::clone(&slots) as Rc<dyn SlotHost>));
                let head = Rc::new(DocumentHead::default());
                vdom.insert_any_root_context(Box::new(Rc::clone(&head) as Rc<dyn HeadHost>));
                let mount_id = store_island_lifecycle(lifecycle.clone());
                let events: Rc<dyn EventHost> = Rc::new(PageEvents { mount_id });
                vdom.insert_any_root_context(Box::new(events));
                let cfg = dioxus_web::Config::new()
                    .rootelement(root_el.clone())
                    .hydrate(is_hydrating);
                let runtime = vdom.runtime();
                lifecycle.on_unmount(move || {
                    drop(ISLANDS.with_borrow_mut(|islands| islands.remove(&mount_id)));
                });
                attach_wasm_island_cleanup(&root_el, mount_id);

                let decode = Rc::clone(&decode);
                let update: IslandUpdater = Box::new(move |island, wire, source| {
                    let props = decode(wire.clone(), source)?;
                    let before = island.slots.move_to(source);
                    lifecycle.let_go_of(before.state().signals.keys());
                    let has_changed = *island.wire.borrow() != wire || names_slots(&wire);
                    island.wire.replace(wire);
                    if has_changed {
                        island.expect_render("failed to take its new props");
                        live_props.set(props);
                        // One queue runs all tasks, in order.
                        let island = Rc::clone(island);
                        wasm_bindgen_futures::spawn_local(async move { island.settle() });
                    }
                    Ok(())
                });
                let handle = dioxus_web::launch::launch_virtual_dom_mounted(vdom, cfg);
                let mounted = handle.mounted();
                let island = Rc::new(MountedIsland {
                    name: name.clone(),
                    element: root_el,
                    mount_id,
                    handle: Some(handle),
                    failure: Cell::default(),
                    has_panicked: Cell::default(),
                    has_failed_handler: Cell::default(),
                    runtime,
                    has_rendered: Cell::default(),
                    wire: RefCell::new(wire),
                    slots,
                    head,
                    breaks,
                    update,
                });
                island.expect_render(if is_hydrating {
                    "failed to hydrate"
                } else {
                    "failed to start again"
                });
                ISLANDS.with_borrow_mut(|islands| islands.insert(mount_id, Rc::clone(&island)));
                wasm_bindgen_futures::spawn_local(async move {
                    match mounted.await {
                        Ok(()) => island.settle(),
                        Err(err) => {
                            let MountedIsland { name, failure, .. } = &*island;
                            report_error(&format!(
                                "frosh: island `{name}` {}: {err}",
                                failure.get()
                            ));
                            island.give_up();
                        }
                    }
                });
                Ok(())
            }),
        );
    }

    // [spec:frosh:req:islands.real-hydration]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn register<P, M, D, C>(&mut self, name: impl Into<String>, decode: D, component: C)
    where
        P: Clone + 'static,
        M: 'static,
        D: Fn(Value) -> Result<P, serde_json::Error> + 'static,
        C: ComponentFunction<P, M> + Copy + 'static,
    {
        let label = name.into();
        let component_name = label.clone();
        self.mounters.insert(
            label,
            Box::new(move |mut props_json| {
                frosh_core::signal_ref::from_wire(&mut props_json);
                let props = decode(props_json).map_err(|e| e.to_string())?;
                let mut vdom = VirtualDom::new_with_props(component, props);
                let mount_id =
                    store_island_lifecycle(frosh_core::IslandLifecycle::hydrate(&mut vdom));
                vdom.rebuild_in_place();
                unmount_island_by_id(mount_id);
                Ok(component_name.clone())
            }),
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn hydrate_from_state(
        &self,
        state: &FroshPageState,
    ) -> Result<Vec<(usize, String)>, String> {
        frosh_core::with_live_signals(|| {
            frosh_core::seed_signals_from_state(state);
            let _held = frosh_core::SignalHold::new(state.signals.keys());
            let mut hydrated = Vec::with_capacity(state.islands.len());
            for instance in &state.islands {
                let mounter = self
                    .mounters
                    .get(&instance.name)
                    .ok_or_else(|| format!("unregistered island `{}`", instance.name))?;
                let mounted = mounter(instance.props.clone())?;
                hydrated.push((instance.id, mounted));
            }
            Ok(hydrated)
        })
    }

    // [spec:frosh:req:islands.real-hydration]
    #[cfg(target_arch = "wasm32")]
    pub fn hydrate_document(&self) -> Result<usize, String> {
        let window = web_sys::window().ok_or("missing window")?;
        let document = window.document().ok_or("missing document")?;
        mark_page();
        let source = IslandSource::read(&document, read_document_state(&document)?);
        frosh_core::seed_signals_from_state(&source.state());
        PAGE_SOURCE.with(|cell| cell.replace(Some(Rc::clone(&source))));
        Ok(self.mount_islands(&document.into(), &source))
    }

    /// Hydrates what a client navigation put under `root`, or, when `root` is
    /// the document, a boundary that was streamed into the page.
    #[cfg(target_arch = "wasm32")]
    pub fn hydrate_in_root(
        &self,
        root: &web_sys::Node,
        state: &FroshPageState,
    ) -> Result<usize, String> {
        let window = web_sys::window().ok_or("missing window")?;
        let document = window.document().ok_or("missing document")?;
        mark_page();
        frosh_core::seed_signals_from_state(state);
        let page = PAGE_SOURCE.with(|cell| cell.borrow().clone());
        let source = match page.filter(|_| root.is_same_node(Some(&document))) {
            Some(page) => {
                page.extend(&document, state.clone());
                page
            }
            None => IslandSource::read(&document, state.clone()),
        };
        Ok(self.mount_islands(root, &source))
    }

    /// Mounts the islands of `source` under `root`, and gives those that a swap
    /// kept their new props. One that fails is reported and left as it is.
    // [spec:frosh:req:islands.hydration-isolation]
    // [spec:frosh:req:partials.kept-island-props]
    // [spec:frosh:req:security.inserted-html+1]
    // [spec:frosh:req:partials.form-field-names+2]
    #[cfg(target_arch = "wasm32")]
    fn mount_islands(&self, root: &web_sys::Node, source: &Rc<IslandSource>) -> usize {
        let state = source.state();
        let by_id: HashMap<usize, &IslandInstance> =
            state.islands.iter().map(|i| (i.id, i)).collect();

        let mut count = 0usize;
        for el in islands_in(root).into_iter().filter(|el| is_own(el)) {
            let mark = read_attribute(&el, "data-frosh-hydrated");
            let is_kept = mark.as_deref() == Some("kept");
            if is_kept {
                // A later response must not take the id for one of its own.
                write_attribute(&el, "data-frosh-hydrated", "1");
            } else if mark.is_some() {
                continue;
            }
            let Some(name) = read_attribute(&el, "data-frosh-island") else {
                continue;
            };
            let Some(id_str) = read_attribute(&el, "data-frosh-id") else {
                continue;
            };
            let Ok(id) = id_str.parse::<usize>() else {
                continue;
            };
            // Every response counts its islands from zero, so an element with
            // another name comes from another response.
            let Some(instance) = by_id.get(&id).filter(|instance| instance.name == name) else {
                continue;
            };
            if is_kept {
                let kept = mount_id_of(&el)
                    .and_then(|id| ISLANDS.with_borrow(|islands| islands.get(&id).cloned()));
                if let Some(island) = kept
                    && let Err(err) = (island.update)(&island, instance.props.clone(), source)
                {
                    report_error(&format!(
                        "frosh: island `{name}` ({id}) keeps its old props: {err}"
                    ));
                }
                continue;
            }
            let mounted = match self.mounters.get(&name) {
                Some(mounter) => {
                    mounter(instance.props.clone(), el.clone(), source, Start::Hydrate)
                }
                None => Err("it is not registered".to_owned()),
            };
            match mounted {
                Ok(()) => count += 1,
                Err(err) => report_error(&format!(
                    "frosh: island `{name}` ({id}) failed to hydrate: {err}"
                )),
            }
        }
        count
    }
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static GLOBAL_REGISTRY: std::cell::RefCell<Option<IslandRegistry>> =
        const { std::cell::RefCell::new(None) };
    /// What the document came with, including the boundaries streamed so far.
    static PAGE_SOURCE: std::cell::RefCell<Option<Rc<IslandSource>>> =
        const { std::cell::RefCell::new(None) };
}

// [spec:frosh:req:islands.client-boot]
// [spec:frosh:req:islands.js-island]
#[cfg(target_arch = "wasm32")]
pub fn install_global_registry(registry: IslandRegistry) {
    use wasm_bindgen::closure::Closure;

    crate::signal_bridge::install_signal_bridge();
    let unmounter = Closure::<dyn Fn(u32)>::new(unmount_island_by_id);
    install_wasm_island_unmounter(unmounter.as_ref());
    unmounter.forget();
    let resumer = Closure::<dyn Fn()>::new(resume_after_panic);
    install_task_resumer(resumer.as_ref());
    resumer.forget();
    static REPORT_PANICS: std::sync::Once = std::sync::Once::new();
    REPORT_PANICS.call_once(report_panics);
    GLOBAL_REGISTRY.with(|cell| {
        *cell.borrow_mut() = Some(registry);
    });
}

// [spec:frosh:req:islands.client-boot]
#[cfg(target_arch = "wasm32")]
pub fn hydrate_document_global() -> Result<usize, String> {
    GLOBAL_REGISTRY.with(|cell| {
        let borrow = cell.borrow();
        let reg = borrow
            .as_ref()
            .ok_or_else(|| "global IslandRegistry not installed".to_owned())?;
        reg.hydrate_document()
    })
}

// [spec:frosh:req:islands.client-boot]
#[cfg(target_arch = "wasm32")]
pub fn hydrate_root_with_json(root: &web_sys::Node, state_json: &str) -> Result<usize, String> {
    let state = parse_frosh_state(state_json).map_err(|e| format!("invalid state JSON: {e}"))?;
    GLOBAL_REGISTRY.with(|cell| {
        let borrow = cell.borrow();
        let reg = borrow
            .as_ref()
            .ok_or_else(|| "global IslandRegistry not installed".to_owned())?;
        reg.hydrate_in_root(root, &state)
    })
}

/// Mounts the Rust islands in what the client itself just put on the page.
// [spec:frosh:req:islands.slot-reviver+2]
#[cfg(target_arch = "wasm32")]
pub(crate) fn mount_islands_in(target: &web_sys::Element, source: &Rc<IslandSource>) {
    frosh_core::seed_signals_from_state(&source.state());
    GLOBAL_REGISTRY.with(|cell| {
        if let Some(reg) = cell.borrow().as_ref() {
            reg.mount_islands(target, source);
        }
    });
}

/// Slots differ in every response, also where they have the same id.
#[cfg(target_arch = "wasm32")]
fn names_slots(wire: &Value) -> bool {
    match wire {
        Value::Array(items) => items.iter().any(names_slots),
        Value::Object(fields) => {
            fields.contains_key("$frosh_slot") || fields.values().any(names_slots)
        }
        _ => false,
    }
}

pub fn parse_frosh_state(json: &str) -> Result<FroshPageState, serde_json::Error> {
    let trimmed = json.trim();
    if trimmed.is_empty() {
        return Ok(FroshPageState::default());
    }
    serde_json::from_str(trimmed)
}

/// Any element can carry the script's id, such as a heading in a user's text.
// [spec:frosh:req:security.user-html]
#[cfg(target_arch = "wasm32")]
fn read_document_state(document: &web_sys::Document) -> Result<FroshPageState, String> {
    let scripts = find_all(document, "script[id=\"__FROSH_STATE__\"]");
    let Some(script) = scripts.item(0) else {
        return Ok(FroshPageState::default());
    };
    let text = script.text_content().unwrap_or_default();
    parse_frosh_state(&text).map_err(|e| format!("invalid __FROSH_STATE__: {e}"))
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use dioxus::prelude::*;
    use frosh_core::IslandSignal;
    use serde_json::json;

    use super::{
        ISLAND_LIFECYCLES, IslandRegistry, parse_frosh_state, store_island_lifecycle,
        unmount_island_by_id,
    };

    #[derive(Clone, PartialEq)]
    struct CounterProps {
        initial: i32,
    }

    fn counter_island(props: CounterProps) -> Element {
        let count = use_signal(|| props.initial);
        rsx! { button { "{count}" } }
    }

    // [spec:frosh:req:islands.real-hydration/test]
    #[test]
    fn island_registry_decodes_state_and_hydrates_instances() {
        let mut registry = IslandRegistry::default();
        registry.register(
            "Counter",
            |val| {
                let initial = val["initial"].as_i64().ok_or_else(|| {
                    serde_json::Error::io(std::io::Error::other("missing initial"))
                })? as i32;
                Ok(CounterProps { initial })
            },
            counter_island,
        );

        let payload = json!({
            "islands": [
                { "id": 0, "name": "Counter", "props": { "initial": 12 } }
            ]
        })
        .to_string();
        let state = parse_frosh_state(&payload).unwrap();
        let hydrated = registry.hydrate_from_state(&state).unwrap();
        assert_eq!(hydrated, vec![(0, "Counter".to_owned())]);
        assert!(registry.contains("Counter"));
    }

    #[test]
    fn parse_state_handles_empty_and_missing_islands() {
        let empty = parse_frosh_state("   ").unwrap();
        assert!(empty.is_empty());
        assert!(parse_frosh_state("{invalid").is_err());

        let reg = IslandRegistry::default();
        let state = parse_frosh_state(
            &json!({ "islands": [{ "id": 0, "name": "Missing", "props": {} }] }).to_string(),
        )
        .unwrap();
        let err = reg.hydrate_from_state(&state).unwrap_err();
        assert!(err.contains("Missing"));
    }

    // [spec:frosh:req:islands.signal-isolation/test]
    #[test]
    fn hydrating_a_state_leaves_no_signals_behind() -> Result<(), String> {
        struct Report {
            decoded: Vec<i32>,
            left_behind: Option<i32>,
        }

        fn produce() -> Report {
            use std::sync::{Arc, Mutex};

            let decoded = Arc::new(Mutex::new(Vec::new()));
            let decoded_ref = Arc::clone(&decoded);
            let mut registry = IslandRegistry::default();
            registry.register(
                "Counter",
                move |val| {
                    let shared: IslandSignal<i32> = serde_json::from_value(val["shared"].clone())?;
                    let initial = shared.get();
                    decoded_ref.lock().unwrap().push(initial);
                    Ok(CounterProps { initial })
                },
                counter_island,
            );
            for value in [1, 2] {
                let state = json!({
                    "islands": [
                        { "id": 0, "name": "Counter", "props": { "shared": { "$frosh_signal": "n" } } }
                    ],
                    "signals": { "n": value },
                });
                let state = parse_frosh_state(&state.to_string()).unwrap();
                registry.hydrate_from_state(&state).unwrap();
            }
            let decoded = decoded.lock().unwrap().clone();
            Report {
                decoded,
                left_behind: frosh_core::read_hub_signal("n"),
            }
        }

        fn assert_report(
            Report {
                decoded,
                left_behind,
            }: Report,
        ) -> Result<(), String> {
            if decoded != [1, 2] {
                return Err(format!("each state must bring its own value: {decoded:?}"));
            }
            if let Some(value) = left_behind {
                return Err(format!("the thread kept a signal value: {value}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.signal-lifetime+2/test]
    #[test]
    fn mounted_islands_hold_the_signals_they_got() -> Result<(), String> {
        use std::sync::{Arc, Mutex};

        struct Report {
            after_navigation: Vec<Option<i32>>,
        }

        #[derive(Clone)]
        struct SaverProps {
            slotted_id: String,
            count: IslandSignal<i32>,
            reads: Arc<Mutex<Vec<Option<i32>>>>,
        }

        fn saver(props: SaverProps) -> Element {
            let ids = [props.count.id(), &props.slotted_id];
            for id in ids {
                frosh_core::write_hub_signal(id, &5);
            }
            frosh_core::replace_signals_from_state(&Default::default());
            let mut reads = props.reads.lock().unwrap();
            reads.extend(ids.map(frosh_core::read_hub_signal::<i32>));
            rsx! {}
        }

        fn produce() -> Report {
            let reads = Arc::new(Mutex::new(Vec::new()));
            let reads_ref = Arc::clone(&reads);
            let mut registry = IslandRegistry::default();
            registry.register(
                "Saver",
                move |props| {
                    Ok(SaverProps {
                        slotted_id: serde_json::from_value(props["slotted_id"].clone())?,
                        count: serde_json::from_value(props["count"].clone())?,
                        reads: Arc::clone(&reads_ref),
                    })
                },
                saver,
            );
            let [id, slotted_id] = [1, 2].map(|value| IslandSignal::new(value).id().to_owned());
            let props = json!({ "count": { "$frosh_signal": id }, "slotted_id": slotted_id });
            let state = json!({
                "islands": [{ "id": 0, "name": "Saver", "props": props }],
                "signals": { id: 1, slotted_id: 2 },
            });
            let state = parse_frosh_state(&state.to_string()).unwrap();
            registry.hydrate_from_state(&state).unwrap();
            let after_navigation = reads.lock().unwrap().clone();
            Report { after_navigation }
        }

        fn assert_report(Report { after_navigation }: Report) -> Result<(), String> {
            if after_navigation != [Some(5), Some(5)] {
                return Err(format!("the island lost its value: {after_navigation:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.signal-references+1/test]
    #[test]
    fn islands_get_look_alike_data_unchanged() -> Result<(), String> {
        use std::sync::{Arc, Mutex};

        struct Report {
            decoded: Vec<serde_json::Value>,
        }

        fn produce() -> Report {
            let decoded = Arc::new(Mutex::new(Vec::new()));
            let decoded_ref = Arc::clone(&decoded);
            let mut registry = IslandRegistry::default();
            registry.register(
                "Counter",
                move |props| {
                    let shared: IslandSignal<i32> = serde_json::from_value(props["real"].clone())?;
                    let initial = shared.get();
                    decoded_ref.lock().unwrap().push(props["data"].clone());
                    Ok(CounterProps { initial })
                },
                counter_island,
            );
            let props = json!({
                "data": { "$$frosh_signal": "n", "initial": 666 },
                "real": { "$frosh_signal": "n" },
            });
            let state = json!({
                "islands": [{ "id": 0, "name": "Counter", "props": props }],
                "signals": { "n": 1 },
            });
            let state = parse_frosh_state(&state.to_string()).unwrap();
            registry.hydrate_from_state(&state).unwrap();
            let decoded = decoded.lock().unwrap().clone();
            Report { decoded }
        }

        fn assert_report(Report { decoded }: Report) -> Result<(), String> {
            if decoded != [json!({ "$frosh_signal": "n", "initial": 666 })] {
                return Err(format!("the island got other data: {decoded:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.signal-sync+1/test]
    #[test]
    fn islands_first_render_what_their_html_shows() -> Result<(), String> {
        use std::sync::{Arc, Mutex};

        struct Report {
            first_renders: Vec<i32>,
        }

        #[derive(Clone)]
        struct ReaderProps {
            shared: IslandSignal<i32>,
            renders: Arc<Mutex<Vec<i32>>>,
        }

        fn reader(props: ReaderProps) -> Element {
            let value = props.shared.bind_signal();
            props.renders.lock().unwrap().push(value());
            rsx! { "{value}" }
        }

        fn produce() -> Report {
            let renders = Arc::new(Mutex::new(Vec::new()));
            let renders_ref = Arc::clone(&renders);
            let mut registry = IslandRegistry::default();
            registry.register(
                "Reader",
                move |shared| {
                    Ok(ReaderProps {
                        shared: serde_json::from_value(shared)?,
                        renders: Arc::clone(&renders_ref),
                    })
                },
                reader,
            );
            let state = json!({
                "islands": [
                    { "id": 0, "name": "Reader", "props": { "$frosh_signal": "n" } },
                    { "id": 1, "name": "Reader", "props": { "$frosh_signal": "n", "initial": 2 } },
                ],
                "signals": { "n": 1 },
            });
            let state = parse_frosh_state(&state.to_string()).unwrap();
            registry.hydrate_from_state(&state).unwrap();
            let first_renders = renders.lock().unwrap().clone();
            Report { first_renders }
        }

        fn assert_report(Report { first_renders }: Report) -> Result<(), String> {
            if first_renders != [1, 2] {
                return Err(format!("expected the server's 1 and 2: {first_renders:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn unmount_island_runs_lifecycle_teardown() -> Result<(), String> {
        use std::sync::{Arc, Mutex};

        struct UnmountReport {
            active_before: usize,
            active_after: usize,
            teardown_count: usize,
            hydrated_count: usize,
        }

        fn produce() -> UnmountReport {
            let mut registry = IslandRegistry::default();
            registry.register(
                "Counter",
                |val| {
                    let initial = val["initial"].as_i64().ok_or_else(|| {
                        serde_json::Error::io(std::io::Error::other("missing initial"))
                    })? as i32;
                    Ok(CounterProps { initial })
                },
                counter_island,
            );
            let state = parse_frosh_state(
                &json!({ "islands": [{ "id": 0, "name": "Counter", "props": { "initial": 1 } }] })
                    .to_string(),
            )
            .unwrap();
            let hydrated_count = registry.hydrate_from_state(&state).unwrap().len();

            let hits = Arc::new(Mutex::new(0usize));
            let hits_ref = Arc::clone(&hits);
            let lifecycle = frosh_core::IslandLifecycle::default();
            lifecycle.on_unmount(move || {
                *hits_ref.lock().unwrap() += 1;
            });
            let mount_id = store_island_lifecycle(lifecycle);
            let active_before = ISLAND_LIFECYCLES.with(|cell| cell.borrow().len());
            unmount_island_by_id(mount_id);
            let active_after = ISLAND_LIFECYCLES.with(|cell| cell.borrow().len());
            let teardown_count = *hits.lock().unwrap();

            UnmountReport {
                active_before,
                active_after,
                teardown_count,
                hydrated_count,
            }
        }

        fn assert_report(
            UnmountReport {
                active_before,
                active_after,
                teardown_count,
                hydrated_count,
            }: UnmountReport,
        ) -> Result<(), String> {
            if hydrated_count != 1 {
                return Err(format!("expected 1 hydrated island, got {hydrated_count}"));
            }
            if active_before < 1 {
                return Err(format!(
                    "expected active lifecycle entry, got {active_before}"
                ));
            }
            if active_after != active_before - 1 {
                return Err(format!(
                    "expected active count to drop by 1 ({active_before} -> {active_after})"
                ));
            }
            if teardown_count != 1 {
                return Err(format!("expected teardown once, got {teardown_count}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}

#[cfg(test)]
#[cfg(target_arch = "wasm32")]
mod wasm_tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use dioxus::prelude::*;
    use serde_json::json;
    use wasm_bindgen_test::wasm_bindgen_test as test;

    use super::{
        IslandRegistry, PAGE_SOURCE, hydrate_document_global, hydrate_root_with_json,
        install_global_registry, mount_islands_in, parse_frosh_state, store_island_lifecycle,
        unmount_island_by_id,
    };
    use crate::own_markup::{read_attribute, set_server_html};
    use crate::slot_reviver::IslandSource;

    #[derive(Clone, PartialEq)]
    struct DummyProps;

    fn dummy_island(_props: DummyProps) -> Element {
        rsx! {}
    }

    #[test]
    fn wasm_registry_wires_lifecycle_and_unmounter() -> Result<(), String> {
        struct WasmWireReport {
            registered: bool,
            disposed: bool,
        }

        fn produce() -> WasmWireReport {
            let mut reg = IslandRegistry::default();
            reg.register("Dummy", |_| Ok(DummyProps), dummy_island);
            let registered = reg.contains("Dummy");
            install_global_registry(reg);
            let flag = Rc::new(Cell::new(false));
            let flag_clone = Rc::clone(&flag);
            let lifecycle = frosh_core::IslandLifecycle::default();
            lifecycle.on_unmount(move || flag_clone.set(true));
            let mount_id = store_island_lifecycle(lifecycle);
            unmount_island_by_id(mount_id);
            WasmWireReport {
                registered,
                disposed: flag.get(),
            }
        }

        fn assert_report(
            WasmWireReport {
                registered,
                disposed,
            }: WasmWireReport,
        ) -> Result<(), String> {
            if !registered {
                return Err("expected Dummy island to be registered".to_owned());
            }
            if !disposed {
                return Err("expected mount teardown callback to run on unmount".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.real-hydration/test]
    #[test]
    fn page_and_partial_islands_mount_once() -> Result<(), String> {
        struct Report {
            on_page: usize,
            on_page_again: usize,
            in_partial: usize,
        }

        fn produce() -> Report {
            let mut reg = IslandRegistry::default();
            reg.register("Dummy", |_| Ok(DummyProps), dummy_island);
            install_global_registry(reg);

            let document = web_sys::window().unwrap().document().unwrap();
            let island = "<div data-frosh-island=\"Dummy\" data-frosh-id=\"0\"></div>";
            let state = "{\"islands\":[{\"id\":0,\"name\":\"Dummy\",\"props\":{}}]}";
            set_server_html(
                &document.body().unwrap(),
                &format!(
                    "{island}<script id=\"__FROSH_STATE__\" type=\"application/json\">{state}</script>"
                ),
            );
            let on_page = hydrate_document_global().unwrap();
            let on_page_again = hydrate_document_global().unwrap();
            let region = document.create_element("div").unwrap();
            set_server_html(&region, island);
            Report {
                on_page,
                on_page_again,
                in_partial: hydrate_root_with_json(&region, state).unwrap(),
            }
        }

        fn assert_report(
            Report {
                on_page,
                on_page_again,
                in_partial,
            }: Report,
        ) -> Result<(), String> {
            if (on_page, on_page_again, in_partial) != (1, 0, 1) {
                return Err(format!(
                    "mounted {on_page}, then {on_page_again}, and {in_partial} in a partial"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.hydration-isolation/test]
    #[test]
    fn islands_mount_past_one_that_fails() -> Result<(), String> {
        struct Report {
            on_page: usize,
            in_partial: usize,
            in_slot: u32,
            first_mark: Option<String>,
        }

        fn registry() -> IslandRegistry {
            let mut reg = IslandRegistry::default();
            reg.register("Dummy", |_| Ok(DummyProps), dummy_island);
            let broken = |_| Err(serde_json::Error::io(std::io::Error::other("broken")));
            reg.register("Broken", broken, dummy_island);
            reg
        }

        fn produce() -> Report {
            let mut html = String::new();
            let mut islands = Vec::new();
            for (id, name) in ["Broken", "Unknown", "Dummy", "Renamed"]
                .into_iter()
                .enumerate()
            {
                html.push_str(&format!(
                    "<i data-frosh-island=\"{name}\" data-frosh-id=\"{id}\"></i>"
                ));
                let name = if name == "Renamed" { "Dummy" } else { name };
                islands.push(json!({ "id": id, "name": name, "props": {} }));
            }
            let json = json!({ "islands": islands }).to_string();
            let state = parse_frosh_state(&json).unwrap();

            let document = web_sys::window().unwrap().document().unwrap();
            set_server_html(
                &document.body().unwrap(),
                &format!(
                    "{html}<script id=\"__FROSH_STATE__\" type=\"application/json\">{json}</script>"
                ),
            );
            let region = document.create_element("div").unwrap();
            set_server_html(&region, &html);
            let slot = document.create_element("div").unwrap();
            set_server_html(&slot, &html);
            install_global_registry(registry());
            mount_islands_in(&slot, &IslandSource::read(&document, state.clone()));
            let mounted_in_slot = slot.query_selector_all("[data-frosh-hydrated]").unwrap();
            let sound = slot.query_selector("[data-frosh-island=Dummy]").unwrap();
            Report {
                on_page: registry().hydrate_document().unwrap(),
                in_partial: registry().hydrate_in_root(&region, &state).unwrap(),
                in_slot: mounted_in_slot.length(),
                first_mark: sound.unwrap().get_attribute("data-frosh-hydrated"),
            }
        }

        fn assert_report(
            Report {
                on_page,
                in_partial,
                in_slot,
                first_mark,
            }: Report,
        ) -> Result<(), String> {
            if first_mark.as_deref() != Some("pending") {
                return Err(format!("marked {first_mark:?} before it rendered"));
            }
            if (on_page, in_partial, in_slot) != (1, 1, 1) {
                return Err(format!(
                    "one sound island each, got {on_page} on the page, {in_partial} in a partial, {in_slot} in a slot"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:security.inserted-html+1/test]
    #[test]
    fn copies_of_islands_and_slots_stay_dead() -> Result<(), String> {
        struct Report {
            mounted: usize,
            is_original: bool,
            slot: String,
        }

        fn produce() -> Report {
            let mut reg = IslandRegistry::default();
            reg.register("Dummy", |_| Ok(DummyProps), dummy_island);
            install_global_registry(reg);
            let document = web_sys::window().unwrap().document().unwrap();
            let region = document.create_element("div").unwrap();
            document.body().unwrap().append_child(&region).unwrap();
            let island = "<i data-frosh-island=\"Dummy\" data-frosh-id=\"0\"></i>";
            let slot = "<template data-frosh-slot=\"7\">sent</template>";
            set_server_html(&region, &format!("{island}{slot}"));
            let original = region.first_element_child().unwrap();
            let note = document.create_element("div").unwrap();
            note.set_inner_html(&format!("{island}{}", slot.replace("sent", "copied")));
            region.prepend_with_node_1(&note).unwrap();
            region
                .append_child(&note.clone_node_with_deep(true).unwrap())
                .unwrap();

            let state = json!({ "islands": [{ "id": 0, "name": "Dummy", "props": {} }] });
            let state = parse_frosh_state(&state.to_string()).unwrap();
            let source = IslandSource::read(&document, state.clone());
            let mounted = super::GLOBAL_REGISTRY.with(|cell| {
                let registry = cell.borrow();
                registry
                    .as_ref()
                    .unwrap()
                    .hydrate_in_root(&region, &state)
                    .unwrap()
            });
            let report = Report {
                mounted,
                is_original: original.has_attribute("data-frosh-hydrated"),
                slot: source.slot_text(7),
            };
            region.remove();
            report
        }

        fn assert_report(
            Report {
                mounted,
                is_original,
                slot,
            }: Report,
        ) -> Result<(), String> {
            if mounted != 1 || !is_original {
                return Err(format!("{mounted} mounted, the original: {is_original}"));
            }
            if slot != "sent" {
                return Err(format!("the slot shows what is {slot:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:partials.form-field-names+2/test]
    #[test]
    fn islands_in_a_form_mount_whatever_its_fields() -> Result<(), String> {
        struct Report {
            is_hidden: bool,
            marks: [Option<String>; 2],
        }

        fn produce() -> Report {
            let mut reg = IslandRegistry::default();
            reg.register("Dummy", |_| Ok(DummyProps), dummy_island);
            install_global_registry(reg);
            let document = web_sys::window().unwrap().document().unwrap();
            let region = document.create_element("div").unwrap();
            document.body().unwrap().append_child(&region).unwrap();
            set_server_html(
                &region,
                "<form><input name=\"querySelectorAll\"><input name=\"contains\"><input name=\"matches\">\
                 <input name=\"hasAttribute\"><i data-frosh-island=\"Dummy\" data-frosh-id=\"0\"></i></form>\
                 <form data-frosh-island=\"Dummy\" data-frosh-id=\"1\"><input name=\"getAttribute\">\
                 </form>",
            );
            let form = region.first_element_child().unwrap();
            let hidden = web_sys::js_sys::Reflect::get(&form, &"contains".into()).unwrap();
            let instance = |id| json!({ "id": id, "name": "Dummy", "props": {} });
            let state = json!({ "islands": [instance(0), instance(1)] }).to_string();
            let around = region.last_element_child().unwrap();
            let islands = [form.last_element_child().unwrap(), around.clone()];
            hydrate_root_with_json(&form, &state).unwrap();
            hydrate_root_with_json(&around, &state).unwrap();
            let report = Report {
                is_hidden: hidden.is_object() && !hidden.is_function(),
                marks: islands.map(|island| read_attribute(&island, "data-frosh-hydrated")),
            };
            region.remove();
            report
        }

        fn assert_report(Report { is_hidden, marks }: Report) -> Result<(), String> {
            if !is_hidden {
                return Err("the fields hide nothing, so this tests nothing".to_owned());
            }
            let [inside, around] = marks;
            inside.ok_or("the island in the form was not found")?;
            around.ok_or("the form that is an island was not found")?;
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:partials.kept-island-props/test]
    #[test]
    fn kept_islands_render_again_for_other_props() -> Result<(), String> {
        struct Report {
            marks: Vec<(&'static str, Option<String>)>,
        }

        fn produce() -> Report {
            let mut reg = IslandRegistry::default();
            let decode = |props| match props {
                serde_json::Value::Object(_) => Ok(DummyProps),
                _ => Err(serde_json::Error::io(std::io::Error::other("no object"))),
            };
            reg.register("Broken", decode, dummy_island);
            install_global_registry(reg);
            let document = web_sys::window().unwrap().document().unwrap();
            let region = document.create_element("div").unwrap();
            set_server_html(
                &region,
                "<i data-frosh-island=\"Broken\" data-frosh-id=\"0\"></i>",
            );
            let island = region.first_element_child().unwrap();
            let hydrate = |props| {
                let state = json!({ "islands": [{ "id": 0, "name": "Broken", "props": props }] });
                hydrate_root_with_json(&region, &state.to_string()).unwrap();
                island.get_attribute("data-frosh-hydrated")
            };
            hydrate(json!({ "level": 1 }));
            let responses = [
                ("same", json!({ "level": 1 })),
                ("other", json!({ "level": 2 })),
                ("undecodable", json!(3)),
                ("still the last", json!({ "level": 2 })),
                ("slot", json!({ "body": { "$frosh_slot": 0 } })),
                ("same slot id", json!({ "body": { "$frosh_slot": 0 } })),
            ];
            let marks = responses.map(|(name, props)| {
                island.set_attribute("data-frosh-hydrated", "kept").unwrap();
                (name, hydrate(props))
            });
            Report {
                marks: marks.to_vec(),
            }
        }

        fn assert_report(Report { marks }: Report) -> Result<(), String> {
            let rendering: Vec<_> = marks
                .iter()
                .filter(|(_, mark)| mark.as_deref() == Some("pending"))
                .map(|(name, _)| *name)
                .collect();
            if rendering != ["other", "slot", "same slot id"] {
                return Err(format!("unexpected renders: {marks:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn islands_with_a_head_mount() -> Result<(), String> {
        struct Report {
            mounted: usize,
        }

        fn head_island(_props: DummyProps) -> Element {
            rsx! {
                frosh_core::Head { title { "Island" } }
            }
        }

        fn produce() -> Report {
            let mut reg = IslandRegistry::default();
            reg.register("Titled", |_| Ok(DummyProps), head_island);
            install_global_registry(reg);
            let document = web_sys::window().unwrap().document().unwrap();
            let region = document.create_element("div").unwrap();
            set_server_html(
                &region,
                "<i data-frosh-island=\"Titled\" data-frosh-id=\"0\">\
                 <template data-frosh-client-head=\"true\"><title>Island</title></template></i>",
            );
            let state = json!({ "islands": [{ "id": 0, "name": "Titled", "props": {} }] });
            Report {
                mounted: hydrate_root_with_json(&region, &state.to_string()).unwrap(),
            }
        }

        fn assert_report(Report { mounted }: Report) -> Result<(), String> {
            if mounted != 1 {
                return Err(format!("expected one mounted island, got {mounted}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.streaming-late-content/test]
    #[test]
    fn boundaries_join_the_record_of_their_page() -> Result<(), String> {
        struct Report {
            after_boundary: usize,
            after_swap: usize,
        }

        fn produce() -> Report {
            let state = |id: usize| {
                let island = json!({ "id": id, "name": "Dummy", "props": {} });
                json!({ "islands": [island] }).to_string()
            };
            let known = || {
                PAGE_SOURCE.with(|cell| {
                    let source = cell.borrow().clone().unwrap();
                    source.state().islands.len()
                })
            };
            let mut reg = IslandRegistry::default();
            reg.register("Dummy", |_| Ok(DummyProps), dummy_island);
            let document = web_sys::window().unwrap().document().unwrap();
            set_server_html(
                &document.body().unwrap(),
                &format!(
                    "<script id=\"__FROSH_STATE__\" type=\"application/json\">{}</script>",
                    state(0)
                ),
            );
            reg.hydrate_document().unwrap();
            let late = parse_frosh_state(&state(1)).unwrap();
            reg.hydrate_in_root(&document, &late).unwrap();
            let after_boundary = known();
            let region = document.create_element("div").unwrap();
            reg.hydrate_in_root(&region, &late).unwrap();
            Report {
                after_boundary,
                after_swap: known(),
            }
        }

        fn assert_report(
            Report {
                after_boundary,
                after_swap,
            }: Report,
        ) -> Result<(), String> {
            if (after_boundary, after_swap) != (2, 2) {
                return Err(format!(
                    "the page knows {after_boundary} islands, and {after_swap} after a swap"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:security.user-html/test]
    #[test]
    fn page_state_comes_from_the_state_script() -> Result<(), String> {
        struct Report {
            islands: Vec<String>,
        }

        fn produce() -> Report {
            let document = web_sys::window().unwrap().document().unwrap();
            let state = |name: &str| {
                format!("{{\"islands\":[{{\"id\":0,\"name\":\"{name}\",\"props\":{{}}}}]}}")
            };
            set_server_html(
                &document.body().unwrap(),
                &format!(
                    "<img name=\"querySelectorAll\"><h2 id=\"__FROSH_STATE__\">{}</h2>\
                 <script id=\"__FROSH_STATE__\" type=\"application/json\">{}</script>",
                    state("Forged"),
                    state("Own"),
                ),
            );
            let state = super::read_document_state(&document).unwrap();
            document.body().unwrap().set_inner_html("");
            Report {
                islands: state.islands.into_iter().map(|i| i.name).collect(),
            }
        }

        fn assert_report(Report { islands }: Report) -> Result<(), String> {
            if islands != ["Own"] {
                return Err(format!("the page's state names {islands:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}

#[cfg(test)]
#[cfg(target_arch = "wasm32")]
mod event_tests;
