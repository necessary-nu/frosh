//! Pages that put islands through less common shapes for the browser tests.

use frosh::prelude::*;
use frosh::serde_json::json;

use crate::app::AppState;
use crate::islands::slots::{Disclosure, SearchBox, SelectableCard, Tabs};
use crate::islands::{Counter, SignalDisplay, SignalTrigger, SlotShell};

pub fn add_lab_routes(app: App<AppState>) -> App<AppState> {
    let assets = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/assets");
    app.with(static_files(assets))
        .get("/lab/slots", |ctx| async move { ctx.render(slots_page()) })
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

    #[tokio::test]
    async fn every_lab_slot_has_its_own_template() -> Result<(), String> {
        struct Report {
            shown: BTreeSet<String>,
            templates: Vec<String>,
            nested_texts: Vec<usize>,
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
            }
        }

        fn assert_report(
            Report {
                shown,
                templates,
                nested_texts,
            }: Report,
        ) -> Result<(), String> {
            let unique: BTreeSet<_> = templates.iter().cloned().collect();
            if unique.len() != templates.len() || !shown.is_subset(&unique) {
                return Err(format!("slots {shown:?} with templates {templates:?}"));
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
}
