use std::collections::HashMap;
#[cfg(target_arch = "wasm32")]
use std::rc::Rc;

pub fn is_valid_slot_id(slot_id: &str) -> bool {
    !slot_id.is_empty() && slot_id.bytes().all(|b| b.is_ascii_digit())
}

// [spec:frosh:req:islands.slot-reviver]
pub fn extract_slot_templates(html: &str) -> HashMap<usize, String> {
    let mut map = HashMap::new();
    let prefix = "<template data-frosh-slot=\"";
    let close = "</template>";
    let mut pos = 0;

    while let Some(rel) = html[pos..].find(prefix) {
        let start = pos + rel + prefix.len();
        let Some(quote_rel) = html[start..].find("\">") else {
            break;
        };
        let id_str = &html[start..start + quote_rel];
        let inner_start = start + quote_rel + 2;
        let Some(end_rel) = html[inner_start..].find(close) else {
            break;
        };
        if is_valid_slot_id(id_str)
            && let Ok(id) = id_str.parse::<usize>()
        {
            map.insert(id, html[inner_start..inner_start + end_rel].to_owned());
        }
        pos = inner_start + end_rel + close.len();
    }
    map
}

#[cfg(target_arch = "wasm32")]
pub fn detach_slot_targets(root: &web_sys::Element) -> bool {
    use wasm_bindgen::JsCast;

    let Ok(targets) = root.query_selector_all("[data-frosh-slot-target]") else {
        return false;
    };
    let mut found = false;
    for idx in 0..targets.length() {
        if let Some(node) = targets.item(idx)
            && let Ok(target) = node.dyn_into::<web_sys::Element>()
            && target.get_attribute("data-frosh-slot-revived").as_deref() != Some("1")
        {
            target.set_inner_html("");
            found = true;
        }
    }
    found
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
function stop_slot_event(ev) {
    ev.stopPropagation();
}

export function isolate_slot_events(target) {
    if (!target || target.__froshSlotIsolated) return;
    target.__froshSlotIsolated = true;
    for (const event_name of ["click", "input", "change", "submit"]) {
        target.addEventListener(event_name, stop_slot_event);
    }
}
"#)]
extern "C" {
    fn isolate_slot_events(target: &web_sys::Element);
}

#[cfg(target_arch = "wasm32")]
pub fn revive_slots_in_element(
    root: &web_sys::Element,
    registry: &crate::registry::IslandRegistry,
    state: &frosh_core::island::FroshPageState,
) -> Result<usize, String> {
    revive_slots_in_element_rc(root, registry, &Rc::new(state.clone()))
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn revive_slots_in_element_rc(
    root: &web_sys::Element,
    registry: &crate::registry::IslandRegistry,
    state: &Rc<frosh_core::island::FroshPageState>,
) -> Result<usize, String> {
    use wasm_bindgen::JsCast;

    let Some(window) = web_sys::window() else {
        return Ok(0);
    };
    let Some(document) = window.document() else {
        return Ok(0);
    };
    let Ok(targets) = root.query_selector_all("[data-frosh-slot-target]") else {
        return Ok(0);
    };

    let mut hydrated_nested = 0usize;
    for idx in 0..targets.length() {
        let Some(node) = targets.item(idx) else {
            continue;
        };
        let Ok(target) = node.dyn_into::<web_sys::Element>() else {
            continue;
        };
        if target.get_attribute("data-frosh-slot-revived").as_deref() == Some("1") {
            continue;
        }
        let Some(slot_id) = target.get_attribute("data-frosh-slot-target") else {
            continue;
        };
        if !is_valid_slot_id(&slot_id) {
            continue;
        }
        let selector = format!("template[data-frosh-slot=\"{slot_id}\"]");
        if target.child_element_count() == 0
            && let Ok(Some(tpl_el)) = document.query_selector(&selector)
            && let Ok(tpl) = tpl_el.dyn_into::<web_sys::HtmlTemplateElement>()
            && let Ok(cloned) = tpl.content().clone_node_with_deep(true)
        {
            let _ = target.append_child(&cloned);
        }
        let _ = target.set_attribute("data-frosh-slot-revived", "1");
        isolate_slot_events(&target);
        let target_node: web_sys::Node = target.into();
        hydrated_nested += registry.hydrate_in_root_rc(&target_node, state)?;
    }

    Ok(hydrated_nested)
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use super::extract_slot_templates;

    // [spec:frosh:req:islands.slot-reviver/test]
    #[test]
    fn slot_reviver_extracts_templates_with_nested_islands() {
        let html = concat!(
            "<frosh-island data-frosh-island=\"Shell\" data-frosh-id=\"1\">",
            "<div data-frosh-slot-target=\"0\">",
            "<frosh-island data-frosh-island=\"Inner\" data-frosh-id=\"0\"></frosh-island>",
            "</div></frosh-island>",
            "<template data-frosh-slot=\"0\">",
            "<frosh-island data-frosh-island=\"Inner\" data-frosh-id=\"0\"></frosh-island>",
            "</template>"
        );
        let templates = extract_slot_templates(html);
        assert_eq!(templates.len(), 1);
        assert!(templates[&0].contains("data-frosh-island=\"Inner\""));
    }

    #[test]
    fn slot_reviver_handles_multiple_and_malformed_templates() {
        let html = concat!(
            "<template data-frosh-slot=\"0\"><p>a</p></template>",
            "<template data-frosh-slot=\"bad\">skip</template>",
            "<template data-frosh-slot=\"2\"><span>b</span></template>"
        );
        let templates = extract_slot_templates(html);
        assert_eq!(templates.len(), 2);
        assert_eq!(templates[&0], "<p>a</p>");
        assert_eq!(templates[&2], "<span>b</span>");
        assert!(extract_slot_templates("<template data-frosh-slot=\"1\">unclosed").is_empty());
    }

    #[test]
    fn slot_reviver_rejects_non_numeric_slot_ids() -> Result<(), String> {
        struct Report {
            numeric_valid: bool,
            empty_valid: bool,
            injected_valid: bool,
            extracted_len: usize,
        }

        fn produce() -> Report {
            let extracted = super::extract_slot_templates(
                "<template data-frosh-slot=\"0\"><p>ok</p></template>\
                 <template data-frosh-slot=\"+1\"><p>bad</p></template>",
            );
            Report {
                numeric_valid: super::is_valid_slot_id("42"),
                empty_valid: super::is_valid_slot_id(""),
                injected_valid: super::is_valid_slot_id("0\"],script[src"),
                extracted_len: extracted.len(),
            }
        }

        fn assert_report(
            Report {
                numeric_valid,
                empty_valid,
                injected_valid,
                extracted_len,
            }: Report,
        ) -> Result<(), String> {
            if !numeric_valid {
                return Err("numeric slot id should be valid".to_owned());
            }
            if empty_valid || injected_valid {
                return Err("non-numeric or selector-injecting slot id must be rejected".to_owned());
            }
            if extracted_len != 1 {
                return Err(format!(
                    "expected 1 valid extracted slot, got {extracted_len}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }
}

#[cfg(all(test, target_arch = "wasm32"))]
mod wasm_tests {
    use std::rc::Rc;

    use super::{is_valid_slot_id, revive_slots_in_element_rc};

    #[test]
    fn revive_slots_ignores_invalid_slot_ids() -> Result<(), String> {
        struct Report {
            invalid_rejected: bool,
            revived_count: usize,
        }

        fn produce() -> Report {
            let invalid_rejected = !is_valid_slot_id("0\"],script");
            let revived_count = web_sys::window()
                .and_then(|w| w.document())
                .and_then(|d| d.create_element("div").ok())
                .and_then(|el| {
                    let _ = el.set_attribute("data-frosh-slot-target", "0\"],script");
                    let reg = crate::registry::IslandRegistry::default();
                    let state = Rc::new(frosh_core::island::FroshPageState::default());
                    revive_slots_in_element_rc(&el, &reg, &state).ok()
                })
                .unwrap_or(0);
            Report {
                invalid_rejected,
                revived_count,
            }
        }

        fn assert_report(
            Report {
                invalid_rejected,
                revived_count,
            }: Report,
        ) -> Result<(), String> {
            if !invalid_rejected {
                return Err("malformed slot id must be rejected".to_owned());
            }
            if revived_count != 0 {
                return Err(format!("expected 0 revived slots, got {revived_count}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
