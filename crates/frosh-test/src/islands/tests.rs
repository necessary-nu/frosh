use std::collections::HashMap;

use dioxus::html::PlatformEventData;
use dioxus::prelude::*;
use frosh_core::island::{
    append_slot_templates, collect_islands, inject_state_script, render_element,
    render_island_boundary,
};
use frosh_core::json::{Json, JsonError};
use frosh_core::serde::de::DeserializeOwned;
use frosh_core::{
    Head, IslandSignal, Slot, SlotView, inject_head_into_document, use_document_event,
    use_window_event,
};
use keyboard_types::{Code, Key, Modifiers, NamedKey};
use serde_json::json;

use super::{IslandRuntime, TestIslandRegistry};
use crate::dom::TestDocument;
use crate::dom::events::{HeadlessKeyboardData, HeadlessMouseData};
use crate::scheduler::TestScheduler;

fn field<T: DeserializeOwned>(props: &Json, name: &str) -> Result<T, JsonError> {
    let mut map: HashMap<String, Json> = props.read()?;
    map.remove(name).unwrap_or_default().read()
}

fn ssr_page(body: Element) -> String {
    let collected = collect_islands(|| render_element(body));
    let html = format!(
        "<!DOCTYPE html><html><head><title>Base</title></head><body>{}</body></html>",
        collected.html
    );
    let html = inject_head_into_document(html, collected.head);
    let html = append_slot_templates(html, &collected.slots);
    inject_state_script(html, &collected.state)
}

#[derive(Clone, PartialEq)]
struct SharedCounterProps {
    label: String,
    count: IslandSignal<i32>,
}

fn shared_counter(props: SharedCounterProps) -> Element {
    let count = props.count.bind_signal();
    let shared = props.count;
    let label = props.label;
    rsx! {
        div { class: "counter-{label}",
            span { class: "value", "{count}" }
            button {
                class: "inc",
                onclick: move |_| shared.set(shared.get() + 1),
                "+"
            }
        }
    }
}

#[component]
fn SharedCounterSsr(label: String, count: IslandSignal<i32>) -> Element {
    let wire = json!({ "label": &label, "count": &count });
    render_island_boundary(
        "SharedCounter",
        None,
        None,
        wire,
        SharedCounterProps { label, count },
        shared_counter,
    )
}

#[derive(Clone, PartialEq)]
struct DrawerProps {
    body: Slot,
}

fn drawer_island(props: DrawerProps) -> Element {
    let mut open = use_signal(|| false);
    rsx! {
        div { class: "drawer",
            button {
                class: "toggle",
                onclick: move |_| open.toggle(),
                if open() { "Close" } else { "Open" }
            }
            if open() {
                div { class: "drawer-body", SlotView { slot: props.body.clone() } }
            }
        }
    }
}

#[component]
fn DrawerSsr(body: Slot) -> Element {
    let wire = json!({ "body": &body });
    render_island_boundary(
        "Drawer",
        None,
        None,
        wire,
        DrawerProps { body },
        drawer_island,
    )
}

fn head_island(_props: ()) -> Element {
    let mut custom = use_signal(|| false);
    rsx! {
        div { class: "head-ctl",
            button {
                class: "toggle-head",
                onclick: move |_| custom.toggle(),
                "Toggle"
            }
            if custom() {
                Head {
                    title { "Island Title" }
                    meta { name: "description", content: "from-island" }
                }
            }
        }
    }
}

#[component]
fn HeadIslandSsr() -> Element {
    render_island_boundary("HeadIsland", None, None, json!({}), (), head_island)
}

fn shortcut_island(_props: ()) -> Element {
    let mut win_keys = use_signal(String::new);
    let mut doc_keys = use_signal(String::new);
    use_window_event("keydown", move |evt| {
        win_keys.set(evt.data::<KeyboardData>().key().to_string());
    });
    use_document_event("keydown", move |evt| {
        doc_keys.set(evt.data::<KeyboardData>().key().to_string());
    });
    rsx! {
        span { class: "keys", "{win_keys}|{doc_keys}" }
    }
}

#[component]
fn ShortcutSsr() -> Element {
    render_island_boundary("Shortcut", None, None, json!({}), (), shortcut_island)
}

fn panicking_island(_props: ()) -> Element {
    panic!("boom during island mount");
}

#[component]
fn PanickingSsr() -> Element {
    render_island_boundary("Panicking", None, None, json!({}), (), || {
        rsx! { p { class: "fallback", "SSR kept" } }
    })
}

fn build_registry() -> TestIslandRegistry {
    let reg = TestIslandRegistry::new();
    reg.register(
        "SharedCounter",
        |props| {
            Ok(SharedCounterProps {
                label: field(props, "label")?,
                count: field(props, "count")?,
            })
        },
        shared_counter,
    );
    reg.register(
        "Drawer",
        |props| {
            Ok(DrawerProps {
                body: field(props, "body")?,
            })
        },
        drawer_island,
    );
    reg.register("HeadIsland", |_| Ok(()), head_island);
    reg.register("Shortcut", |_| Ok(()), shortcut_island);
    reg.register("Panicking", |_| Ok(()), panicking_island);
    reg
}

// [spec:frosh:req:testing.islands/test]
#[test]
fn islands_hydrate_sync_signals_and_isolate_pages() -> Result<(), String> {
    struct Report {
        page_a_after_click: [String; 2],
        page_b_untouched: String,
    }

    fn produce() -> Report {
        let reg = build_registry();
        let make_html = || {
            let shared = IslandSignal::named("shared_count", 10i32);
            ssr_page(rsx! {
                SharedCounterSsr { label: "left".to_owned(), count: shared.clone() }
                SharedCounterSsr { label: "right".to_owned(), count: shared }
            })
        };

        let doc_a = TestDocument::parse_html(&make_html());
        let mut rt_a = IslandRuntime::new(doc_a.clone(), reg.clone(), TestScheduler::new(0));
        rt_a.hydrate_document().unwrap();

        let doc_b = TestDocument::parse_html(&make_html());
        let mut rt_b = IslandRuntime::new(doc_b.clone(), reg, TestScheduler::new(0));
        rt_b.hydrate_document().unwrap();

        let inc = doc_a.query(".counter-left button.inc").unwrap().unwrap();
        rt_a.dispatch_event(
            inc,
            "click",
            PlatformEventData::new(Box::new(HeadlessMouseData::default())),
            true,
        );

        let left = doc_a.text_content(doc_a.query(".counter-left .value").unwrap().unwrap());
        let right = doc_a.text_content(doc_a.query(".counter-right .value").unwrap().unwrap());
        let other_page = doc_b.text_content(doc_b.query(".counter-left .value").unwrap().unwrap());

        Report {
            page_a_after_click: [left, right],
            page_b_untouched: other_page,
        }
    }

    fn assert_report(
        Report {
            page_a_after_click,
            page_b_untouched,
        }: Report,
    ) -> Result<(), String> {
        if page_a_after_click != ["11", "11"] {
            return Err(format!(
                "IslandSignal did not sync across islands: {page_a_after_click:?}"
            ));
        }
        if page_b_untouched != "10" {
            return Err(format!(
                "signal leaked across pages: expected 10, got {page_b_untouched}"
            ));
        }
        Ok(())
    }

    assert_report(produce())
}

// [spec:frosh:req:testing.islands/test]
#[test]
fn slots_head_page_events_and_panic_isolation() -> Result<(), String> {
    struct Report {
        nested_after_open_and_click: String,
        nested_count_after_close: usize,
        title_while_on: Option<String>,
        title_after_off: Option<String>,
        meta_after_off: bool,
        keys_text: String,
        panic_ssr_kept: String,
        panic_logged: bool,
    }

    fn produce() -> Report {
        let shared = IslandSignal::named("slot_sig", 1i32);
        let html = ssr_page(rsx! {
            DrawerSsr {
                body: Slot::from_element(rsx! {
                    SharedCounterSsr { label: "nested".to_owned(), count: shared }
                }),
            }
            HeadIslandSsr {}
            ShortcutSsr {}
            PanickingSsr {}
        });

        let doc = TestDocument::parse_html(&html);
        let mut rt = IslandRuntime::new(doc.clone(), build_registry(), TestScheduler::new(0));
        rt.hydrate_document().unwrap();

        // Toggle island Head on -> replaces Base title and adds meta.
        let toggle_head = doc.query("button.toggle-head").unwrap().unwrap();
        rt.dispatch_event(
            toggle_head,
            "click",
            PlatformEventData::new(Box::new(HeadlessMouseData::default())),
            true,
        );
        let title_while_on = doc.title();

        // Open drawer slot, click nested hydrated island, then close drawer.
        let toggle = doc.query(".drawer button.toggle").unwrap().unwrap();
        rt.dispatch_event(
            toggle,
            "click",
            PlatformEventData::new(Box::new(HeadlessMouseData::default())),
            true,
        );
        let nested_inc = doc.query(".counter-nested button.inc").unwrap().unwrap();
        rt.dispatch_event(
            nested_inc,
            "click",
            PlatformEventData::new(Box::new(HeadlessMouseData::default())),
            true,
        );
        let nested_after_open_and_click =
            doc.text_content(doc.query(".counter-nested .value").unwrap().unwrap());

        rt.dispatch_event(
            toggle,
            "click",
            PlatformEventData::new(Box::new(HeadlessMouseData::default())),
            true,
        );
        let nested_count_after_close = doc.query_all(".counter-nested").unwrap().len();

        // Toggle island Head off -> original title restored, island meta removed.
        rt.dispatch_event(
            toggle_head,
            "click",
            PlatformEventData::new(Box::new(HeadlessMouseData::default())),
            true,
        );
        let title_after_off = doc.title();
        let meta_after_off = doc
            .query("head > meta[name=\"description\"]")
            .unwrap()
            .is_some();

        // Dispatch window + document events.
        rt.dispatch_window_event(
            "keydown",
            PlatformEventData::new(Box::new(HeadlessKeyboardData {
                key: Key::Named(NamedKey::Escape),
                code: Code::Escape,
                modifiers: Modifiers::empty(),
                ..Default::default()
            })),
        );
        rt.dispatch_document_event(
            "keydown",
            PlatformEventData::new(Box::new(HeadlessKeyboardData {
                key: Key::Character("k".to_owned()),
                code: Code::KeyK,
                modifiers: Modifiers::empty(),
                ..Default::default()
            })),
        );
        let keys_text = doc.text_content(doc.query("span.keys").unwrap().unwrap());

        let panic_ssr_kept = doc
            .query(".fallback")
            .unwrap()
            .map(|id| doc.text_content(id))
            .unwrap_or_default();
        let panic_logged = rt.errors().iter().any(|e| e.contains("Panicking"));

        Report {
            nested_after_open_and_click,
            nested_count_after_close,
            title_while_on,
            title_after_off,
            meta_after_off,
            keys_text,
            panic_ssr_kept,
            panic_logged,
        }
    }

    fn assert_report(
        Report {
            nested_after_open_and_click,
            nested_count_after_close,
            title_while_on,
            title_after_off,
            meta_after_off,
            keys_text,
            panic_ssr_kept,
            panic_logged,
        }: Report,
    ) -> Result<(), String> {
        if nested_after_open_and_click != "2" {
            return Err(format!(
                "slotted nested island did not hydrate/update: {nested_after_open_and_click}"
            ));
        }
        if nested_count_after_close != 0 {
            return Err(format!(
                "closing slot did not remove nested island: {nested_count_after_close}"
            ));
        }
        if title_while_on.as_deref() != Some("Island Title") {
            return Err(format!(
                "island Head did not update title: {title_while_on:?}"
            ));
        }
        if title_after_off.as_deref() != Some("Base") || meta_after_off {
            return Err(format!(
                "island Head did not restore base title / remove meta: title={title_after_off:?}, meta={meta_after_off}"
            ));
        }
        if keys_text != "Escape|k" {
            return Err(format!("window/document events mismatch: {keys_text}"));
        }
        if panic_ssr_kept != "SSR kept" || !panic_logged {
            return Err(format!(
                "panicking island not isolated: kept={panic_ssr_kept:?}, logged={panic_logged}"
            ));
        }
        Ok(())
    }

    assert_report(produce())
}
