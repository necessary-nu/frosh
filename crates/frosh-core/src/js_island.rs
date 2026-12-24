use dioxus::prelude::*;
use serde_json::Value;

// [spec:frosh:req:islands.js-island]
// [spec:frosh:req:islands.js-in-rust]
#[component]
pub fn JsIsland(
    module: String,
    #[props(default)] export: Option<String>,
    #[props(default = Value::Object(Default::default()))] props: Value,
    #[props(default)] wrapper: Option<String>,
    #[props(default)] island_key: Option<String>,
    #[props(default)] ssr_html: Option<String>,
    #[props(default)] children: Element,
) -> Element {
    #[cfg(not(target_arch = "wasm32"))]
    {
        assert!(!crate::island::is_inside_island(), "{}", nested(&module));
        let (inner_html, has_ssr) = match ssr_html {
            Some(html) => (html, true),
            None => match crate::island::render_children(children) {
                (html, None) => (html, false),
                (_, Some(error)) => return Err(error.into()),
            },
        };
        crate::island::render_js_island_boundary(
            &module, export, wrapper, island_key, props, inner_html, has_ssr,
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (export, props, wrapper, island_key, ssr_html, children);
        panic!("{}", nested(&module));
    }
}

fn nested(module: &str) -> String {
    format!(
        "a Rust island cannot render JsIsland {{ module: \"{module}\" }}. \
         Give the island a Slot that holds the JsIsland instead."
    )
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use dioxus::prelude::*;
    use serde::Serialize;
    use serde_json::json;

    use crate::island::{
        CollectedRender, collect_islands, inject_state_script, render_island_boundary,
        render_js_island_boundary,
    };
    use crate::js_island::{JsIsland, JsIslandProps};
    use crate::signal::IslandSignal;

    // [spec:frosh:req:islands.js-island/test]
    #[test]
    fn js_island_renders_boundary_ssr_and_state() {
        let collected = collect_islands(|| {
            let shared = IslandSignal::named("theme", "dark".to_owned());
            dioxus_ssr::render_element(rsx! {
                div {
                    JsIsland {
                        module: "KeyboardPicker",
                        export: Some("default".to_owned()),
                        props: json!({ "kbd": "sme", "theme": shared }),
                        island_key: Some("kbd-sme".to_owned()),
                        ssr_html: Some("<div class=\"kbd-ssr\">Ready</div>".to_owned()),
                    }
                    JsIsland {
                        module: "Chart",
                        wrapper: Some("section".to_owned()),
                        props: json!({ "series": [1, 2, 3] }),
                        p { "Loading chart..." }
                    }
                }
            })
        });

        assert_eq!(collected.state.islands.len(), 0);
        assert_eq!(collected.state.js_islands.len(), 2);

        let kbd = collected
            .state
            .js_islands
            .iter()
            .find(|i| i.module == "KeyboardPicker")
            .expect("KeyboardPicker instance");
        let chart = collected
            .state
            .js_islands
            .iter()
            .find(|i| i.module == "Chart")
            .expect("Chart instance");

        assert!(collected.html.contains(&format!(
            "<frosh-js-island data-frosh-js-island=\"KeyboardPicker\" data-frosh-js-id=\"{}\" data-frosh-js-export=\"default\" data-frosh-js-ssr=\"true\" data-frosh-key=\"kbd-sme\" style=\"display:contents\"><div class=\"kbd-ssr\">Ready</div></frosh-js-island>",
            kbd.id
        )));
        assert!(collected.html.contains(&format!(
            "<section data-frosh-js-island=\"Chart\" data-frosh-js-id=\"{}\"><p>Loading chart...</p></section>",
            chart.id
        )));
        assert_eq!(kbd.props["theme"]["$frosh_signal"], "theme");
        assert_eq!(collected.state.signals.get("theme"), Some(&json!("dark")));

        let with_state = inject_state_script(collected.html, &collected.state);
        assert!(with_state.contains("\"js_islands\""));
        assert!(with_state.contains("\"KeyboardPicker\""));
    }

    // [spec:frosh:req:islands.signal-sync+1/test]
    #[test]
    fn signals_reach_the_page_state_from_any_props() -> Result<(), String> {
        struct Report {
            signals: serde_json::Value,
            props: serde_json::Value,
        }

        fn js_island(props: serde_json::Value) -> Element {
            render_js_island_boundary("Tasks", None, None, None, props, String::new(), false)
        }

        fn produce() -> Report {
            let done = IslandSignal::named("done", true);
            let tasks = IslandSignal::named("tasks", vec![done]);
            let solo = IslandSignal::named("solo", 42);
            // Built before the render that collects islands, as `rsx!` does it.
            let tasks = tasks.serialize(serde_json::value::Serializer).unwrap();
            let first = json!({ "tasks": tasks, "limits": [solo] });
            let second = json!({ "solo": solo });
            let collected = collect_islands(|| {
                let js = js_island(first);
                let rust = render_island_boundary("Solo", None, None, second, (), |_: ()| rsx! {});
                dioxus_ssr::render_element(rsx! { {js} {rust} })
            });
            let state = collected.state;
            Report {
                signals: json!(state.signals),
                props: json!([state.js_islands[0].props, state.islands[0].props]),
            }
        }

        fn assert_report(Report { signals, props }: Report) -> Result<(), String> {
            let done = json!({ "$frosh_signal": "done" });
            if signals != json!({ "done": true, "tasks": [done], "solo": 42 }) {
                return Err(format!("the page state lacks signal values: {signals}"));
            }
            let tasks = json!({ "$frosh_signal": "tasks" });
            let solo = json!({ "$frosh_signal": "solo" });
            if props != json!([{ "tasks": tasks, "limits": [solo] }, { "solo": solo }]) {
                return Err(format!("a value must be sent only once: {props}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.wrapper-names/test]
    #[test]
    fn unusable_wrappers_give_way_to_the_default() -> Result<(), String> {
        const UNUSABLE: [&str; 5] = [
            "div onclick=alert(1)",
            "p><img src=x onerror=alert(1)",
            "script",
            "Section",
            "",
        ];

        struct Report {
            islands: Vec<(&'static str, String)>,
        }

        fn rust_island(label: String) -> Element {
            rsx! { "{label}" }
        }

        fn produce() -> Report {
            let islands = UNUSABLE
                .into_iter()
                .chain(["section", "my-box"])
                .map(|name| {
                    let rendered = collect_islands(|| {
                        let rust = crate::island::render_island_boundary(
                            "Rust",
                            Some(name),
                            None,
                            json!({}),
                            "r".to_owned(),
                            rust_island,
                        );
                        dioxus_ssr::render_element(rsx! {
                            JsIsland { module: "Js", wrapper: name.to_owned(), "j" }
                            {rust}
                        })
                    });
                    (name, rendered.html)
                })
                .collect();
            Report { islands }
        }

        fn assert_report(Report { islands }: Report) -> Result<(), String> {
            for (name, html) in islands {
                let (js, rust, style) = if UNUSABLE.contains(&name) {
                    let style = " style=\"display:contents\"";
                    ("frosh-js-island", "frosh-island", style)
                } else {
                    (name, name, "")
                };
                let expected = format!(
                    "<{js} data-frosh-js-island=\"Js\" data-frosh-js-id=\"0\"{style}>j</{js}>\
                     <{rust} data-frosh-island=\"Rust\" data-frosh-id=\"0\"{style}>r</{rust}>"
                );
                if html != expected {
                    return Err(format!("wrapper {name:?}: expected {expected}, got {html}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.js-in-rust/test]
    #[test]
    fn rust_islands_reject_js_islands_and_take_slots() -> Result<(), String> {
        struct Report {
            nested: Vec<String>,
            nested_html: String,
            in_slot: Vec<String>,
        }

        fn page(content: fn() -> Element) -> CollectedRender {
            collect_islands(|| {
                let island = render_island_boundary("Host", None, None, json!({}), (), content);
                dioxus_ssr::render_element(rsx! { {island} p { "after" } })
            })
        }

        fn produce() -> Report {
            fn direct() -> Element {
                JsIsland(JsIslandProps {
                    module: "Chart".to_owned(),
                    export: None,
                    props: json!({}),
                    wrapper: None,
                    island_key: None,
                    ssr_html: None,
                    children: rsx! {},
                })
            }
            fn through_slot() -> Element {
                let slot = crate::Slot::from_element(rsx! { JsIsland { module: "Chart" } });
                rsx! { crate::SlotView { slot } }
            }
            let modules = |page: &CollectedRender| -> Vec<String> {
                let islands = page.state.js_islands.iter();
                islands.map(|island| island.module.clone()).collect()
            };
            let nested = page(direct);
            Report {
                nested: modules(&nested),
                nested_html: nested.html,
                in_slot: modules(&page(through_slot)),
            }
        }

        fn assert_report(
            Report {
                nested,
                nested_html,
                in_slot,
            }: Report,
        ) -> Result<(), String> {
            if !nested.is_empty() || nested_html.contains("data-frosh-marker") {
                return Err(format!("{nested:?} left a placeholder: {nested_html}"));
            }
            if !nested_html.ends_with("<p>after</p>") {
                return Err(format!("the rest of the page is gone: {nested_html}"));
            }
            if in_slot != ["Chart"] {
                return Err(format!("a slot should carry the JS island: {in_slot:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
