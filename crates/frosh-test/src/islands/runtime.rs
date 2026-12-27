use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use dioxus::dioxus_vdom::{ErrorContext, Event, ScopeId, VirtualDom, try_consume_context};
use dioxus::html::PlatformEventData;
use frosh_core::head::HeadHost;
use frosh_core::json::Json;
use frosh_core::page_events::{EventHost, EventSource};
use frosh_core::signal_ref::from_wire;
use frosh_core::slot::{SlotHost, read_slots_of_source};
use frosh_core::{ClientIsland, ClientState, IslandLifecycle, PageSignals};

use super::event_host::{IslandEventHost, PageEventBus, payload_to_string};
use super::head_host::{HeadTracker, HeadlessHeadHost};
use super::registry::{PropsUpdater, TestIslandRegistry};
use super::slot_host::{FormerSlots, HeadlessSlotHost, ResponseSource, SlotAction};
use crate::browser::partials::{unmount_unkept, update_active_links_in};
use crate::dom::events::{
    EventOutcome, HeadlessMountedData, dispatch_dom_event, ensure_event_converter,
};
use crate::dom::mutations::IslandMutationState;
use crate::dom::{NodeId, TestDocument};
use crate::scheduler::TestScheduler;

const MAX_FLUSH_PASSES: usize = 64;
const MAX_RESTARTS: usize = 3;

struct MountedIsland {
    mount_id: u64,
    name: String,
    element: NodeId,
    source_id: u64,
    props: Json,
    vdom: VirtualDom,
    mutations: IslandMutationState,
    lifecycle: IslandLifecycle,
    head_host: Rc<HeadlessHeadHost>,
    slot_host: Rc<HeadlessSlotHost>,
    updater: PropsUpdater,
    restarts: usize,
    abandoned: bool,
}

/// Manages hydrated native Rust islands, isolated per-page `IslandSignal`s,
/// `<SlotView>` revival, `<Head>` mirroring, and page events inside a [`TestDocument`].
// [spec:frosh:req:testing.islands]
pub struct IslandRuntime {
    doc: TestDocument,
    registry: TestIslandRegistry,
    scheduler: TestScheduler,
    signals: PageSignals,
    event_bus: Rc<PageEventBus>,
    head_tracker: Rc<RefCell<HeadTracker>>,
    sources: Rc<RefCell<HashMap<u64, Rc<ResponseSource>>>>,
    page_source: Option<Rc<ResponseSource>>,
    slot_actions: Rc<RefCell<Vec<SlotAction>>>,
    mounted: HashMap<u64, MountedIsland>,
    node_to_mount: HashMap<NodeId, u64>,
    next_mount_id: u64,
    next_source_id: u64,
    current_path: String,
    errors: Rc<RefCell<Vec<String>>>,
}

impl IslandRuntime {
    pub fn new(doc: TestDocument, registry: TestIslandRegistry, scheduler: TestScheduler) -> Self {
        ensure_event_converter();
        let errors = Rc::new(RefCell::new(Vec::new()));
        let event_bus = Rc::new(PageEventBus::new(Rc::clone(&errors)));
        Self {
            doc,
            registry,
            scheduler,
            signals: PageSignals::new(),
            event_bus,
            head_tracker: Rc::new(RefCell::new(HeadTracker::default())),
            sources: Rc::new(RefCell::new(HashMap::new())),
            page_source: None,
            slot_actions: Rc::new(RefCell::new(Vec::new())),
            mounted: HashMap::new(),
            node_to_mount: HashMap::new(),
            next_mount_id: 1,
            next_source_id: 1,
            current_path: "/".to_owned(),
            errors,
        }
    }

    pub(crate) fn set_current_path(&mut self, path: &str) {
        self.current_path = path.to_owned();
    }

    pub(crate) fn set_shell_head(&mut self, shell_head_html: &str) {
        self.head_tracker
            .borrow_mut()
            .set_shell_head(&self.doc, shell_head_html);
    }

    pub(crate) fn apply_page_head_delta(&mut self, head_html: &str, keeps_content: bool) {
        self.head_tracker
            .borrow_mut()
            .apply_page_head_delta(&self.doc, head_html, keeps_content);
    }

    pub fn document(&self) -> &TestDocument {
        &self.doc
    }

    pub fn scheduler(&self) -> &TestScheduler {
        &self.scheduler
    }

    pub fn signals(&self) -> &PageSignals {
        &self.signals
    }

    pub fn errors(&self) -> Vec<String> {
        self.errors.borrow().clone()
    }

    pub fn clear_errors(&self) {
        self.errors.borrow_mut().clear();
    }

    pub fn mounted_count(&self) -> usize {
        self.mounted.len()
    }

    /// Reads `<script id="__FROSH_STATE__">` from the document, seeds live
    /// signals, adopts SSR `<Head>` markers, and hydrates every island.
    pub fn hydrate_document(&mut self) -> Result<usize, String> {
        self.hydrate_document_with_shell_head(None)
    }

    pub(crate) fn hydrate_document_with_shell_head(
        &mut self,
        shell_head_html: Option<&str>,
    ) -> Result<usize, String> {
        let state = read_document_state(&self.doc)?;
        let root = self.doc.document_node();
        self.head_tracker
            .borrow_mut()
            .adopt_ssr_markers(&self.doc, shell_head_html);
        let slots = ResponseSource::collect_templates(&self.doc, root);
        let source = self.register_source(state.clone(), slots);
        self.page_source = Some(Rc::clone(&source));
        self.signals.enter(|| {
            frosh_core::seed_signals_from_state(&state);
        });
        let count = self.mount_islands_in(root, &source);
        self.flush();
        self.head_tracker.borrow_mut().prune_unclaimed(&self.doc);
        Ok(count)
    }

    /// Merges late streamed boundary state and slot templates into the page's
    /// active source, seeding new signals without overwriting live ones, and
    /// hydrates any newly arrived islands.
    // [spec:frosh:req:testing.streaming]
    pub fn hydrate_stream_boundary(
        &mut self,
        state: ClientState,
        slots: HashMap<usize, NodeId>,
    ) -> usize {
        self.signals.enter(|| {
            frosh_core::seed_signals_from_state(&state);
        });
        let source = match &self.page_source {
            Some(page) => {
                page.extend(state, slots);
                Rc::clone(page)
            }
            None => {
                let fresh = self.register_source(state, slots);
                self.page_source = Some(Rc::clone(&fresh));
                fresh
            }
        };
        let root = self.doc.document_node();
        let count = self.mount_islands_in(root, &source);
        self.flush();
        self.head_tracker.borrow_mut().prune_unclaimed(&self.doc);
        count
    }

    /// Hydrates islands introduced under `root` (e.g. from a `<Partial>` swap),
    /// updating any `data-frosh-hydrated="kept"` islands with their new props.
    pub fn hydrate_in_root(
        &mut self,
        root: NodeId,
        state: ClientState,
        slots: HashMap<usize, NodeId>,
        replace_signals: bool,
    ) -> usize {
        let source = self.register_source(state.clone(), slots);
        self.signals.enter(|| {
            if replace_signals {
                frosh_core::replace_signals_from_state(&state);
            } else {
                frosh_core::seed_signals_from_state(&state);
            }
        });
        let count = self.mount_islands_in(root, &source);
        self.flush();
        count
    }

    /// Unmounts every hydrated island contained inside `root` (excluding `root` itself
    /// unless `include_root` is true).
    pub fn unmount_in(&mut self, root: NodeId, include_root: bool) {
        let mut to_unmount = Vec::new();
        if include_root && let Some(&id) = self.node_to_mount.get(&root) {
            to_unmount.push(id);
        }
        if let Ok(nodes) = self.doc.query_all_from(root, "[data-frosh-island]") {
            for node in nodes {
                if let Some(&id) = self.node_to_mount.get(&node) {
                    to_unmount.push(id);
                }
            }
        }
        let signals = self.signals.clone();
        signals.enter(|| {
            for id in to_unmount {
                self.unmount_island(id);
            }
        });
    }

    /// Dispatches a DOM event on `target`, running listeners inside this page's
    /// isolated `SignalHub` and flushing all resulting renders/effects/slots/head.
    pub fn dispatch_event(
        &mut self,
        target: NodeId,
        event_name: &str,
        payload: PlatformEventData,
        bubbles: bool,
    ) -> EventOutcome {
        let mut panicked_islands = Vec::new();
        let outcome = self.signals.enter(|| {
            dispatch_dom_event(
                &self.doc,
                target,
                event_name,
                payload,
                bubbles,
                |binding, event| {
                    let Some(island) = self.mounted.get(&binding.island_id) else {
                        return;
                    };
                    if island.abandoned {
                        return;
                    }
                    let runtime = island.vdom.runtime();
                    let name = island.name.clone();
                    let res = catch_unwind(AssertUnwindSafe(|| {
                        runtime.handle_event(
                            &binding.event,
                            event.clone().into_any(),
                            binding.element_id,
                        );
                    }));
                    if let Err(payload) = res {
                        frosh_core::restore_signals();
                        let msg = payload_to_string(payload);
                        self.errors.borrow_mut().push(format!(
                            "frosh: island `{name}` panicked in `{}` handler: {msg}",
                            binding.event
                        ));
                        if runtime.has_borrowed_values() {
                            panicked_islands.push(binding.island_id);
                        }
                    }
                },
            )
        });
        for id in panicked_islands {
            self.recover_island(id);
        }
        self.flush();
        outcome
    }

    /// Dispatches a window event to all `use_window_event` listeners on this page.
    pub fn dispatch_window_event(&mut self, event_name: &str, payload: PlatformEventData) -> bool {
        let prevented = self.signals.enter(|| {
            self.event_bus
                .dispatch(EventSource::Window, event_name, payload)
        });
        self.flush();
        prevented
    }

    /// Dispatches a document event to all `use_document_event` listeners on this page.
    pub fn dispatch_document_event(
        &mut self,
        event_name: &str,
        payload: PlatformEventData,
    ) -> bool {
        let prevented = self.signals.enter(|| {
            self.event_bus
                .dispatch(EventSource::Document, event_name, payload)
        });
        self.flush();
        prevented
    }

    /// Drives the scheduler, polls Dioxus tasks/effects, renders dirty islands,
    /// fires `onmounted`, mirrors `<Head>`, and revives/unmounts `<Slot>`s until
    /// the page reaches quiescence.
    pub fn flush(&mut self) {
        let mut idle_passes = 0usize;
        for _ in 0..MAX_FLUSH_PASSES {
            self.scheduler.run_until_parked();
            let mut progress = false;
            let mut broken = Vec::new();
            let ids: Vec<u64> = self.mounted.keys().copied().collect();

            self.signals.enter(|| {
                for id in ids {
                    let Some(island) = self.mounted.get_mut(&id) else {
                        continue;
                    };
                    if island.abandoned {
                        continue;
                    }
                    let pre_children = self.doc.children(island.element);
                    let actions_len = self.slot_actions.borrow().len();
                    let res = catch_unwind(AssertUnwindSafe(|| {
                        let needs_render = poll_vdom_work(&mut island.vdom);
                        if needs_render {
                            island
                                .vdom
                                .render_immediate(&mut island.mutations.writer(&self.doc));
                        }
                        needs_render
                    }));
                    let (needs_render, failed) = match res {
                        Err(payload) => (false, Some(payload_to_string(payload))),
                        Ok(needs_render) => (needs_render, take_root_error(&island.vdom)),
                    };
                    if let Some(msg) = failed {
                        self.slot_actions.borrow_mut().truncate(actions_len);
                        // Restore pre-panic children in case Dioxus's root error
                        // boundary emitted mutations tearing down the island subtree.
                        self.doc.clear_children(island.element);
                        for child in pre_children {
                            self.doc.append_child(island.element, child);
                        }
                        frosh_core::restore_signals();
                        self.errors.borrow_mut().push(format!(
                            "frosh: island `{}` panicked during render: {msg}",
                            island.name
                        ));
                        broken.push(id);
                        continue;
                    }
                    if needs_render || island.mutations.take_wrote() {
                        progress = true;
                    }
                    let pending = island.mutations.take_pending_mounts();
                    if !pending.is_empty() {
                        progress = true;
                        let runtime = island.vdom.runtime();
                        for (node_id, element_id) in pending {
                            let mounted_data =
                                PlatformEventData::new(Box::new(HeadlessMountedData {
                                    doc: self.doc.clone(),
                                    node_id,
                                }));
                            let event = Event::new(Rc::new(mounted_data), false);
                            let res = catch_unwind(AssertUnwindSafe(|| {
                                runtime.handle_event("mounted", event.into_any(), element_id);
                            }));
                            if let Err(payload) = res {
                                frosh_core::restore_signals();
                                let msg = payload_to_string(payload);
                                self.errors.borrow_mut().push(format!(
                                    "frosh: island `{}` panicked in onmounted: {msg}",
                                    island.name
                                ));
                                broken.push(id);
                                break;
                            }
                        }
                    }
                }
            });

            for id in broken {
                self.recover_island(id);
                progress = true;
            }

            HeadTracker::sync_all(&self.head_tracker);

            let actions: Vec<SlotAction> = self.slot_actions.borrow_mut().drain(..).collect();
            if !actions.is_empty() {
                progress = true;
                for action in actions {
                    match action {
                        SlotAction::Unmount { target } => self.unmount_in(target, false),
                        SlotAction::Clear { target } => {
                            self.unmount_in(target, false);
                            self.doc.clear_children(target);
                        }
                        SlotAction::UnmountUnkept { nodes, kept } => {
                            let doc = self.doc.clone();
                            for node in nodes {
                                unmount_unkept(&doc, self, node, &kept);
                            }
                        }
                        SlotAction::Mount { target, source_id } => {
                            update_active_links_in(&self.doc, target, &self.current_path);
                            let source = self.sources.borrow().get(&source_id).cloned();
                            if let Some(source) = source {
                                self.mount_islands_in(target, &source);
                            }
                        }
                    }
                }
            }

            if progress {
                idle_passes = 0;
            } else {
                idle_passes += 1;
                if idle_passes >= 2 {
                    break;
                }
            }
        }

        // Release any former open slots that a restarted island left closed.
        let mut unused_slots = Vec::new();
        for island in self.mounted.values() {
            if let Some(former) = island.slot_host.take_former() {
                unused_slots.extend(former.take_unused_nodes());
            }
        }
        if !unused_slots.is_empty() {
            let doc = self.doc.clone();
            for node in unused_slots {
                unmount_unkept(&doc, self, node, &[]);
            }
        }
    }

    fn register_source(
        &mut self,
        state: ClientState,
        slots: HashMap<usize, NodeId>,
    ) -> Rc<ResponseSource> {
        let id = self.next_source_id;
        self.next_source_id += 1;
        let source = Rc::new(ResponseSource::new(id, state, slots));
        self.sources.borrow_mut().insert(id, Rc::clone(&source));
        source
    }

    fn mount_islands_in(&mut self, root: NodeId, source: &Rc<ResponseSource>) -> usize {
        let mut candidates = Vec::new();
        if self
            .doc
            .matches(root, "[data-frosh-island][data-frosh-id]")
            .unwrap_or(false)
        {
            candidates.push(root);
        }
        if let Ok(found) = self
            .doc
            .query_all_from(root, "[data-frosh-island][data-frosh-id]")
        {
            candidates.extend(found);
        }

        let to_process: Vec<(NodeId, String, Json, bool)> = {
            let state = source.state.borrow();
            let by_id: HashMap<usize, &ClientIsland> =
                state.islands.iter().map(|i| (i.id, i)).collect();
            let mut items = Vec::new();
            for el in candidates {
                if !self.doc.is_own(el) {
                    continue;
                }
                let mark = self.doc.attr(el, "data-frosh-hydrated");
                let is_kept = mark.as_deref() == Some("kept");
                if is_kept {
                    self.doc.set_attr(el, "data-frosh-hydrated", "1");
                } else if mark.is_some() {
                    continue;
                }

                let Some(name) = self.doc.attr(el, "data-frosh-island") else {
                    continue;
                };
                let Some(id) = self
                    .doc
                    .attr(el, "data-frosh-id")
                    .and_then(|s| s.parse::<usize>().ok())
                else {
                    continue;
                };
                let Some(instance) = by_id.get(&id).filter(|inst| inst.name == name) else {
                    continue;
                };
                items.push((el, name, from_wire(instance.props.as_ref()), is_kept));
            }
            items
        };

        let mut count = 0usize;
        for (el, name, props, is_kept) in to_process {
            if is_kept {
                self.update_kept_island(el, &name, props, source);
                continue;
            }
            if self.mount_one(&name, el, props, source, 0, None) {
                count += 1;
            }
        }
        count
    }

    fn update_kept_island(
        &mut self,
        el: NodeId,
        name: &str,
        props: Json,
        source: &Rc<ResponseSource>,
    ) {
        let Some(&mount_id) = self.node_to_mount.get(&el) else {
            return;
        };
        let Some(island) = self.mounted.get_mut(&mount_id) else {
            return;
        };
        island.props = props.clone();
        island.source_id = source.id;
        let res = self.signals.enter(|| {
            island.slot_host.update_source(source);
            read_slots_of_source(source.id, || (island.updater)(&props))
        });
        if let Err(err) = res {
            self.errors
                .borrow_mut()
                .push(format!("frosh: island `{name}` keeps its old props: {err}"));
        }
    }

    fn mount_one(
        &mut self,
        name: &str,
        element: NodeId,
        props: Json,
        source: &Rc<ResponseSource>,
        restarts: usize,
        former: Option<Rc<FormerSlots>>,
    ) -> bool {
        let Some(factory) = self.registry.factory(name) else {
            self.errors.borrow_mut().push(format!(
                "frosh: island `{name}` is not registered in TestIslandRegistry"
            ));
            if let Some(former) = former {
                former.put_back(&self.doc, element);
            }
            self.doc.set_attr(element, "data-frosh-hydrated", "failed");
            return false;
        };

        let mount_id = self.next_mount_id;
        self.next_mount_id += 1;

        let backup_html = former.is_none().then(|| self.doc.inner_html(element));
        let backup_tag = self
            .doc
            .tag_name(element)
            .unwrap_or_else(|| "div".to_owned());

        let result = self.signals.enter(|| {
            read_slots_of_source(source.id, || {
                catch_unwind(AssertUnwindSafe(|| factory(&props)))
            })
        });

        let (mut vdom, updater) = match result {
            Ok(Ok(pair)) => pair,
            Ok(Err(err)) => {
                self.errors.borrow_mut().push(format!(
                    "frosh: island `{name}` failed to decode props: {err}"
                ));
                if let Some(former) = former {
                    former.put_back(&self.doc, element);
                }
                self.doc.set_attr(element, "data-frosh-hydrated", "failed");
                return false;
            }
            Err(payload) => {
                self.signals.enter(frosh_core::restore_signals);
                let msg = payload_to_string(payload);
                self.errors.borrow_mut().push(format!(
                    "frosh: island `{name}` panicked while mounting: {msg}"
                ));
                if let Some(former) = former {
                    former.put_back(&self.doc, element);
                }
                self.doc.set_attr(element, "data-frosh-hydrated", "failed");
                return false;
            }
        };

        let head_host = Rc::new(HeadlessHeadHost::new(
            self.doc.clone(),
            Rc::clone(&self.head_tracker),
        ));
        let slot_host = self.signals.enter(|| {
            Rc::new(HeadlessSlotHost::new(
                self.doc.clone(),
                source,
                Rc::clone(&self.sources),
                Rc::clone(&self.slot_actions),
                former.clone(),
            ))
        });
        let event_host = Rc::new(IslandEventHost::new(
            mount_id,
            name.to_owned(),
            Rc::clone(&self.event_bus),
        ));

        let head_dyn: Rc<dyn HeadHost> = Rc::clone(&head_host) as Rc<dyn HeadHost>;
        let slot_dyn: Rc<dyn SlotHost> = Rc::clone(&slot_host) as Rc<dyn SlotHost>;
        let event_dyn: Rc<dyn EventHost> = Rc::clone(&event_host) as Rc<dyn EventHost>;
        vdom.insert_any_root_context(Box::new(head_dyn));
        vdom.insert_any_root_context(Box::new(slot_dyn));
        vdom.insert_any_root_context(Box::new(event_dyn));

        let lifecycle = IslandLifecycle::start(&mut vdom);
        let mut mutations = IslandMutationState::new(mount_id, element);

        self.doc.clear_children(element);
        let rebuild = self.signals.enter(|| {
            catch_unwind(AssertUnwindSafe(|| {
                vdom.rebuild(&mut mutations.writer(&self.doc));
            }))
        });

        let failed = match rebuild {
            Err(payload) => {
                self.signals.enter(frosh_core::restore_signals);
                Some(payload_to_string(payload))
            }
            Ok(()) => take_root_error(&vdom),
        };

        if let Some(msg) = failed {
            self.errors.borrow_mut().push(format!(
                "frosh: island `{name}` panicked during initial render: {msg}"
            ));
            self.signals.enter(|| {
                lifecycle.teardown();
            });
            head_host.release_all();
            self.event_bus.remove_for_island(mount_id);
            if let Some(former) = former {
                former.put_back(&self.doc, element);
            } else if let Some(backup_html) = backup_html {
                self.doc.clear_children(element);
                for node in self.doc.parse_fragment(&backup_tag, &backup_html) {
                    self.doc.mark_own_tree(node);
                    self.doc.append_child(element, node);
                }
            }
            self.doc.set_attr(element, "data-frosh-hydrated", "failed");
            return false;
        }

        self.doc.set_attr(element, "data-frosh-hydrated", "1");
        self.node_to_mount.insert(element, mount_id);
        self.mounted.insert(
            mount_id,
            MountedIsland {
                mount_id,
                name: name.to_owned(),
                element,
                source_id: source.id,
                props,
                vdom,
                mutations,
                lifecycle,
                head_host,
                slot_host,
                updater,
                restarts,
                abandoned: false,
            },
        );
        true
    }

    fn recover_island(&mut self, mount_id: u64) {
        let Some(island) = self.mounted.remove(&mount_id) else {
            return;
        };
        self.node_to_mount.remove(&island.element);
        let element = island.element;
        let restarts = island.restarts;
        let name = island.name.clone();
        let props = island.props.clone();
        let source_id = island.source_id;
        let existing_former = island.slot_host.take_former();
        let former = if restarts < MAX_RESTARTS && self.doc.is_connected(element) {
            Some(
                existing_former
                    .unwrap_or_else(|| Rc::new(FormerSlots::take_from(&self.doc, element))),
            )
        } else {
            existing_former
        };
        let actions_len = self.slot_actions.borrow().len();
        self.signals.enter(|| {
            island.lifecycle.teardown();
            island.head_host.release_all();
            self.event_bus.remove_for_island(island.mount_id);
            drop(island);
        });
        self.slot_actions.borrow_mut().truncate(actions_len);

        if restarts >= MAX_RESTARTS || !self.doc.is_connected(element) {
            if let Some(former) = former {
                former.put_back(&self.doc, element);
            }
            self.doc.set_attr(element, "data-frosh-hydrated", "failed");
            return;
        }
        let former = former.unwrap_or_else(|| Rc::new(FormerSlots::take_from(&self.doc, element)));
        let source = self.sources.borrow().get(&source_id).cloned();
        if let Some(source) = source {
            self.mount_one(&name, element, props, &source, restarts + 1, Some(former));
        } else {
            former.put_back(&self.doc, element);
            self.doc.set_attr(element, "data-frosh-hydrated", "failed");
        }
    }

    fn unmount_island(&mut self, mount_id: u64) {
        let Some(island) = self.mounted.remove(&mount_id) else {
            return;
        };
        self.node_to_mount.remove(&island.element);
        island.lifecycle.teardown();
        island.head_host.release_all();
        self.event_bus.remove_for_island(island.mount_id);
    }
}

impl Drop for IslandRuntime {
    fn drop(&mut self) {
        let ids: Vec<u64> = self.mounted.keys().copied().collect();
        let signals = self.signals.clone();
        signals.enter(|| {
            for id in ids {
                self.unmount_island(id);
            }
        });
    }
}

pub(crate) fn read_document_state(doc: &TestDocument) -> Result<ClientState, String> {
    let Some(script) = doc
        .query_all("script[id=\"__FROSH_STATE__\"]")?
        .into_iter()
        .rfind(|&node| doc.is_own(node))
    else {
        return Ok(ClientState::default());
    };
    let text = doc.text_content(script);
    if text.trim().is_empty() {
        return Ok(ClientState::default());
    }
    parse_client_state(&text)
}

pub(crate) fn parse_client_state(json_text: &str) -> Result<ClientState, String> {
    let value: serde_json::Value =
        serde_json::from_str(json_text).map_err(|e| format!("invalid __FROSH_STATE__: {e}"))?;
    let json = Json::of(&value).map_err(|e| format!("invalid __FROSH_STATE__ node: {e}"))?;
    Ok(ClientState::read(json.as_ref()))
}

fn poll_vdom_work(vdom: &mut VirtualDom) -> bool {
    let mut cx = Context::from_waker(Waker::noop());
    matches!(pin!(vdom.wait_for_work()).poll(&mut cx), Poll::Ready(()))
}

fn take_root_error(vdom: &VirtualDom) -> Option<String> {
    vdom.in_scope(ScopeId::ROOT_ERROR_BOUNDARY, || {
        try_consume_context::<ErrorContext>()
            .and_then(|ctx| ctx.error())
            .map(|err| err.to_string())
    })
}
