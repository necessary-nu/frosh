#[cfg(target_arch = "wasm32")]
use std::any::Any;
#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};

use dioxus::prelude::*;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[cfg(not(target_arch = "wasm32"))]
use crate::island::{CollectedRender, collect_islands, register_slot, render_element};
use crate::json::{Json, Node};
use crate::signal_ref::{SLOT_KEY, read_ref, serialize_ref};

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
enum ServerSlot {
    /// Rendered content. It has no id of its own, because the same slot can be
    /// used in several renders: a page, another slot, or a streamed boundary.
    Content {
        key: u64,
        content: Box<CollectedRender>,
    },
    /// A slot read back from its wire form, tagged with the response it came from.
    Reference { id: usize, source_id: u64 },
}

// [spec:frosh:def:islands.slot-type]
#[derive(Clone, Debug)]
pub struct Slot {
    #[cfg(not(target_arch = "wasm32"))]
    inner: Arc<ServerSlot>,
    #[cfg(target_arch = "wasm32")]
    id: usize,
    /// The response the id belongs to, since each counts its slots from zero.
    #[cfg(target_arch = "wasm32")]
    source: Option<Rc<dyn Any>>,
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static SOURCE_ID_BEING_READ: Cell<u64> = const { Cell::new(0) };
}

/// Ties the slots that `read` makes from the wire to the response `source_id`
/// they came in, for native headless tests.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_slots_of_source<R>(source_id: u64, read: impl FnOnce() -> R) -> R {
    struct Restore(u64);
    impl Drop for Restore {
        fn drop(&mut self) {
            SOURCE_ID_BEING_READ.set(self.0);
        }
    }
    let _outer = Restore(SOURCE_ID_BEING_READ.replace(source_id));
    read()
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static SOURCE_BEING_READ: RefCell<Option<Rc<dyn Any>>> = const { RefCell::new(None) };
}

/// Ties the slots that `read` makes from the wire to the response they came in.
#[cfg(target_arch = "wasm32")]
pub fn read_slots_of<R>(source: Rc<dyn Any>, read: impl FnOnce() -> R) -> R {
    let outer = SOURCE_BEING_READ.replace(Some(source));
    let result = read();
    SOURCE_BEING_READ.replace(outer);
    result
}

/// An empty slot, which is what a slot prop left out by the page becomes. It
/// must not share an id with a slot that has content.
impl Default for Slot {
    fn default() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self::from_content(CollectedRender::default())
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self::placeholder(usize::MAX)
        }
    }
}

impl PartialEq for Slot {
    fn eq(&self, other: &Self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            match (&*self.inner, &*other.inner) {
                (ServerSlot::Content { key, .. }, ServerSlot::Content { key: other, .. }) => {
                    key == other
                }
                (
                    ServerSlot::Reference { id, source_id },
                    ServerSlot::Reference {
                        id: other,
                        source_id: other_source,
                    },
                ) => id == other && source_id == other_source,
                _ => false,
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let is_same_source = match (&self.source, &other.source) {
                (Some(source), Some(other)) => Rc::ptr_eq(source, other),
                (None, None) => true,
                _ => false,
            };
            self.id == other.id && is_same_source
        }
    }
}

impl Eq for Slot {}

impl Slot {
    pub fn id(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.register().unwrap_or(0)
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.id
        }
    }

    /// The slot's id in the render that is running, which has it from now on.
    #[cfg(not(target_arch = "wasm32"))]
    fn register(&self) -> Option<usize> {
        match &*self.inner {
            ServerSlot::Content { key, content } => register_slot(*key, content),
            ServerSlot::Reference { id, .. } => Some(*id),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn from_content(content: CollectedRender) -> Self {
        static NEXT_KEY: AtomicU64 = AtomicU64::new(0);
        Self {
            inner: Arc::new(ServerSlot::Content {
                key: NEXT_KEY.fetch_add(1, Ordering::Relaxed),
                content: Box::new(content),
            }),
        }
    }

    // [spec:frosh:req:islands.slot-reviver+2]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_element(element: Element) -> Self {
        Self::from_content(collect_islands(|| render_element(element)))
    }

    pub fn placeholder(id: usize) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self {
                inner: Arc::new(ServerSlot::Reference {
                    id,
                    source_id: SOURCE_ID_BEING_READ.get(),
                }),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let source = SOURCE_BEING_READ.with_borrow(Option::clone);
            Self { id, source }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn source_id(&self) -> Option<u64> {
        match &*self.inner {
            ServerSlot::Reference { source_id, .. } => Some(*source_id),
            ServerSlot::Content { .. } => None,
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn source(&self) -> Option<Rc<dyn Any>> {
        self.source.clone()
    }
}

impl Serialize for Slot {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_ref(serializer, SLOT_KEY, &self.id(), None)
    }
}

impl<'de> Deserialize<'de> for Slot {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let json = Json::deserialize(deserializer)?;
        match read_ref(json.as_ref(), SLOT_KEY).map(|(id, _)| id.node()) {
            Some(Node::Unsigned(id)) => Ok(Self::placeholder(id as usize)),
            _ => Err(serde::de::Error::custom(
                "expected a slot that `Slot` made, and got other data",
            )),
        }
    }
}

/// Fills the slots of one hydrated island. `frosh-client` (and `frosh-test`)
/// puts it in the island's root context.
pub trait SlotHost {
    fn fill(&self, slot: &Slot, target: &MountedData);
    /// Shows `slot` where another one is open.
    fn replace(&self, slot: &Slot, target: &MountedData);
    fn clear(&self, target: &MountedData);
}

struct SlotMount {
    host: Option<Rc<dyn SlotHost>>,
    target: RefCell<Option<Rc<MountedData>>>,
    shown: RefCell<Option<Slot>>,
}

impl SlotMount {
    fn show(&self, slot: &Slot) {
        let target = self.target.borrow();
        let (Some(host), Some(target)) = (&self.host, &*target) else {
            return;
        };
        match self.shown.replace(Some(slot.clone())) {
            None => host.fill(slot, target),
            Some(before) if before != *slot => host.replace(slot, target),
            Some(_) => {}
        }
    }

    fn close(&self) {
        if let (Some(host), Some(target)) = (&self.host, self.target.take()) {
            host.clear(&target);
        }
    }
}

fn render_client_slot_view(slot: Slot) -> Element {
    let slot_id = slot.id();
    let mount = use_hook(|| {
        Rc::new(SlotMount {
            host: try_consume_context(),
            target: RefCell::new(None),
            shown: RefCell::new(None),
        })
    });
    let changed = Rc::clone(&mount);
    let latest = slot.clone();
    use_effect(use_reactive!(|(latest,)| changed.show(&latest)));
    let dropped = Rc::clone(&mount);
    use_drop(move || dropped.close());
    rsx! {
        div {
            "data-frosh-slot-target": "{slot_id}",
            style: "display:contents",
            onmounted: move |event| {
                mount.target.replace(Some(event.data()));
                mount.show(&slot);
            },
        }
    }
}

// [spec:frosh:req:islands.slot-reviver+2]
#[component]
pub fn SlotView(slot: Slot) -> Element {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if crate::signal_hub::has_live_signals()
            && try_consume_context::<Rc<dyn SlotHost>>().is_some()
        {
            return render_client_slot_view(slot);
        }
        if let Some(id) = slot.register() {
            if let Some(error) = crate::island::slot_error(id) {
                return Err(error.into());
            }
            return rsx! { crate::markers::Marker { name: "slot:{id}" } };
        }
        // Outside of a page, as in an app's own tests.
        let html = match &*slot.inner {
            ServerSlot::Content { content, .. } => content.html.as_str(),
            ServerSlot::Reference { .. } => "",
        };
        rsx! {
            div {
                "data-frosh-slot-target": "0",
                style: "display:contents",
                dangerous_inner_html: "{html}",
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    {
        render_client_slot_view(slot)
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use std::collections::HashSet;

    use dioxus::prelude::*;
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};

    use super::{Slot, SlotView, SlotViewProps};
    use crate::island::{
        IslandInstance, SlotTemplate, append_slot_templates, collect_islands,
        render_island_boundary,
    };
    use crate::json::Json;
    use crate::signal::IslandSignal;
    use crate::signal_ref::{from_wire, remove_marks};

    #[derive(Clone, PartialEq)]
    struct ShellProps {
        body: Slot,
        footer: Slot,
    }

    fn shell(props: ShellProps) -> Element {
        rsx! {
            SlotView { slot: props.body }
            footer { SlotView { slot: props.footer } }
        }
    }

    #[component]
    fn ShellIsland(body: Slot) -> Element {
        let footer = Slot::default();
        let wire = json!({ "body": body, "footer": footer });
        render_island_boundary(
            "Shell",
            None,
            None,
            wire,
            ShellProps { body, footer },
            shell,
        )
    }

    #[component]
    fn TitledIsland() -> Element {
        let content = || rsx! { crate::Head { title { "Slotted" } } };
        render_island_boundary("Titled", None, None, json!({}), (), content)
    }

    // [spec:frosh:def:islands.slot-type/test]
    #[test]
    fn slot_serializes_wire_ref_and_emits_template_snapshot() -> Result<(), String> {
        struct Report {
            wire: Value,
            decoded_as_sent: bool,
            html: String,
        }

        fn produce() -> Report {
            let mut wire = Value::Null;
            let collected = collect_islands(|| {
                let slot = Slot::from_element(rsx! { p { "server-only" } });
                wire = json!(slot);
                let mut view = VirtualDom::new_with_props(SlotView, SlotViewProps { slot });
                view.rebuild_in_place();
                dioxus_ssr::render(&view)
            });
            let decoded: Slot = serde_json::from_value(wire.clone()).unwrap();
            remove_marks(&mut wire);
            Report {
                wire,
                decoded_as_sent: decoded.eq(&Slot::placeholder(0)),
                html: append_slot_templates(collected.html, &collected.slots),
            }
        }

        fn assert_report(
            Report {
                wire,
                decoded_as_sent,
                html,
            }: Report,
        ) -> Result<(), String> {
            if wire != json!({ "$frosh_slot": 0 }) || !decoded_as_sent {
                return Err(format!("wire reference {wire} decodes to another slot"));
            }
            let expected = concat!(
                "<div style=\"display:contents\" data-frosh-slot-target=\"0\">",
                "<p>server-only</p></div>",
                "<template data-frosh-slot=\"0\"><p>server-only</p></template>",
            );
            if html != expected {
                return Err(format!("unexpected slot HTML: {html}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.unnamed-signals/test]
    #[test]
    fn unnamed_signals_never_share_an_id() -> Result<(), String> {
        struct Report {
            pages: Vec<Vec<(String, serde_json::Value)>>,
            outside_a_render: String,
        }

        #[component]
        fn Number(value: i32) -> Element {
            let number = IslandSignal::new(value);
            let props = serde_json::json!({ "number": number });
            render_island_boundary("Number", None, None, props, value, |value: i32| {
                rsx! { "{value}" }
            })
        }

        #[component]
        fn SlottedNumber(value: i32) -> Element {
            let slot = Slot::from_element(rsx! { Number { value } });
            rsx! { SlotView { slot } }
        }

        fn render_page() -> Vec<(String, serde_json::Value)> {
            let page = collect_islands(|| {
                dioxus_ssr::render_element(rsx! {
                    Number { value: 1 }
                    SlottedNumber { value: 2 }
                })
            });
            page.state.signals.into_iter().collect()
        }

        fn produce() -> Report {
            Report {
                pages: vec![render_page(), render_page()],
                outside_a_render: IslandSignal::new(3).id().to_owned(),
            }
        }

        fn assert_report(
            Report {
                pages,
                outside_a_render,
            }: Report,
        ) -> Result<(), String> {
            for signals in &pages {
                let mut values: Vec<_> = signals.iter().map(|(_, v)| v.as_i64()).collect();
                values.sort();
                if values != [Some(1), Some(2)] {
                    return Err(format!("the slot lost its own signal: {signals:?}"));
                }
            }
            let ids = pages.iter().flatten().map(|(id, _)| id);
            let ids: HashSet<_> = ids.chain([&outside_a_render]).collect();
            if ids.len() != 5 {
                return Err(format!("two signals share an id: {ids:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.slot-reviver+2/test]
    #[test]
    fn nested_slots_keep_ids_unique_to_the_page() -> Result<(), String> {
        struct Report {
            shells: Vec<(usize, String)>,
            charts: Vec<usize>,
            slots: Vec<SlotTemplate>,
        }

        fn nested_shell(name: &str) -> Element {
            let inner = Slot::from_element(rsx! { p { "inner {name}" } });
            let body = Slot::from_element(rsx! {
                ShellIsland { body: inner }
                crate::JsIsland { module: "Chart", props: json!({}) }
            });
            rsx! { ShellIsland { body } }
        }

        fn produce() -> Report {
            let page = collect_islands(|| {
                dioxus_ssr::render_element(rsx! {
                    {nested_shell("one")}
                    {nested_shell("two")}
                })
            });
            let text_of = |slot: &Value| {
                let id = slot["$frosh_slot"].as_u64().unwrap() as usize;
                let slot = page.slots.iter().find(|slot| slot.id == id).unwrap();
                slot.html.clone()
            };
            let mut shells: Vec<_> = page
                .state
                .islands
                .iter()
                .map(|island| {
                    let boundary = format!("data-frosh-id=\"{}\"", island.id);
                    let body = text_of(&island.props["body"]);
                    let footer = text_of(&island.props["footer"]);
                    let count = page.html.matches(&boundary).count();
                    (count, format!("{body}|{footer}"))
                })
                .collect();
            shells.sort();
            let charts = page.state.js_islands.iter().map(|chart| {
                let boundary = format!("data-frosh-js-id=\"{}\"", chart.id);
                page.html.matches(&boundary).count()
            });
            Report {
                shells,
                charts: charts.collect(),
                slots: page.slots,
            }
        }

        fn assert_report(
            Report {
                shells,
                charts,
                slots,
            }: Report,
        ) -> Result<(), String> {
            let mut ids: Vec<_> = slots.iter().map(|slot| slot.id).collect();
            ids.sort();
            if ids != (0..8).collect::<Vec<_>>() {
                return Err(format!("slot ids repeat or skip: {ids:?}"));
            }
            if shells.iter().any(|(boundaries, _)| *boundaries != 1) || charts != [1, 1] {
                return Err(format!("island ids repeat: {shells:?} {charts:?}"));
            }
            for name in ["one", "two"] {
                let inner = format!("<p>inner {name}</p>");
                let owners = shells
                    .iter()
                    .filter(|(_, slots)| *slots == format!("{inner}|"));
                if owners.count() != 1 {
                    return Err(format!("no shell owns {inner} alone: {shells:?}"));
                }
                let outer = slots.iter().find(|slot| {
                    slot.html.contains(&inner) && slot.html.contains("data-frosh-island=\"Shell\"")
                });
                let Some(outer) = outer else {
                    return Err(format!("no outer slot holds {inner}: {slots:?}"));
                };
                if outer.html.contains("<template") {
                    return Err(format!("a slot holds another's template: {}", outer.html));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn head_elements_of_a_slot_apply_once() -> Result<(), String> {
        struct Report {
            page: String,
            slots: Vec<SlotTemplate>,
        }

        fn produce() -> Report {
            let collected = collect_islands(|| {
                let inner = Slot::from_element(rsx! {
                    crate::Head { script { src: "/inner.js" } }
                    TitledIsland {}
                    b { "inner" }
                });
                let body = Slot::from_element(rsx! {
                    crate::Head { script { src: "/outer.js" } }
                    ShellIsland { body: inner }
                });
                dioxus_ssr::render_element(rsx! { ShellIsland { body } })
            });
            let page = append_slot_templates(collected.html, &collected.slots);
            Report {
                slots: collected.slots,
                page: crate::inject_head_into_document(
                    format!("<head></head>{page}"),
                    collected.head,
                ),
            }
        }

        fn assert_report(Report { page, slots }: Report) -> Result<(), String> {
            if slots.iter().any(|slot| slot.html.contains("<script")) {
                return Err(format!("only the content belongs in a slot: {slots:?}"));
            }
            let head = concat!(
                "<head><script src=\"/outer.js\"></script><script src=\"/inner.js\"></script>",
                "<!--frosh-island-head--><title>Slotted</title></head>",
            );
            if !page.starts_with(head) || page.matches("<script").count() != 2 {
                return Err(format!("a slot's head elements are misplaced: {page}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn one_slot_brings_its_islands_to_every_render() -> Result<(), String> {
        struct Report {
            renders: Vec<(usize, usize, usize)>,
        }

        fn produce() -> Report {
            let slot = Slot::from_element(rsx! { ShellIsland { body: Slot::default() } });
            let render = || {
                let page = collect_islands(|| {
                    dioxus_ssr::render_element(rsx! {
                        ShellIsland { body: slot.clone() }
                        SlotView { slot: slot.clone() }
                    })
                });
                let same = format!(
                    "data-frosh-slot-target=\"{}\"",
                    slot_of(&page.state.islands)
                );
                (
                    page.state.islands.len(),
                    page.slots.len(),
                    page.html.matches(&same).count(),
                )
            };
            Report {
                renders: vec![render(), render()],
            }
        }

        fn slot_of(islands: &[IslandInstance]) -> u64 {
            let outer = islands.last().map(|island| &island.props["body"]);
            outer.and_then(|body| body["$frosh_slot"].as_u64()).unwrap()
        }

        fn assert_report(Report { renders }: Report) -> Result<(), String> {
            if renders != [(2, 4, 2), (2, 4, 2)] {
                return Err(format!("(islands, slots, uses) per render: {renders:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.signal-references+1/test]
    #[test]
    fn data_that_looks_like_a_slot_stays_data() -> Result<(), String> {
        struct Report {
            before: Value,
            after: Vec<Value>,
            slots: Value,
            forged: Result<Slot, String>,
        }

        fn produce() -> Report {
            let data = json!({ "$frosh_slot": 0, "deep": [{ "$$frosh_slot": 1 }] });
            let island = |slot: Slot, data: &Value| {
                let body = slot.serialize(serde_json::value::Serializer).unwrap();
                let wire = json!({ "body": body, "data": data });
                render_island_boundary("Shell", None, None, wire, (), |_: ()| rsx! {})
            };
            let page = collect_islands(|| {
                let first = Slot::from_element(rsx! { p { "first" } });
                let inner = collect_islands(|| {
                    let deep = Slot::from_element(rsx! { p { "deep" } });
                    dioxus_ssr::render_element(island(deep, &data))
                });
                let second = Slot::from_content(inner);
                let first = island(first, &data);
                let second = island(second, &data);
                dioxus_ssr::render_element(rsx! { {first} {second} })
            });
            let props = page.state.islands.into_iter().map(|island| island.props);
            let props: Vec<Value> = props.collect();
            let slots = props
                .iter()
                .map(|props| props["body"]["$frosh_slot"].clone());
            Report {
                slots: slots.collect(),
                after: props
                    .into_iter()
                    .map(|props| {
                        let props = Json::of(&props["data"]).unwrap();
                        from_wire(props.as_ref()).read().unwrap()
                    })
                    .collect(),
                forged: Slot::deserialize(data.clone()).map_err(|err| err.to_string()),
                before: data,
            }
        }

        fn assert_report(
            Report {
                before,
                after,
                slots,
                forged,
            }: Report,
        ) -> Result<(), String> {
            if after.len() != 3 || after.iter().any(|data| *data != before) {
                return Err(format!("the data changed on its way: {after:?}"));
            }
            if slots != json!([0, 1, 2]) {
                return Err(format!("the islands lost their slots: {slots}"));
            }
            if let Ok(slot) = forged {
                return Err(format!("plain JSON became a slot: {slot:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}

#[cfg(test)]
#[cfg(target_arch = "wasm32")]
mod wasm_tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use dioxus::prelude::MountedData;
    use wasm_bindgen_test::wasm_bindgen_test as test;

    use super::{Slot, SlotHost, SlotMount, read_slots_of};

    #[test]
    fn slot_mount_waits_for_its_element() -> Result<(), String> {
        struct Report {
            shown: Option<usize>,
        }

        fn produce() -> Report {
            let mount = SlotMount {
                host: None,
                target: RefCell::new(None),
                shown: RefCell::new(None),
            };
            mount.show(&Slot::placeholder(1));
            mount.close();
            Report {
                shown: mount.shown.take().map(|slot| slot.id()),
            }
        }

        fn assert_report(Report { shown }: Report) -> Result<(), String> {
            match shown {
                None => Ok(()),
                Some(id) => Err(format!("slot {id} counts as shown without an element")),
            }
        }

        assert_report(produce())
    }

    // [spec:frosh:req:partials.kept-island-props/test]
    #[test]
    fn open_slots_change_with_their_response() -> Result<(), String> {
        #[derive(Default)]
        struct Report {
            calls: Vec<String>,
        }

        #[derive(Default)]
        struct Host(RefCell<Report>);

        impl SlotHost for Host {
            fn fill(&self, slot: &Slot, _: &MountedData) {
                self.0
                    .borrow_mut()
                    .calls
                    .push(format!("fill {}", slot.id()));
            }

            fn replace(&self, slot: &Slot, _: &MountedData) {
                let call = format!("replace {}", slot.id());
                self.0.borrow_mut().calls.push(call);
            }

            fn clear(&self, _: &MountedData) {
                self.0.borrow_mut().calls.push("clear".to_owned());
            }
        }

        fn produce() -> Report {
            let host = Rc::new(Host::default());
            let mount = SlotMount {
                host: Some(Rc::clone(&host) as Rc<dyn SlotHost>),
                target: RefCell::new(Some(Rc::new(MountedData::new(())))),
                shown: RefCell::new(None),
            };
            let [first, second] = ["first", "second"]
                .map(|response| read_slots_of(Rc::new(response), || Slot::placeholder(1)));
            for slot in [&first, &first.clone(), &second] {
                mount.show(slot);
            }
            mount.close();
            host.0.take()
        }

        fn assert_report(Report { calls }: Report) -> Result<(), String> {
            if calls != ["fill 1", "replace 1", "clear"] {
                return Err(format!("the slot went through {calls:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
