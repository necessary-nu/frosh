use frosh_core::ClientState;

use super::partials::update_active_links_in;
use crate::dom::{NodeId, TestDocument};
use crate::islands::IslandRuntime;
use crate::islands::runtime::parse_client_state;
use crate::islands::slot_host::ResponseSource;

const SHELL_HEAD_PREFIX: &str = "window.__froshShellHead=";
const HYDRATE_ROOT_PREFIX: &str = "frosh_hydrate_root(document,";

/// Scans `<script type="module">` tags in `doc` for Frosh's shell head payload.
pub(crate) fn extract_shell_head_from_doc(doc: &TestDocument) -> Option<String> {
    let scripts = doc.query_all("script[type=\"module\"]").ok()?;
    for script in scripts {
        let text = doc.text_content(script);
        if let Some(html) = extract_js_string_after(&text, SHELL_HEAD_PREFIX) {
            return Some(html);
        }
    }
    None
}

/// Applies one streamed SSR suspense chunk to `doc` and `runtime`, swapping
/// `<template id="__frosh_r_*">` payloads into every matching `#__frosh_s_*`
/// placeholder (in both the live DOM and `<template data-frosh-slot>` contents),
/// extracting late `window.__froshShellHead` / `frosh_hydrate_root(...)` state,
/// and hydrating any newly arrived islands.
///
/// Returns `Ok(true)` if the chunk carried a suspense swap or boundary state,
/// or `Ok(false)` for trailing structural chunks such as `</body></html>`.
// [spec:frosh:req:testing.streaming]
pub(crate) fn apply_stream_chunk(
    doc: &TestDocument,
    runtime: &mut IslandRuntime,
    chunk: &str,
    current_path: &str,
    shell_head: &mut Option<String>,
) -> Result<bool, String> {
    let trimmed = chunk.trim();
    if trimmed.is_empty() || trimmed == "</body></html>" || trimmed == "</html>" {
        return Ok(false);
    }

    let nodes = doc.parse_fragment("body", trimmed);
    let mut applied = false;
    let mut boundary_state = ClientState::default();

    for node in nodes {
        let Some(tag) = doc.tag_name(node) else {
            continue;
        };
        if tag == "template"
            && let Some(id) = doc.attr(node, "id")
            && let Some(name) = id.strip_prefix("__frosh_r_")
            && let Some(contents) = doc.template_contents(node)
        {
            doc.mark_own_tree(contents);
            let placeholder_id = format!("__frosh_s_{name}");
            let root = doc.document_node();
            swap_boundary_in_root(doc, runtime, root, &placeholder_id, contents);
            applied = true;
        } else if tag == "script" {
            let text = doc.text_content(node);
            if let Some(html) = extract_js_string_after(&text, SHELL_HEAD_PREFIX) {
                runtime.set_shell_head(&html);
                *shell_head = Some(html);
                applied = true;
            }
            if let Some(raw_state) = extract_js_string_after(&text, HYDRATE_ROOT_PREFIX) {
                let parsed = parse_client_state(&raw_state)?;
                boundary_state.islands.extend(parsed.islands);
                boundary_state.js_islands.extend(parsed.js_islands);
                for (k, v) in parsed.signals {
                    boundary_state.signals.entry(k).or_insert(v);
                }
                applied = true;
            }
        }
    }

    if applied {
        let root = doc.document_node();
        let slots = ResponseSource::collect_templates(doc, root);
        runtime.hydrate_stream_boundary(boundary_state, slots);
        update_active_links_in(doc, root, current_path);
    }

    Ok(applied)
}

fn swap_boundary_in_root(
    doc: &TestDocument,
    runtime: &mut IslandRuntime,
    root: NodeId,
    placeholder_id: &str,
    template_content: NodeId,
) {
    let mut matches = Vec::new();
    let mut slot_templates = Vec::new();
    collect_swap_targets(doc, root, placeholder_id, &mut matches, &mut slot_templates);

    for placeholder in matches {
        runtime.unmount_in(placeholder, true);
        let clones: Vec<NodeId> = doc
            .children(template_content)
            .into_iter()
            .map(|child| doc.clone_subtree(child))
            .collect();
        doc.replace_with(placeholder, &clones);
    }

    for tpl in slot_templates {
        if let Some(contents) = doc.template_contents(tpl) {
            swap_boundary_in_root(doc, runtime, contents, placeholder_id, template_content);
        }
    }
}

fn collect_swap_targets(
    doc: &TestDocument,
    node: NodeId,
    placeholder_id: &str,
    matches: &mut Vec<NodeId>,
    slot_templates: &mut Vec<NodeId>,
) {
    for child in doc.children(node) {
        if let Some(tag) = doc.tag_name(child) {
            if doc.attr(child, "id").as_deref() == Some(placeholder_id) {
                matches.push(child);
                continue;
            }
            if tag == "template" && doc.attr(child, "data-frosh-slot").is_some() {
                slot_templates.push(child);
            }
        }
        collect_swap_targets(doc, child, placeholder_id, matches, slot_templates);
    }
}

/// Extracts and JSON-decodes a double-quoted JS string literal immediately
/// following `prefix` inside `script`.
pub(crate) fn extract_js_string_after(script: &str, prefix: &str) -> Option<String> {
    let start = script.find(prefix)? + prefix.len();
    let rest = script[start..].trim_start();
    if !rest.starts_with('"') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => {
                let literal = &rest[..=i];
                return serde_json::from_str::<String>(literal).ok();
            }
            _ => i += 1,
        }
    }
    None
}
