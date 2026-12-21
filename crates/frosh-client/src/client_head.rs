use std::collections::HashMap;

use frosh_core::head::{
    HeadElement, compute_head_dedup_key, deduplicate_head_elements, split_head_elements,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeadMutation {
    Replace { key: String, html: String },
    Append { html: String },
}

// [spec:frosh:req:islands.client-head]
pub fn plan_head_mutations(existing_head_html: &str, incoming_html: &str) -> Vec<HeadMutation> {
    let existing = split_head_elements(existing_head_html);
    let mut existing_keys: HashMap<String, usize> = HashMap::new();
    for (idx, elem) in existing.iter().enumerate() {
        if let Some(key) = &elem.dedup_key {
            existing_keys.insert(key.clone(), idx);
        }
    }

    let incoming = deduplicate_head_elements(split_head_elements(incoming_html));
    let mut mutations = Vec::with_capacity(incoming.len());
    for elem in incoming {
        if let Some(key) = elem.dedup_key {
            match existing_keys.entry(key.clone()) {
                std::collections::hash_map::Entry::Occupied(_) => {
                    mutations.push(HeadMutation::Replace {
                        key,
                        html: elem.raw,
                    });
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(usize::MAX);
                    mutations.push(HeadMutation::Append { html: elem.raw });
                }
            }
        } else {
            mutations.push(HeadMutation::Append { html: elem.raw });
        }
    }
    mutations
}

pub fn apply_head_mutations_html(existing_head_html: &str, incoming_html: &str) -> String {
    let mut elements: Vec<HeadElement> = split_head_elements(existing_head_html);
    let mut key_to_idx: HashMap<String, usize> = HashMap::with_capacity(elements.len());
    for (idx, elem) in elements.iter().enumerate() {
        if let Some(key) = &elem.dedup_key {
            key_to_idx.entry(key.clone()).or_insert(idx);
        }
    }
    let mutations = plan_head_mutations(existing_head_html, incoming_html);
    for mutation in mutations {
        match mutation {
            HeadMutation::Replace { key, html } => {
                if let Some(&idx) = key_to_idx.get(&key) {
                    elements[idx] = HeadElement {
                        dedup_key: Some(key),
                        raw: html,
                    };
                }
            }
            HeadMutation::Append { html } => {
                let dedup_key = compute_head_dedup_key(&html);
                if let Some(key) = &dedup_key {
                    key_to_idx.entry(key.clone()).or_insert(elements.len());
                }
                elements.push(HeadElement {
                    raw: html,
                    dedup_key,
                });
            }
        }
    }
    elements.into_iter().map(|e| e.raw).collect()
}

#[cfg(target_arch = "wasm32")]
pub fn sync_document_head(incoming_html: &str) {
    use wasm_bindgen::JsCast;

    let Some(window) = web_sys::window() else {
        return;
    };
    let Some(document) = window.document() else {
        return;
    };
    let Some(head) = document.head() else {
        return;
    };

    let incoming = deduplicate_head_elements(split_head_elements(incoming_html));
    if incoming.is_empty() {
        return;
    }

    let children = head.children();
    let mut existing_by_key: HashMap<String, web_sys::Element> =
        HashMap::with_capacity(children.length() as usize);
    for idx in 0..children.length() {
        if let Some(child) = children.item(idx) {
            let outer = child.outer_html();
            if let Some(key) = compute_head_dedup_key(&outer) {
                existing_by_key.entry(key).or_insert(child);
            }
        }
    }

    for elem in incoming {
        let Ok(tpl) = document.create_element("template") else {
            continue;
        };
        tpl.set_inner_html(&elem.raw);
        let Ok(template_el) = tpl.dyn_into::<web_sys::HtmlTemplateElement>() else {
            continue;
        };
        let Some(new_node) = template_el.content().first_element_child() else {
            continue;
        };

        if let Some(key) = elem.dedup_key {
            if let Some(existing) = existing_by_key.get(&key) {
                if head.replace_child(&new_node, existing).is_ok() {
                    existing_by_key.insert(key, new_node);
                }
            } else if head.append_child(&new_node).is_ok() {
                existing_by_key.insert(key, new_node);
            }
        } else {
            let _ = head.append_child(&new_node);
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub fn sync_mounted_client_heads() {
    use wasm_bindgen::JsCast;

    let Some(window) = web_sys::window() else {
        return;
    };
    let Some(document) = window.document() else {
        return;
    };
    let Ok(list) = document.query_selector_all("template[data-frosh-client-head]") else {
        return;
    };
    for idx in 0..list.length() {
        if let Some(node) = list.item(idx)
            && let Ok(el) = node.dyn_into::<web_sys::Element>()
        {
            sync_document_head(&el.inner_html());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{HeadMutation, apply_head_mutations_html, plan_head_mutations};

    // [spec:frosh:req:islands.client-head/test]
    #[test]
    fn client_head_applies_same_dedup_rules_at_runtime() {
        let initial = "<title>Initial</title><meta name=\"description\" content=\"old\"><link rel=\"canonical\" href=\"/old\">";
        let incoming = "<title>Updated</title><meta name=\"description\" content=\"new\"><link rel=\"canonical\" href=\"/new\"><meta property=\"og:type\" content=\"article\">";

        let plan = plan_head_mutations(initial, incoming);
        assert_eq!(plan.len(), 4);
        assert!(matches!(&plan[0], HeadMutation::Replace { key, .. } if key == "title"));
        assert!(
            matches!(&plan[1], HeadMutation::Replace { key, .. } if key == "meta:name:description")
        );
        assert!(matches!(&plan[2], HeadMutation::Replace { key, .. } if key == "link:canonical"));
        assert!(matches!(&plan[3], HeadMutation::Append { .. }));

        let merged = apply_head_mutations_html(initial, incoming);
        assert!(merged.contains("<title>Updated</title>"));
        assert!(!merged.contains("<title>Initial</title>"));
        assert!(merged.contains("content=\"new\""));
        assert!(!merged.contains("content=\"old\""));
        assert!(merged.contains("href=\"/new\""));
        assert!(merged.contains("property=\"og:type\""));
    }
}
