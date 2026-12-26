mod client_state;
pub mod document;
#[cfg(not(target_arch = "wasm32"))]
mod error_boundary;
pub mod head;
pub mod html_scan;
pub mod island;
#[cfg(not(target_arch = "wasm32"))]
mod island_html;
pub mod js_island;
pub mod json;
pub mod lifecycle;
#[cfg(not(target_arch = "wasm32"))]
pub mod markers;
pub mod page_events;
pub mod partial;
pub mod signal;
pub mod signal_hub;
mod signal_id;
pub mod signal_ref;
pub mod slot;

pub use client_state::{ClientIsland, ClientState};
use dioxus::prelude::*;
pub use document::Document;
pub use head::{
    Head, HeadElement, compute_head_dedup_key, deduplicate_head_elements,
    inject_head_into_document, split_head_elements,
};
pub use island::JsIslandInstance;
pub use js_island::JsIsland;
pub use lifecycle::IslandLifecycle;
pub use page_events::{PageEvent, use_document_event, use_window_event};
pub use partial::{Partial, PartialMode, PartialRegion, parse_partial_regions};
pub use serde;
pub use serde_json;
pub use signal::{Each, If, IslandSignal};
#[cfg(not(target_arch = "wasm32"))]
pub use signal_hub::{PageSignals, with_live_signals};
pub use signal_hub::{
    SignalHold, read_hub_signal, replace_signals_from_state, restore_signals,
    seed_signals_from_state, set_external_signal_notifier, subscribe_hub_signal,
    subscribe_hub_signal_with_id, unsubscribe_hub_signal, with_live_values, write_hub_signal,
    write_hub_signal_from_external,
};
pub use slot::{Slot, SlotView};

// [spec:frosh:def:islands.is-browser]
pub const IS_BROWSER: bool = cfg!(target_arch = "wasm32");

// [spec:frosh:req:security.csrf+4]
#[component]
pub fn CsrfInput(
    token: String,
    #[props(default = "_frosh_csrf".to_owned())] name: String,
) -> Element {
    rsx! {
        input {
            r#type: "hidden",
            name: "{name}",
            value: "{token}",
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::island::{FroshPageState, escape_json_for_script};
    use super::{CsrfInput, IS_BROWSER};
    use dioxus::prelude::*;

    // [spec:frosh:def:islands.is-browser/test]
    #[test]
    fn is_browser_false_on_native_target() {
        const { assert!(!IS_BROWSER) };
    }

    // [spec:frosh:req:security.csrf+4/test]
    #[test]
    fn csrf_input_props_preserve_token_and_name() {
        let html = dioxus_ssr::render_element(rsx! { CsrfInput { token: "abc123" } });
        assert!(html.contains(r#"name="_frosh_csrf""#), "{html}");
        assert!(html.contains(r#"value="abc123""#), "{html}");
    }

    #[test]
    fn state_script_escapes_closing_script_tag() {
        let escaped = escape_json_for_script("{\"x\":\"</script>\"}");
        assert!(!escaped.contains("</script>"));
        assert!(FroshPageState::default().is_empty());
    }
}
