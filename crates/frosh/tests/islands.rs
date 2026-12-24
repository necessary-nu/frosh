#![cfg(not(target_arch = "wasm32"))]

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::sync::{Arc, Mutex};

use frosh::json::Json;
use frosh::prelude::*;
use frosh::serde_json::Value;
use tracing::field::Field;
use tracing::span::{Attributes, Id, Record};
use tracing::{Metadata, Subscriber};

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

/// JSON has no tuple keys, so a chart with any seats does not serialize.
#[island]
pub fn SeatingChart(seats: BTreeMap<(u8, u8), String>) -> Element {
    rsx! {
        ul {
            for ((row, seat) , guest) in seats {
                li { "{row}-{seat} {guest}" }
            }
        }
        Counter { initial: 5 }
    }
}

#[island]
pub fn ThemeToggle() -> Element {
    let dark = use_signal(|| false);
    rsx! { button { "Dark: {dark}" } }
}

#[island]
pub fn Toolbar(label: String) -> Element {
    rsx! {
        "{label}"
        ThemeToggle {}
    }
}

#[tokio::test]
async fn propless_islands_render_alone_and_nested() -> Result<(), String> {
    struct Report {
        html: String,
        hydrated_props: Result<(), String>,
    }

    async fn produce() -> Report {
        let client = App::<()>::new()
            .get("/toolbar", |ctx| async move {
                ctx.render(rsx! {
                    ThemeToggle { frosh_key: "theme" }
                    Toolbar { label: "Tools" }
                })
            })
            .test_client();
        let page = client.get("/toolbar").send().await;
        let props = Json::of(&BTreeMap::<String, u8>::new()).unwrap();
        Report {
            html: page.0.into_body().into_string().await.unwrap(),
            hydrated_props: __frosh_hydrate_ThemeToggle(&props).map_err(|err| err.to_string()),
        }
    }

    fn assert_report(
        Report {
            html,
            hydrated_props,
        }: Report,
    ) -> Result<(), String> {
        if html.matches("<button>Dark: false</button>").count() != 2 {
            return Err(format!("both toggles should render: {html}"));
        }
        if !html.contains(r#"{"id":0,"name":"ThemeToggle","props":{},"key":"theme"}"#) {
            return Err(format!("the state lacks the propless island: {html}"));
        }
        hydrated_props
    }

    assert_report(produce().await)
}

#[derive(Clone, Default)]
struct Recorder {
    messages: Arc<Mutex<Vec<String>>>,
}

impl Subscriber for Recorder {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let level = *event.metadata().level();
        event.record(&mut |_: &Field, value: &dyn Debug| {
            let mut messages = self.messages.lock().unwrap();
            messages.push(format!("{level}: {value:?}"));
        });
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

#[tokio::test]
async fn unserializable_props_leave_the_island_static() -> Result<(), String> {
    struct Report {
        status: u16,
        html: String,
        messages: Vec<String>,
    }

    async fn produce() -> Report {
        let recorder = Recorder::default();
        let messages = Arc::clone(&recorder.messages);
        let _guard = tracing::subscriber::set_default(recorder);
        let client = App::<()>::new()
            .get("/seats", |ctx| async move {
                let seats = BTreeMap::from([((1, 2), "Ada".to_owned())]);
                ctx.render(rsx! {
                    SeatingChart { seats }
                    OuterCard { title: "After".to_owned(), start: 7 }
                })
            })
            .test_client();
        let response = client.get("/seats").send().await.0;
        Report {
            status: response.status().as_u16(),
            html: response.into_body().into_string().await.unwrap(),
            messages: std::mem::take(&mut messages.lock().unwrap()),
        }
    }

    fn assert_report(
        Report {
            status,
            html,
            messages,
        }: Report,
    ) -> Result<(), String> {
        if status != 200 {
            return Err(format!("expected a 200, got {status}: {html}"));
        }
        if !html.contains("<li>1-2 Ada</li>") || html.contains("SeatingChart") {
            return Err(format!("expected static seats, got {html}"));
        }
        for island in [
            r#"data-frosh-island="Counter" data-frosh-id="0""#,
            r#"data-frosh-island="OuterCard" data-frosh-id="1""#,
            r#"{"id":0,"name":"Counter","props":{"initial":5}}"#,
        ] {
            if !html.contains(island) {
                return Err(format!("expected {island} to hydrate, got {html}"));
            }
        }
        let expected = "ERROR: the SeatingChart island will not hydrate, because its props do \
                        not serialize: key must be a string";
        if !messages.iter().any(|message| message == expected) {
            return Err(format!(
                "expected {expected:?} in the log, got {messages:?}"
            ));
        }
        Ok(())
    }

    assert_report(produce().await)
}

#[island]
pub fn HeadForm(name: String) -> Element {
    rsx! {
        Head {
            form { id: "{name}" }
            meta { name, content: "island" }
        }
    }
}

// [spec:frosh:req:ssr.head-contents+1/test]
#[tokio::test]
async fn heads_go_without_what_would_end_them() -> Result<(), String> {
    struct Report {
        page: String,
        partial: String,
        errors: Vec<String>,
    }

    async fn produce() -> Report {
        let recorder = Recorder::default();
        let messages = Arc::clone(&recorder.messages);
        let _guard = tracing::subscriber::set_default(recorder);
        let client = App::<()>::new()
            .app_wrapper(|inner| format!("<html><head></head><body>{inner}</body></html>"))
            .get("/", |ctx| async move {
                ctx.render(rsx! {
                    Head {
                        title { "Page" }
                        div { p { "lost" } }
                        base { href: "/a/" }
                        template { form { id: "inert" } }
                        noscript { "<form>" }
                    }
                    Partial { name: "main", HeadForm { name: "later" } }
                })
            })
            .test_client();
        let page = client.get("/").send().await.0;
        let request = client.get("/").header("Frosh-Partial", "true");
        let partial = request.send().await.0;
        let mut errors = std::mem::take(&mut *messages.lock().unwrap());
        errors.retain(|message| message.starts_with("ERROR"));
        Report {
            page: page.into_body().into_string().await.unwrap(),
            partial: partial.into_body().into_string().await.unwrap(),
            errors,
        }
    }

    fn assert_report(
        Report {
            page,
            partial,
            errors,
        }: Report,
    ) -> Result<(), String> {
        let kept = "<title>Page</title><base href=\"/a/\"/><template><form id=\"inert\"></form></template>\
                    <noscript>&#60;form&#62;</noscript>";
        let (head, body) = page.split_once("</head>").unwrap_or_default();
        let from_island = "<!--frosh-island-head--><meta content=\"island\" name=\"later\"/>";
        if !head.contains(kept) || !head.contains(from_island) || page.contains("lost") {
            return Err(format!("the head is not whole: {page}"));
        }
        if !body.contains("<template data-frosh-client-head=\"true\"><form id=\"later\">") {
            return Err(format!("the island has to hydrate with its form: {body}"));
        }
        let (delta, _) = partial.split_once("<!--frosh-part-").unwrap_or_default();
        if !delta.contains(kept) || delta.contains("lost") {
            return Err(format!("a navigation gets another head: {delta}"));
        }
        let expected = |name| {
            format!(
                "ERROR: a <head> cannot hold <{name}>, so the page goes without this element of a Head"
            )
        };
        if errors != ["div", "form", "div", "form"].map(expected) {
            return Err(format!(
                "one error for each element and response: {errors:?}"
            ));
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:ssr.head-contents+1/test]
#[tokio::test]
async fn heads_say_what_text_they_drop() -> Result<(), String> {
    struct Report {
        page: String,
        errors: Vec<String>,
    }

    async fn produce() -> Report {
        let recorder = Recorder::default();
        let messages = Arc::clone(&recorder.messages);
        let _guard = tracing::subscriber::set_default(recorder);
        let client = App::<()>::new()
            .app_wrapper(|inner| format!("<html><head></head><body>{inner}</body></html>"))
            .get("/", |ctx| async move {
                let long = "a < b and ".repeat(9);
                ctx.render(rsx! {
                    Head {
                        " \n\t"
                        title { "kept" }
                        "stray \u{e9}"
                        // A comment is no text, and neither is what an element holds.
                        if false { b {} }
                        style { "p {{}}" }
                        "{long}"
                    }
                    Head { "\u{a0}" }
                })
            })
            .test_client();
        let page = client.get("/").send().await.0;
        let mut errors = std::mem::take(&mut *messages.lock().unwrap());
        errors.retain(|message| message.starts_with("ERROR"));
        Report {
            page: page.into_body().into_string().await.unwrap(),
            errors,
        }
    }

    fn assert_report(Report { page, errors }: Report) -> Result<(), String> {
        let head = "<head><title>kept</title><style>p {}</style></head>";
        if !page.contains(head) || page.contains("stray") {
            return Err(format!("expected {head} in {page}"));
        }
        let expected = [
            "\"stray \u{e9}\"",
            "\"a < b and a < b and a < b and a < b and \"...",
            "\"\\u{a0}\"",
        ];
        let expected = expected.map(|text| {
            format!(
                "ERROR: a <head> cannot hold text, so the page goes without this of a Head: {text}"
            )
        });
        if errors != expected {
            return Err(format!("one error for each text, and not {errors:?}"));
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:ssr.shell-head+1/test]
#[tokio::test]
async fn an_app_head_with_a_div_stays_whole() -> Result<(), String> {
    struct Report {
        page: String,
        plain: String,
        errors: Vec<String>,
    }

    async fn produce() -> Report {
        let recorder = Recorder::default();
        let messages = Arc::clone(&recorder.messages);
        let _guard = tracing::subscriber::set_default(recorder);
        let client = App::<()>::new()
            .app_wrapper(|inner| {
                format!(
                    "<html><head><!-- a --><title>App</title><div id=a></div>loose<?no text?>\
                     <![if IE]><!-- b --><img src=b><img src=b><style>c</style>\n<!-- c -->\
                     </head><body>{inner}</body></html>"
                )
            })
            .get("/", |ctx| async move {
                ctx.render(rsx! {
                    Head { title { "Page" } style { "d" } }
                })
            })
            .get("/plain", |ctx| async move { ctx.render(rsx! { p {} }) })
            .test_client();
        let page = client.get("/").send().await.0;
        let plain = client.get("/plain").send().await.0;
        let mut errors = std::mem::take(&mut *messages.lock().unwrap());
        errors.retain(|message| message.starts_with("ERROR"));
        Report {
            page: page.into_body().into_string().await.unwrap(),
            plain: plain.into_body().into_string().await.unwrap(),
            errors,
        }
    }

    fn assert_report(
        Report {
            page,
            plain,
            errors,
        }: Report,
    ) -> Result<(), String> {
        let head = "<head><!-- a --><!-- b --><style>c</style><!-- c -->\
                    <title>Page</title><style>d</style>\
                    <div id=a></div><img src=b><img src=b></head>";
        if !page.contains(head) {
            return Err(format!("expected {head} in {page}"));
        }
        if !plain.contains("<!-- a --><title>App</title><div id=a></div>loose<?no text?>") {
            return Err(format!("a page without a Head keeps the app's: {plain}"));
        }
        let of = |what| {
            format!("ERROR: the app's own <head> cannot hold {what}, at which a browser ends it")
        };
        let expected = ["<div>", "text", "<img>", "<img>"].map(of);
        if errors != [expected.clone(), expected].concat() {
            return Err(format!("each page has the same four: {errors:?}"));
        }
        Ok(())
    }

    assert_report(produce().await)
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

// [spec:frosh:req:islands.signal-sync+1/test]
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

// [spec:frosh:req:islands.slot-reviver+2/test]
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

#[island]
pub fn VisitorCard(visitor: IslandSignal<String>, basket: IslandSignal<Vec<String>>) -> Element {
    let name = visitor.bind_signal();
    let greeting = IslandSignal::named("greeting", format!("Hello {name}"));
    let greeting = greeting.bind_signal();
    let unbound = visitor.get();
    let previous = IslandSignal::named("previous", "nobody".to_owned());
    rsx! {
        p { "{name}, {unbound}, {greeting}, after {previous.get()}" }
        Each { items: basket, render: |item: String| rsx! { b { "{item}" } } }
    }
}

fn visitor_card(visitor: &str) -> Element {
    let shared = IslandSignal::named("visitor", visitor.to_owned());
    IslandSignal::named("previous", String::new()).set(visitor.to_owned());
    let basket = IslandSignal::new(vec![format!("basket of {visitor}")]);
    rsx! { VisitorCard { visitor: shared, basket } }
}

fn visitor_app() -> App<()> {
    App::<()>::new()
        .get("/page/:visitor", |ctx| async move {
            tokio::task::yield_now().await;
            let visitor = ctx.param("visitor").unwrap_or_default();
            ctx.render(rsx! {
                Partial { name: "main", {visitor_card(visitor)} }
            })
        })
        .get("/stream/:visitor", |ctx| async move {
            let visitor = ctx.param("visitor").unwrap_or_default().to_owned();
            ctx.render_stream(|suspense| {
                let late_visitor = visitor.clone();
                let late = suspense.boundary(rsx! { i { "wait" } }, async move {
                    tokio::task::yield_now().await;
                    visitor_card(&late_visitor)
                });
                rsx! {
                    {visitor_card(&visitor)}
                    Partial { name: "main", {late} }
                }
            })
        })
}

async fn visit_concurrently() -> Vec<(String, String)> {
    let client = std::sync::Arc::new(visitor_app().test_client());
    let mut requests = tokio::task::JoinSet::new();
    for number in 0..64 {
        let visitor = format!("visitor-{:02}", number / 4);
        let route = ["page", "stream"][number % 2];
        let is_partial = number % 4 >= 2;
        let client = std::sync::Arc::clone(&client);
        requests.spawn(async move {
            let mut request = client.get(format!("/{route}/{visitor}"));
            if is_partial {
                request = request.header("Frosh-Partial", "true");
            }
            let response = request.send().await;
            (visitor, response.0.into_body().into_string().await.unwrap())
        });
    }
    requests.join_all().await
}

fn find_foreign_data(visitor: &str, html: &str) -> Option<&'static str> {
    let card = format!("<p>{visitor}, {visitor}, Hello {visitor}, after nobody</p>");
    let has_own_card = html.contains(&card);
    if !has_own_card || !html.contains(&format!("<b>basket of {visitor}</b>")) {
        return Some("lacks the visitor's own card");
    }
    let is_foreign = html.matches("visitor-").count() != html.matches(visitor).count();
    is_foreign.then_some("has another visitor's data")
}

// [spec:frosh:req:islands.signal-isolation/test]
#[tokio::test]
async fn interleaved_requests_on_one_thread_share_no_signals() -> Result<(), String> {
    struct Report {
        pages: Vec<(String, String)>,
    }

    async fn produce() -> Report {
        Report {
            pages: visit_concurrently().await,
        }
    }

    fn assert_report(Report { pages }: Report) -> Result<(), String> {
        for (visitor, html) in pages {
            if let Some(problem) = find_foreign_data(&visitor, &html) {
                return Err(format!("the page for {visitor} {problem}: {html}"));
            }
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:islands.signal-isolation/test]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_requests_share_no_signals() -> Result<(), String> {
    struct Report {
        pages: Vec<(String, String)>,
    }

    async fn produce() -> Report {
        Report {
            pages: visit_concurrently().await,
        }
    }

    fn assert_report(Report { pages }: Report) -> Result<(), String> {
        for (visitor, html) in pages {
            if let Some(problem) = find_foreign_data(&visitor, &html) {
                return Err(format!("the page for {visitor} {problem}: {html}"));
            }
        }
        Ok(())
    }

    assert_report(produce().await)
}
