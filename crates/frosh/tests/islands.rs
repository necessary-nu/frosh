#![cfg(not(target_arch = "wasm32"))]

use frosh::prelude::*;
use frosh::serde_json::Value;

#[island]
pub fn Counter(initial: i32) -> Element {
    let mut count = use_signal(|| initial);
    rsx! {
        div { class: "counter",
            button { onclick: move |_| count += 1, "Count: {count}" }
        }
    }
}

#[island]
pub fn OuterCard(title: String, start: i32) -> Element {
    rsx! {
        section { class: "outer-card",
            h2 { "{title}" }
            Counter { initial: start }
        }
    }
}

#[island(wrapper = "tbody")]
pub fn TableBodyIsland(label: String) -> Element {
    rsx! {
        tr { td { "{label}" } }
    }
}

#[island]
pub fn SignalReader(shared: IslandSignal<i32>) -> Element {
    let val = shared.bind_signal();
    rsx! { span { "Read: {val}" } }
}

#[island]
pub fn SignalWriter(shared: IslandSignal<i32>) -> Element {
    let val = shared.bind_signal();
    rsx! { button { "Write: {val}" } }
}

#[island]
pub fn AccordionShell(title: String, body: Slot) -> Element {
    rsx! {
        details {
            summary { "{title}" }
            SlotView { slot: body }
        }
    }
}

// [spec:frosh:req:islands.ssr-boundary+1/test]
#[tokio::test]
async fn island_renders_boundary_wrapper_and_state_payload() {
    let client = App::<()>::new()
        .app_wrapper(|inner| format!("<html><body>{inner}</body></html>"))
        .get("/counter", |ctx| async move {
            ctx.render(rsx! {
                main {
                    h1 { "Page" }
                    Counter { initial: 7, frosh_key: "main-counter".to_owned() }
                    table {
                        TableBodyIsland { label: "row-1".to_owned() }
                    }
                }
            })
        })
        .test_client();

    let res = client.get("/counter").send().await;
    res.assert_status_is_ok();
    let html = res.0.into_body().into_string().await.unwrap();

    assert!(html.contains("<main><h1>Page</h1>"));
    assert!(!html.contains("data-node-hydration="));
    assert!(html.contains("Count: 7"));
    assert!(html.contains("row-1"));
    assert!(html.contains("<script id=\"__FROSH_STATE__\" type=\"application/json\">"));

    let marker = "<script id=\"__FROSH_STATE__\" type=\"application/json\">";
    let start = html.find(marker).unwrap() + marker.len();
    let end = html[start..].find("</script>").unwrap() + start;
    let payload: Value = frosh::serde_json::from_str(&html[start..end]).unwrap();
    let islands = payload["islands"].as_array().unwrap();
    assert_eq!(islands.len(), 2);

    let counter = islands.iter().find(|i| i["name"] == "Counter").unwrap();
    let counter_id = counter["id"].as_u64().unwrap();
    assert_eq!(counter["props"]["initial"], 7);
    assert_eq!(counter["key"], "main-counter");
    assert!(html.contains(&format!(
        "<frosh-island data-frosh-island=\"Counter\" data-frosh-id=\"{counter_id}\" data-frosh-key=\"main-counter\" style=\"display:contents\">"
    )));

    let tbody = islands
        .iter()
        .find(|i| i["name"] == "TableBodyIsland")
        .unwrap();
    let tbody_id = tbody["id"].as_u64().unwrap();
    assert_eq!(tbody["props"]["label"], "row-1");
    assert!(html.contains(&format!(
        "<tbody data-frosh-island=\"TableBodyIsland\" data-frosh-id=\"{tbody_id}\">"
    )));
}

// [spec:frosh:req:islands.outermost-nesting/test]
#[tokio::test]
async fn nested_island_hydrates_only_outermost_boundary() {
    let client = App::<()>::new()
        .get("/nested", |ctx| async move {
            ctx.render(rsx! {
                OuterCard { title: "Wrapper".to_owned(), start: 42 }
            })
        })
        .test_client();

    let res = client.get("/nested").send().await;
    res.assert_status_is_ok();
    let html = res.0.into_body().into_string().await.unwrap();

    assert_eq!(html.matches("<frosh-island ").count(), 1);
    assert!(html.contains("data-frosh-island=\"OuterCard\""));
    assert!(!html.contains("data-frosh-island=\"Counter\""));
    assert!(html.contains("Wrapper"));
    assert!(html.contains("Count: 42"));
}

// [spec:frosh:req:islands.signal-sync/test]
#[tokio::test]
async fn shared_signal_serializes_once_across_two_islands() {
    let client = App::<()>::new()
        .get("/shared", |ctx| async move {
            let shared = IslandSignal::named("shared_count", 5i32);
            ctx.render(rsx! {
                div {
                    SignalReader { shared: shared.clone() }
                    SignalWriter { shared }
                }
            })
        })
        .test_client();

    let res = client.get("/shared").send().await;
    res.assert_status_is_ok();
    let html = res.0.into_body().into_string().await.unwrap();
    let marker = "<script id=\"__FROSH_STATE__\" type=\"application/json\">";
    let start = html.find(marker).unwrap() + marker.len();
    let end = html[start..].find("</script>").unwrap() + start;
    let payload: Value = frosh::serde_json::from_str(&html[start..end]).unwrap();

    assert_eq!(payload["signals"]["shared_count"], 5);
    assert_eq!(payload["signals"].as_object().unwrap().len(), 1);
    let islands = payload["islands"].as_array().unwrap();
    assert_eq!(islands.len(), 2);
    for isl in islands {
        assert_eq!(isl["props"]["shared"]["$frosh_signal"], "shared_count");
    }
}

// [spec:frosh:req:islands.slot-reviver/test]
#[tokio::test]
async fn island_slot_preserves_server_children_and_nested_island() {
    let client = App::<()>::new()
        .app_wrapper(|inner| format!("<html><body>{inner}</body></html>"))
        .get("/slot", |ctx| async move {
            ctx.render(rsx! {
                AccordionShell {
                    title: "Details".to_owned(),
                    body: Slot::from_element(rsx! {
                        p { "Server prose" }
                        Counter { initial: 9 }
                    }),
                }
            })
        })
        .test_client();

    let res = client.get("/slot").send().await;
    res.assert_status_is_ok();
    let html = res.0.into_body().into_string().await.unwrap();

    assert!(html.contains("<p>Server prose</p>"));
    assert!(html.contains("data-frosh-slot-target=\"0\""));
    assert!(html.contains("<template data-frosh-slot=\"0\">"));
    assert!(html.contains("data-frosh-island=\"AccordionShell\""));
    assert!(html.contains("data-frosh-island=\"Counter\""));

    let marker = "<script id=\"__FROSH_STATE__\" type=\"application/json\">";
    let start = html.find(marker).unwrap() + marker.len();
    let end = html[start..].find("</script>").unwrap() + start;
    let payload: Value = frosh::serde_json::from_str(&html[start..end]).unwrap();
    let islands = payload["islands"].as_array().unwrap();
    assert_eq!(islands.len(), 2);

    let shell = islands
        .iter()
        .find(|i| i["name"] == "AccordionShell")
        .unwrap();
    assert_eq!(shell["props"]["body"]["$frosh_slot"], 0);
    let inner = islands.iter().find(|i| i["name"] == "Counter").unwrap();
    assert_eq!(inner["props"]["initial"], 9);
}
