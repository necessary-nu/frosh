use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IslandInstance {
    pub id: usize,
    pub name: String,
    pub props: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FroshPageState {
    pub islands: Vec<IslandInstance>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub signals: BTreeMap<String, Value>,
}

impl FroshPageState {
    pub fn is_empty(&self) -> bool {
        self.islands.is_empty() && self.signals.is_empty()
    }
}

pub fn escape_json_for_script(json: &str) -> String {
    json.replace("</", "<\\/")
}

#[cfg(not(target_arch = "wasm32"))]
mod ssr_support {
    use std::cell::RefCell;

    use dioxus::dioxus_core::ComponentFunction;
    use dioxus::prelude::*;
    use serde_json::Value;

    use super::{FroshPageState, IslandInstance, escape_json_for_script};

    struct RenderedIsland {
        id: usize,
        name: String,
        wrapper: Option<String>,
        key: Option<String>,
        html: String,
    }

    #[derive(Default)]
    struct IslandCollector {
        depth: usize,
        next_signal: usize,
        state: FroshPageState,
        rendered: Vec<RenderedIsland>,
    }

    thread_local! {
        static COLLECTOR: RefCell<Option<IslandCollector>> = const { RefCell::new(None) };
    }

    pub struct CollectedRender {
        pub html: String,
        pub state: FroshPageState,
    }

    pub fn next_signal_id() -> String {
        COLLECTOR.with(|cell| {
            let mut borrow = cell.borrow_mut();
            if let Some(collector) = borrow.as_mut() {
                let id = collector.next_signal;
                collector.next_signal += 1;
                format!("sig_{id}")
            } else {
                use std::sync::atomic::{AtomicUsize, Ordering};
                static FALLBACK_ID: AtomicUsize = AtomicUsize::new(0);
                format!("sig_{}", FALLBACK_ID.fetch_add(1, Ordering::Relaxed))
            }
        })
    }

    // [spec:frosh:req:islands.outermost-nesting]
    pub fn is_inside_island() -> bool {
        COLLECTOR.with(|cell| {
            cell.borrow()
                .as_ref()
                .is_some_and(|collector| collector.depth > 0)
        })
    }

    pub fn register_signal_value(id: String, value: Value) {
        COLLECTOR.with(|cell| {
            if let Some(collector) = cell.borrow_mut().as_mut() {
                collector.state.signals.entry(id).or_insert(value);
            }
        });
    }

    // [spec:frosh:req:islands.ssr-boundary]
    pub fn render_island_boundary<P, M>(
        name: &str,
        wrapper: Option<&str>,
        key: Option<String>,
        props_json: Value,
        props: P,
        component: impl ComponentFunction<P, M>,
    ) -> Element
    where
        P: Clone + 'static,
        M: 'static,
    {
        COLLECTOR.with(|cell| {
            if let Some(collector) = cell.borrow_mut().as_mut() {
                collector.depth += 1;
            }
        });

        let mut vdom = VirtualDom::new_with_props(component, props);
        vdom.rebuild_in_place();
        let mut renderer = dioxus_ssr::Renderer::new();
        renderer.pre_render = true;
        let inner_html = renderer.render(&vdom);

        let outcome: Result<usize, String> = COLLECTOR.with(|cell| {
            let mut borrow = cell.borrow_mut();
            if let Some(collector) = borrow.as_mut() {
                collector.depth = collector.depth.saturating_sub(1);
                let id = collector.state.islands.len();
                collector.state.islands.push(IslandInstance {
                    id,
                    name: name.to_owned(),
                    props: props_json,
                    key: key.clone(),
                });
                collector.rendered.push(RenderedIsland {
                    id,
                    name: name.to_owned(),
                    wrapper: wrapper.map(ToOwned::to_owned),
                    key,
                    html: inner_html,
                });
                Ok(id)
            } else {
                Err(inner_html)
            }
        });

        match outcome {
            Ok(id) => rsx! {
                template { "data-frosh-raw-island": "{id}" }
            },
            Err(inner_html) => rsx! {
                div {
                    "data-frosh-island": "{name}",
                    "data-frosh-id": "0",
                    style: "display:contents",
                    dangerous_inner_html: "{inner_html}",
                }
            },
        }
    }

    fn format_wrapper_html(island: &RenderedIsland) -> String {
        let tag = island.wrapper.as_deref().unwrap_or("frosh-island");
        let style_attr = if island.wrapper.is_none() {
            " style=\"display:contents\""
        } else {
            ""
        };
        let key_attr = match &island.key {
            Some(k) if !k.is_empty() => format!(" data-frosh-key=\"{}\"", escape_attr(k)),
            _ => String::new(),
        };
        format!(
            "<{tag} data-frosh-island=\"{name}\" data-frosh-id=\"{id}\"{key_attr}{style_attr}>{html}</{tag}>",
            name = escape_attr(&island.name),
            id = island.id,
            html = island.html,
        )
    }

    fn escape_attr(value: &str) -> String {
        value
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    // [spec:frosh:req:islands.ssr-boundary]
    pub fn collect_islands<F: FnOnce() -> String>(render_fn: F) -> CollectedRender {
        let prev = COLLECTOR.with(|cell| cell.borrow_mut().replace(IslandCollector::default()));
        let mut html = render_fn();
        let collector = COLLECTOR
            .with(|cell| std::mem::replace(&mut *cell.borrow_mut(), prev))
            .unwrap_or_default();

        for island in &collector.rendered {
            let placeholder = format!(
                "<template data-frosh-raw-island=\"{}\"></template>",
                island.id
            );
            let replacement = format_wrapper_html(island);
            html = html.replacen(&placeholder, &replacement, 1);
        }

        CollectedRender {
            html,
            state: collector.state,
        }
    }

    pub fn inject_state_script(html: String, state: &FroshPageState) -> String {
        if state.is_empty() {
            return html;
        }
        let json = serde_json::to_string(state).unwrap_or_else(|_| "{}".to_owned());
        let safe = escape_json_for_script(&json);
        let script =
            format!("<script id=\"__FROSH_STATE__\" type=\"application/json\">{safe}</script>");
        if let Some(pos) = html.rfind("</body>") {
            let mut out = String::with_capacity(html.len() + script.len());
            out.push_str(&html[..pos]);
            out.push_str(&script);
            out.push_str(&html[pos..]);
            out
        } else {
            format!("{html}{script}")
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use ssr_support::{
    CollectedRender, collect_islands, inject_state_script, is_inside_island, next_signal_id,
    register_signal_value, render_island_boundary,
};

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use dioxus::prelude::*;
    use serde_json::json;

    use super::{
        FroshPageState, collect_islands, inject_state_script, is_inside_island,
        register_signal_value, render_island_boundary,
    };

    #[derive(Clone, PartialEq)]
    struct BoxProps {
        label: String,
    }

    fn inner_box(props: BoxProps) -> Element {
        let nested = is_inside_island();
        rsx! { span { "{props.label}:{nested}" } }
    }

    #[test]
    fn collect_islands_injects_wrapper_and_signals_json() {
        let collected = collect_islands(|| {
            register_signal_value("sig_0".to_owned(), json!(99));
            let el = render_island_boundary(
                "Box",
                None,
                Some("k1".to_owned()),
                json!({"label": "hi"}),
                BoxProps {
                    label: "hi".to_owned(),
                },
                inner_box,
            );
            dioxus_ssr::Renderer::new().render_element(el)
        });
        assert!(!is_inside_island());
        assert!(collected.html.contains("data-frosh-island=\"Box\""));
        assert!(collected.html.contains("data-frosh-key=\"k1\""));
        assert!(collected.html.contains("hi:true"));
        let page = inject_state_script(
            format!("<html><body>{}</body></html>", collected.html),
            &collected.state,
        );
        assert!(page.contains("__FROSH_STATE__"));
        assert!(page.contains("\"sig_0\":99"));
        assert_eq!(
            inject_state_script("<p>plain</p>".to_owned(), &FroshPageState::default()),
            "<p>plain</p>"
        );
    }
}
