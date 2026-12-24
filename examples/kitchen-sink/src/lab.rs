//! Pages that put islands through less common shapes for the browser tests.

use frosh::prelude::*;
use frosh::serde_json::json;

use crate::app::{AppState, user_html};
use crate::islands::failures::{
    BrowserOnly, Fuse, Gauge, HostsWidget, Shortcuts, Stock, StockCount, StockTitle, Unsound,
};
use crate::islands::head::{HeadForm, PanelTitle, ThemeSheet, UnreadTitle};
use crate::islands::kept::{CartPanel, Fragile, Percent, Progress};
use crate::islands::slots::{Disclosure, Note, SearchBox, SelectableCard, Tabs, ThemeToggle};
use crate::islands::{Counter, SignalDisplay, SignalTrigger, Signup, SlotShell};

pub fn add_lab_routes(app: App<AppState>) -> App<AppState> {
    let assets = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/assets");
    app.with(static_files(assets))
        .get("/lab/slots", |ctx| async move { ctx.render(slots_page()) })
        .get("/lab/pages/:name", |ctx| async move {
            let name = ctx.param("name").unwrap_or_default().to_owned();
            ctx.render(slot_navigation_page(&name))
        })
        .get(
            "/lab/failures",
            |ctx| async move { ctx.render(failures_page()) },
        )
        .get("/lab/fuses", |ctx| async move { ctx.render(fuses_page()) })
        .get("/lab/boundaries", |ctx| async move {
            ctx.render_stream(boundaries_page)
        })
        .get("/lab/kept/:page", |ctx| async move {
            let page = ctx.param("page").and_then(|page| page.parse().ok());
            ctx.render(kept_page(page.unwrap_or(1).clamp(1, 3)))
        })
        .get("/lab/components/:page", |ctx| async move {
            let page = ctx.param("page").and_then(|page| page.parse().ok());
            ctx.render(components_page(page.unwrap_or(1)))
        })
        .get("/lab/head", |ctx| async move { ctx.render(head_page()) })
        .get("/lab/stock-title", |ctx| async move {
            let nonce = ctx.csp_nonce().unwrap_or_default().to_owned();
            ctx.render(rsx! { StockTitle { item: "Shoes", nonce } })
        })
        .get("/lab/theme", |ctx| async move {
            ctx.render(rsx! {
                section { id: "first", ThemeSheet {} }
                section { id: "second", ThemeSheet {} }
            })
        })
        .get("/lab/heads/:name", |ctx| async move {
            let name = ctx.param("name").unwrap_or_default().to_owned();
            ctx.render(head_navigation_page(&name))
        })
        .get("/lab/late-slots", |ctx| async move {
            ctx.render_stream(|suspense| {
                let late = suspense.boundary(rsx! { p { "Loading" } }, async {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    let stray = "</template><b class=\"stray\">not</b> spilled";
                    rsx! {
                        p { dangerous_inner_html: stray }
                        Counter { initial: 300 }
                        Disclosure {
                            start_open: false,
                            body: Slot::from_element(rsx! {
                                p { dangerous_inner_html: stray }
                                p { class: "deep", "deep" }
                                Counter { initial: 400 }
                            }),
                        }
                    }
                });
                let widget = suspense.boundary(rsx! { p { "Loading" } }, async {
                    let props = json!({ "label": "late" });
                    rsx! { JsIsland { module: "/lab/widget.js", props } }
                });
                // A user's templates, with the numbers of slots yet to come.
                let posing = (0..8)
                    .map(|id| format!("<template data-frosh-slot=\"{id}\"><p class=\"deep\">forged</p></template>"))
                    .collect::<String>();
                rsx! {
                    div { dangerous_inner_html: posing }
                    section { id: "late-slot",
                        Disclosure { start_open: false, body: Slot::from_element(late) }
                    }
                    section { id: "late-widget",
                        Disclosure { start_open: false, body: Slot::from_element(widget) }
                    }
                }
            })
        })
        .get("/lab/notes/:name", |ctx| async move {
            ctx.render(notes_page(ctx.param("name").unwrap_or_default()))
        })
        .get("/lab/late-nav", |ctx| async move {
            ctx.render_stream(late_nav_page)
        })
        .get("/lab/late-form", |ctx| async move {
            ctx.render_stream(late_form_page)
        })
        .get("/lab/late-form/send", |_ctx| async {
            SEND_LATE_FORM.notify_one();
            "sent"
        })
        .get("/lab/late-head", |ctx| async move {
            ctx.render_stream(|suspense| {
                let late = suspense.boundary(rsx! { p { "Loading" } }, async {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    rsx! { section { id: "late", UnreadTitle { name: "Late" } } }
                });
                rsx! { h1 { "Shell" } {late} }
            })
        })
}

/// `one` has head elements of its own and an island's, `also` has only that
/// island, `two` only its own, and `bare` neither. The theme and the form are on
/// every page.
fn head_navigation_page(name: &str) -> Element {
    rsx! {
        if name == "one" {
            Head {
                title { "One" }
                meta { name: "description", content: "About one" }
                meta { name: "robots", content: "noindex" }
                meta { http_equiv: "refresh", content: "9000" }
                link { rel: "stylesheet", href: "/styles.css" }
                style { "h1 {{ color: teal }}" }
            }
        }
        if name == "two" {
            Head {
                title { "Two" }
                link { rel: "stylesheet", href: "/styles.css" }
                link { rel: "stylesheet", href: "/styles.css" }
            }
        }
        nav { "f-client-nav": "true",
            for target in ["one", "also", "two", "bare"] {
                a { id: "to-{target}", href: "/lab/heads/{target}", "{target}" }
            }
            ThemeSheet {}
            HeadForm {}
        }
        Partial { name: "heads",
            h1 { "{name}" }
            if name == "one" || name == "also" { UnreadTitle { name } }
            if name == "one" { ThemeSheet {} }
        }
    }
}

fn kept_page(page: u8) -> Element {
    let (currency, done) = match page {
        1 => ("NOK", 1),
        2 => ("SEK", 2),
        _ => ("EUR", 101),
    };
    let number = i32::from(page);
    let total = IslandSignal::new(number * 100);
    let body = || {
        Slot::from_element(rsx! {
            p { "details {page}" }
            Counter { initial: number * 10, frosh_key: "in-slot" }
            Counter { initial: number * 1000 }
            JsIsland {
                module: "/lab/kept.js",
                island_key: "js-in-slot".to_owned(),
                props: json!({ "label": format!("slot {page}") }),
            }
        })
    };
    rsx! {
        nav { "f-client-nav": "true",
            for page in 1..=3 {
                a { id: "kept-{page}", href: "/lab/kept/{page}", "{page}" }
            }
        }
        section { id: "kept",
            Partial { name: "kept",
                h1 { "page {page}" }
                if page == 2 {
                    p { "Something above the islands" }
                }
                for (key, is_open) in [("open-cart", true), ("closed-cart", false)] {
                    CartPanel {
                        currency,
                        start: number,
                        is_open,
                        total: total.clone(),
                        body: body(),
                        frosh_key: key,
                    }
                }
                SignalTrigger { shared: total }
                JsIsland {
                    module: "/lab/kept.js",
                    island_key: "js".to_owned(),
                    props: json!({ "label": currency }),
                }
                Progress { done: Percent(done), frosh_key: "progress" }
                Fragile { level: number, frosh_key: "fragile" }
                UnreadTitle { name: currency, frosh_key: "title" }
            }
        }
    }
}

/// The browser test bundles these from `tests/components`, with the packages.
fn components_page(page: u8) -> Element {
    let label = if page == 1 { "NOK" } else { "SEK" };
    let on_server = format!(
        "<button type=\"button\">{label}, first {label}, 0 clicks</button><input aria-label=\"note\">"
    );
    rsx! {
        nav { "f-client-nav": "true",
            for page in 1..=3 {
                a { id: "components-{page}", href: "/lab/components/{page}", "{page}" }
            }
        }
        Partial { name: "components",
            h1 { "page {page}" }
            if page < 3 {
                JsIsland {
                    module: "/components/ReactBadge.js",
                    island_key: "ReactBadge",
                    props: json!({ "label": label }),
                }
                for name in ["ReactNote", "PreactNote"] {
                    for (key, ssr_html) in [("drawn", None), ("hydrated", Some(on_server.clone()))] {
                        JsIsland {
                            module: "/components/{name}.js",
                            island_key: "{name}-{key}",
                            props: json!({ "label": label }),
                            ssr_html,
                        }
                    }
                }
            }
        }
    }
}

fn head_page() -> Element {
    rsx! {
        Head { title { "Lab" } }
        section { id: "unread", UnreadTitle { name: "Inbox" } }
        section { id: "panel", PanelTitle {} }
        section { id: "beside", Counter { initial: 1 } }
    }
}

fn failures_page() -> Element {
    let shared = IslandSignal::named("lab_failures", 1i32);
    rsx! {
        Gauge { level: f64::INFINITY }
        BrowserOnly { shared: shared.clone() }
        HostsWidget {}
        JsIsland { module: "/lab/throws.js" }
        JsIsland { module: "/lab/missing.js" }
        section { id: "sound",
            Gauge { level: 1.5 }
            SignalTrigger { shared }
            JsIsland { module: "/lab/widget.js", props: json!({ "label": "widget" }) }
        }
    }
}

fn fuses_page() -> Element {
    let load = IslandSignal::named("lab_load", 1i32);
    let counter = || Slot::from_element(rsx! { Counter { initial: 5 } });
    rsx! {
        for place in ["render", "handler", "task", "effect"] {
            Fuse {
                place,
                load: load.clone(),
                help: counter(),
                frosh_key: place,
            }
        }
        Shortcuts { load: load.clone() }
        SignalTrigger { shared: load }
        Counter { initial: 1 }
    }
}

/// Parts that fail inside an `ErrorBoundary`: on the page, in an island, in a
/// closed slot and in a streamed boundary.
fn boundaries_page(suspense: &SuspenseCollector) -> Element {
    let guarded = |initial: i32| {
        rsx! {
            ErrorBoundary {
                handle_error: move |_| rsx! {
                    p { "Not in stock" }
                    Counter { initial }
                },
                Counter { initial: 1 }
                StockCount { is_open: false }
            }
            Counter { initial: initial + 1 }
        }
    };
    let late = suspense.boundary(rsx! { p { "Loading" } }, async move {
        rsx! { {guarded(20)} Stock { item: "Coats" } }
    });
    rsx! {
        section { id: "on-page", {guarded(10)} }
        section { id: "in-island", Stock { item: "Shoes" } }
        section { id: "in-slot",
            Disclosure { start_open: false, body: Slot::from_element(rsx! { Stock { item: "Hats" } }) }
        }
        section { id: "streamed", {late} }
        section { id: "unsound",
            Unsound {
                help: Slot::from_element(rsx! {
                    Counter { initial: 30 }
                    JsIsland { module: "/lab/widget.js", props: json!({ "label": "help" }) }
                }),
            }
        }
    }
}

/// The notes hold a copy of what frosh writes for the rest of the page.
fn notes_page(name: &str) -> Element {
    let html = "<!--frosh-partial:notes:replace--><p>copied</p><!--/frosh-partial-->\
         <frosh-island data-frosh-island=\"Counter\" data-frosh-id=\"1\" data-frosh-key=\"count\" \
         data-frosh-hydrated=\"1\"><button>copied</button></frosh-island>\
         <div data-frosh-island=\"Menu\"><template data-frosh-client-head=\"true\">\
         <style id=\"copied\">h1 { color: red }</style></template></div>\
         <template data-frosh-slot=\"0\"><p>copied</p></template>";
    rsx! {
        nav { "f-client-nav": "true",
            a { id: "to-two", href: "/lab/notes/two", "Two" }
        }
        section { id: "notes",
            Partial { name: "notes",
                h1 { "{name}" }
                Note { html }
                Counter { initial: 1, frosh_key: "count" }
                Disclosure { start_open: false, body: Slot::from_element(rsx! { p { "slot {name}" } }) }
            }
        }
        aside { Note { html } }
    }
}

static SEND_LATE_FORM: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// The form in the fallback is an island, which has to go when the other comes.
/// Before that, the page's elements have the names that Frosh shares.
fn late_form_page(suspense: &SuspenseCollector) -> Element {
    let early = rsx! { section { id: "early", Signup { seats: 2 } } };
    let late = suspense.boundary(early, async {
        SEND_LATE_FORM.notified().await;
        rsx! { section { id: "late", Signup { seats: 3 } } }
    });
    rsx! {
        div { dangerous_inner_html: user_html(1) }
        {late}
    }
}

/// Only the boundary turns client navigation on.
fn late_nav_page(suspense: &SuspenseCollector) -> Element {
    let links = suspense.boundary(rsx! { p { "Loading" } }, async {
        rsx! {
            nav { "f-client-nav": "true",
                a { id: "to-bare", href: "/lab/heads/bare", "bare" }
            }
        }
    });
    rsx! {
        Head {
            title { "Late" }
            meta { name: "description", content: "About late" }
        }
        {links}
        Partial { name: "heads", h1 { "late" } }
    }
}

fn slot_navigation_page(name: &str) -> Element {
    let first = if name == "one" { 100 } else { 200 };
    let count = IslandSignal::new(1);
    let links = rsx! {
        a { href: "/lab/pages/one", "One" }
        a { href: "/lab/pages/two", "Two" }
    };
    rsx! {
        nav { "f-client-nav": "true",
            a { id: "to-two", href: "/lab/pages/two", "Two" }
        }
        aside {
            Disclosure {
                start_open: false,
                body: Slot::from_element(rsx! {
                    p { "aside {name}" }
                    JsIsland { module: "/signal-probe.js", props: json!({ "signal": count }) }
                    SignalTrigger { shared: count }
                    {links.clone()}
                    Disclosure { start_open: false, body: Slot::from_element(links) }
                }),
            }
        }
        section { id: "region",
            Partial { name: "region",
                h1 { "{name}" }
                SlotShell {
                    heading: "Shell",
                    body: Slot::from_element(rsx! { p { "open {name}" } Counter { initial: first } }),
                }
                Disclosure {
                    start_open: false,
                    body: Slot::from_element(rsx! {
                        p { "closed {name}" }
                        Counter { initial: first + 50 }
                    }),
                }
            }
        }
    }
}

fn slots_page() -> Element {
    let shared = IslandSignal::named("lab_shared", 1i32);
    rsx! {
        section { id: "opened",
            Disclosure {
                start_open: true,
                body: Slot::from_element(rsx! {
                    p { "opened text" }
                    Counter { initial: 1 }
                    SignalTrigger { shared: shared.clone() }
                    JsIsland { module: "/lab/widget.js", props: json!({ "label": "widget" }) }
                }),
            }
            SignalTrigger { shared: shared.clone() }
        }
        section { id: "closed",
            Disclosure {
                start_open: false,
                body: Slot::from_element(rsx! {
                    p { "closed text" }
                    Counter { initial: 20 }
                }),
            }
        }
        section { id: "tabs",
            Tabs {
                first: Slot::from_element(rsx! { p { "first tab" } Counter { initial: 30 } }),
                second: Slot::from_element(rsx! { p { "second tab" } Counter { initial: 40 } }),
            }
        }
        for name in ["one", "two"] {
            section { id: "nested-{name}",
                SlotShell {
                    heading: "outer {name}",
                    body: Slot::from_element(rsx! {
                        p { "outer body {name}" }
                        SlotShell {
                            heading: "inner {name}",
                            body: Slot::from_element(rsx! { p { class: "inner", "inner body {name}" } }),
                        }
                        Disclosure {
                            start_open: false,
                            body: Slot::from_element(rsx! { p { class: "deep", "deep body {name}" } }),
                        }
                    }),
                }
            }
        }
        section { id: "events",
            SelectableCard {
                body: Slot::from_element(rsx! {
                    p { "card text" }
                    SearchBox { label: "Find" }
                }),
            }
        }
        section { id: "propless", ThemeToggle {} }
        section { id: "tags",
            SignalDisplay {
                shared,
                tags: IslandSignal::named("lab_tags", Vec::<String>::new()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use crate::app::build_kitchen_sink_app;
    use crate::islands::slots::{Note, NoteProps};

    #[tokio::test]
    async fn every_lab_slot_has_its_own_template() -> Result<(), String> {
        struct Report {
            shown: BTreeSet<String>,
            templates: Vec<String>,
            nested_texts: Vec<usize>,
            propless_state: bool,
            current_links: Vec<usize>,
        }

        fn values_of(html: &str, attribute: &str) -> Vec<String> {
            let parts = html.split(attribute).skip(1);
            let values = parts.filter_map(|rest| rest.split('"').next());
            values.map(ToOwned::to_owned).collect()
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let page = client.get("/lab/slots").send().await;
            let html = page.0.into_body().into_string().await.unwrap();
            let page = client.get("/lab/pages/one").send().await;
            let linked = page.0.into_body().into_string().await.unwrap();
            let shown = values_of(&html, "data-frosh-slot-target=\"");
            let texts = [
                "inner body one",
                "inner body two",
                "deep body one",
                "deep body two",
            ];
            Report {
                shown: shown.into_iter().collect(),
                templates: values_of(&html, "<template data-frosh-slot=\""),
                nested_texts: texts.map(|text| html.matches(text).count()).to_vec(),
                propless_state: html.contains(r#""name":"ThemeToggle","props":{}"#),
                current_links: ["one", "two"]
                    .map(|name| {
                        let link = format!("<a href=\"/lab/pages/{name}\" data-current=\"true\"");
                        linked.matches(&link).count()
                    })
                    .to_vec(),
            }
        }

        fn assert_report(
            Report {
                shown,
                templates,
                nested_texts,
                propless_state,
                current_links,
            }: Report,
        ) -> Result<(), String> {
            let unique: BTreeSet<_> = templates.iter().cloned().collect();
            if unique.len() != templates.len() || !shown.is_subset(&unique) {
                return Err(format!("slots {shown:?} with templates {templates:?}"));
            }
            if !propless_state {
                return Err("the island without props is not in the state".to_owned());
            }
            // In the closed slot and in the one inside it.
            if current_links != [2, 0] {
                return Err(format!("links in slots are marked {current_links:?} times"));
            }
            // An open slot is in the page, in its own template, and in the
            // template of the slot around it. A closed one is only in its own.
            if nested_texts != [3, 3, 1, 1] {
                return Err(format!("nested slots appear {nested_texts:?} times"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:partials.kept-island-props/test]
    #[tokio::test]
    async fn kept_pages_share_keys_but_not_props() -> Result<(), String> {
        struct Report {
            pages: [String; 2],
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let mut pages = [String::new(), String::new()];
            for (html, url) in pages.iter_mut().zip(["/lab/kept/1", "/lab/kept/2"]) {
                let request = client.get(url).header("Frosh-Partial", "true");
                let body = request.send().await.0.into_body();
                *html = body.into_string().await.unwrap();
            }
            Report { pages }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            let keys = [
                "open-cart",
                "closed-cart",
                "in-slot",
                "js",
                "fragile",
                "title",
            ];
            for (html, currency) in pages.iter().zip(["NOK", "SEK"]) {
                let is_missing = |key: &str| !html.contains(&format!("data-frosh-key=\"{key}\""));
                if let Some(key) = keys.into_iter().find(|key| is_missing(key)) {
                    return Err(format!("{key} is not on both pages: {html}"));
                }
                if !html.contains(&format!(r#""currency":"{currency}""#)) {
                    return Err(format!("the carts should get {currency}: {html}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:partials.kept-island-props/test]
    #[tokio::test]
    async fn component_pages_bring_the_same_islands() -> Result<(), String> {
        struct Report {
            pages: Vec<String>,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let mut pages = Vec::new();
            for page in 1..=3 {
                let request = client.get(format!("/lab/components/{page}"));
                let response = request.header("Frosh-Partial", "true").send().await.0;
                pages.push(response.into_body().into_string().await.unwrap());
            }
            Report { pages }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            for (html, label) in pages.iter().zip(["NOK", "SEK"]) {
                for key in ["ReactBadge", "ReactNote-drawn", "PreactNote-hydrated"] {
                    if !html.contains(&format!("data-frosh-key=\"{key}\"")) {
                        return Err(format!("{key} is not on both pages: {html}"));
                    }
                }
                let drawn = format!(">{label}, first {label}, 0 clicks</button>");
                if html.matches(&drawn).count() != 2 {
                    return Err(format!("two islands come with their HTML: {html}"));
                }
            }
            if pages[2].contains("data-frosh-js-island") {
                return Err(format!("the last page has islands: {}", pages[2]));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn lab_navigation_sends_the_new_page_slots() -> Result<(), String> {
        struct Report {
            texts: Vec<usize>,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let request = client.get("/lab/pages/two").header("Frosh-Partial", "true");
            let body = request.send().await.0.into_body();
            let html = body.into_string().await.unwrap();
            let count = |text: &str| html.matches(text).count();
            Report {
                texts: ["open two", "closed two", "aside two"].map(count).to_vec(),
            }
        }

        fn assert_report(Report { texts }: Report) -> Result<(), String> {
            if texts != [2, 1, 0] {
                return Err(format!("open, closed and outside slots sent: {texts:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn lab_failures_break_props_not_the_page() -> Result<(), String> {
        struct Report {
            levels: Vec<usize>,
            js_islands: usize,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let page = client.get("/lab/failures").send().await;
            let html = page.0.into_body().into_string().await.unwrap();
            let levels = [r#"{"level":null}"#, r#"{"level":1.5}"#];
            Report {
                levels: levels.map(|props| html.matches(props).count()).to_vec(),
                js_islands: html.matches("<frosh-js-island ").count(),
            }
        }

        fn assert_report(Report { levels, js_islands }: Report) -> Result<(), String> {
            if levels != [1, 1] || js_islands != 3 {
                return Err(format!("unexpected islands: {levels:?} {js_islands}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn lab_fuses_are_whole_at_first() -> Result<(), String> {
        struct Report {
            status: u16,
            fuses: usize,
            is_blown: bool,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let page = client.get("/lab/fuses").send().await.0;
            let status = page.status().as_u16();
            let html = page.into_body().into_string().await.unwrap();
            Report {
                status,
                fuses: html
                    .matches("<button class=\"load\">load 1</button>")
                    .count(),
                is_blown: html.contains("out of order"),
            }
        }

        fn assert_report(
            Report {
                status,
                fuses,
                is_blown,
            }: Report,
        ) -> Result<(), String> {
            if status != 200 || fuses != 4 || is_blown {
                return Err(format!("{status} with {fuses} fuses, blown: {is_blown}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn lab_boundaries_show_fallbacks_everywhere() -> Result<(), String> {
        struct Report {
            texts: Vec<(String, usize)>,
            islands: Vec<usize>,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let mut texts = Vec::new();
            let mut islands = Vec::new();
            for partial in ["false", "true"] {
                let request = client.get("/lab/boundaries");
                let page = request.header("Frosh-Partial", partial).send().await.0;
                texts.push((page.status().to_string(), 0));
                let html = page.into_body().into_string().await.unwrap();
                for text in ["Not in stock", "Ask again", "<i>out of order</i>"] {
                    texts.push((text.to_owned(), html.matches(text).count()));
                }
                islands.push(html.matches("data-frosh-island=\"Counter\"").count());
            }
            Report { texts, islands }
        }

        fn assert_report(Report { texts, islands }: Report) -> Result<(), String> {
            let expected = [
                ("200 OK", 0),
                ("Not in stock", 2),
                ("Ask again", 3),
                ("<i>out of order</i>", 1),
            ]
            .map(|(text, count)| (text.to_owned(), count));
            if texts != [expected.clone(), expected].concat() {
                return Err(format!("the pages hold {texts:?}"));
            }
            // Six with the one in a slot, which the page and its template hold.
            if islands != [6, 6] {
                return Err(format!("the pages have {islands:?} counters"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn lab_head_page_keeps_nodes_to_hydrate() -> Result<(), String> {
        struct Report {
            titles: usize,
            placeholders: usize,
            late_templates: usize,
            stock: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let page = client.get("/lab/head").send().await;
            let html = page.0.into_body().into_string().await.unwrap();
            let stock = client.get("/lab/stock-title").send().await;
            let late_page = client.get("/lab/late-head").send().await;
            let late_html = late_page.0.into_body().into_string().await.unwrap();
            let title = "<title>(0) Inbox</title>";
            let placeholder = format!("<template data-frosh-client-head=\"true\">{title}");
            Report {
                titles: html.matches(title).count(),
                placeholders: html.matches(&placeholder).count(),
                late_templates: late_html.matches("<template data-frosh-").count(),
                stock: stock.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(
            Report {
                titles,
                placeholders,
                late_templates,
                stock,
            }: Report,
        ) -> Result<(), String> {
            if !stock.contains("<!--frosh-island-head--><title>Shoes: unknown</title>") {
                return Err(format!("the fallback is not in the head: {stock}"));
            }
            if (titles, placeholders) != (2, 1) {
                return Err(format!("{titles} titles, {placeholders} placeholders"));
            }
            if late_templates != 1 {
                return Err(format!("{late_templates} templates for one late Head"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:ssr.streaming-late-content/test]
    #[tokio::test]
    async fn late_form_page_streams_two_forms() -> Result<(), String> {
        struct Report {
            shell: String,
            boundary: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            client.get("/lab/late-form/send").send().await;
            let page = client.get("/lab/late-form").send().await;
            let page = page.0.into_body().into_string().await.unwrap();
            let (shell, boundary) = page.split_once("<template id=\"__frosh_r_").unwrap();
            Report {
                shell: shell.to_owned(),
                boundary: boundary.to_owned(),
            }
        }

        fn assert_report(Report { shell, boundary }: Report) -> Result<(), String> {
            let form = "<form data-frosh-island=\"Signup\"";
            for (part, seats) in [(&shell, "0 of 2 seats"), (&boundary, "0 of 3 seats")] {
                if !part.contains(form) || !part.contains(seats) {
                    return Err(format!("no form with {seats} in {part}"));
                }
            }
            for name in ["id=\"__froshIslands\"", "name=\"__froshCleanup\""] {
                if !shell.contains(name) {
                    return Err(format!("{name} has to be there before Frosh: {shell}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[test]
    fn lab_heads_stay_whole_with_a_form() -> Result<(), String> {
        struct Report {
            pages: Vec<String>,
        }

        fn produce() -> Report {
            let pages = ["one", "also", "two", "bare"].map(|name| {
                let page = frosh::island::collect_islands(|| {
                    frosh::render_element(super::head_navigation_page(name))
                });
                frosh::inject_head_into_document(format!("<head></head>{}", page.html), page.head)
            });
            Report {
                pages: pages.to_vec(),
            }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            for page in pages {
                let head = page.split("</head>").next().unwrap_or_default();
                if head.contains("<form") || !page.contains("data-frosh-island=\"HeadForm\"") {
                    return Err(format!("the form is the browser's to add: {page}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[tokio::test]
    async fn lab_heads_tell_pages_from_islands() -> Result<(), String> {
        struct Report {
            page: String,
            partial: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let page = client.get("/lab/heads/two").send().await;
            let request = client.get("/lab/heads/one").header("Frosh-Partial", "true");
            let partial = request.send().await;
            Report {
                page: page.0.into_body().into_string().await.unwrap(),
                partial: partial.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { page, partial }: Report) -> Result<(), String> {
            if page.matches("href=\"/styles.css\"").count() != 1 {
                return Err(format!("two equal sheets are not one: {page}"));
            }
            if !page.contains("<!--frosh-island-head--><style>:root") {
                return Err(format!("the theme is not marked as an island's: {page}"));
            }
            let (delta, _) = partial.split_once("</template>").unwrap_or_default();
            if !delta.contains("About one") || delta.contains("color-scheme") {
                return Err(format!("not the head of the page alone: {delta}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:security.inserted-html+1/test]
    #[tokio::test]
    async fn notes_copy_what_stands_beside_them() -> Result<(), String> {
        struct Report {
            page: String,
            note: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let page = client.get("/lab/notes/one").send().await;
            let note = frosh::island::collect_islands(|| {
                frosh::render_element(Note(NoteProps {
                    html: "<b>copied</b>".to_owned(),
                    frosh_key: None,
                }))
            });
            Report {
                page: page.0.into_body().into_string().await.unwrap(),
                note: note.html,
            }
        }

        fn assert_report(Report { page, note }: Report) -> Result<(), String> {
            if note.contains("copied") {
                return Err(format!(
                    "the server has the note on the page already: {note}"
                ));
            }
            let (shown, state) = page.split_once("__FROSH_STATE__").unwrap_or_default();
            for copied in [
                "<!--frosh-partial:notes:replace-->",
                "data-frosh-island=\"Counter\" data-frosh-id=\"1\" data-frosh-key=\"count\"",
                "<template data-frosh-slot=\"0\">",
            ] {
                let in_note = format!("{copied:?}")
                    .replace('<', "\\u003c")
                    .replace('>', "\\u003e");
                if !shown.contains(copied) || !state.contains(in_note.trim_matches('"')) {
                    return Err(format!("{copied} is not in both: {page}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:partials.page-head/test]
    #[tokio::test]
    async fn lab_late_navigation_marks_the_head() -> Result<(), String> {
        struct Report {
            page: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let page = client.get("/lab/late-nav").send().await;
            Report {
                page: page.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            let (shell, boundary) = page.split_once("f-client-nav").unwrap_or_default();
            let own = shell.split("<!--frosh-head-->").nth(1);
            let own = own.and_then(|own| own.split("<!--/frosh-head-->").next());
            let own = own.ok_or_else(|| format!("nothing marks the page's head: {shell}"))?;
            if !own.contains("<title>Late</title>") || !own.contains("About late") {
                return Err(format!("only this is marked as the page's: {own}"));
            }
            if boundary.is_empty() || shell.contains("Frosh Default") {
                return Err(format!(
                    "the page is not as the browser test needs it: {page}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn lab_boundaries_wait_in_closed_slots() -> Result<(), String> {
        struct Report {
            waiting: usize,
            in_templates: usize,
            arrived: usize,
            strays: [usize; 2],
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let page = client.get("/lab/late-slots").send().await;
            let html = page.0.into_body().into_string().await.unwrap();
            let count = |text: &str| html.matches(text).count();
            Report {
                waiting: count("<div id=\"__frosh_s_"),
                in_templates: count("\"><div id=\"__frosh_s_"),
                arrived: count("<template id=\"__frosh_r_"),
                strays: [
                    count("<b class=\"stray\">"),
                    count("</template><b class=\"stray\">"),
                ],
            }
        }

        fn assert_report(
            Report {
                waiting,
                in_templates,
                arrived,
                strays,
            }: Report,
        ) -> Result<(), String> {
            if (waiting, in_templates, arrived) != (2, 2, 2) {
                return Err(format!(
                    "{waiting} placeholders, {in_templates} of them in templates, {arrived} arrivals"
                ));
            }
            if strays != [2, 0] {
                return Err(format!("(raw HTML, ends of templates in it): {strays:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:islands.signal-sync+1/test]
    #[tokio::test]
    async fn closed_slots_send_their_signals() -> Result<(), String> {
        struct Report {
            page: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let body = client.get("/lab/pages/one").send().await.0.into_body();
            Report {
                page: body.into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            let shown = page.split("<template").next().unwrap_or_default();
            if shown.contains("Bump (1)") || !page.contains("Bump (1)") {
                return Err(format!(
                    "the slot must be closed, and in a template: {page}"
                ));
            }
            let signals = page.split(r#""signals":{"sig_"#).nth(1);
            if !signals.is_some_and(|signals| signals[16..].starts_with("\":1}")) {
                return Err(format!("the page lacks the closed slot's signal: {page}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
