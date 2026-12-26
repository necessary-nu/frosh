use keyboard_types::{Code, Key, Modifiers, NamedKey};
use url::Url;

use super::http::HttpResponse;
use crate::dom::events::HeadlessKeyboardData;
use crate::dom::{NodeId, TestDocument};

pub(crate) fn compute_landing_url(
    resp: &HttpResponse,
    target_url: &Url,
    used_f_partial: bool,
    method: &str,
) -> Url {
    let answers_form = resp.header("frosh-method").is_some();
    if used_f_partial && method != "POST" {
        return target_url.clone();
    }
    if !resp.redirected || (used_f_partial && answers_form) {
        return target_url.clone();
    }
    let mut landed = resp.final_url.clone();
    landed.set_fragment(target_url.fragment());
    landed
}

pub(crate) fn is_client_nav_enabled(doc: &TestDocument, node: NodeId) -> bool {
    for ancestor in doc.ancestors(node) {
        if let Some(val) = doc.attr(ancestor, "f-client-nav") {
            return !val.eq_ignore_ascii_case("false");
        }
    }
    false
}

pub(crate) fn find_ancestor_tag(doc: &TestDocument, node: NodeId, tag: &str) -> Option<NodeId> {
    doc.ancestors(node)
        .into_iter()
        .find(|&id| doc.tag_name(id).as_deref() == Some(tag))
}

pub(crate) fn find_submit_control(doc: &TestDocument, node: NodeId) -> Option<NodeId> {
    for anc in doc.ancestors(node) {
        let Some(tag) = doc.tag_name(anc) else {
            continue;
        };
        if tag == "button" {
            let ty = doc
                .attr(anc, "type")
                .unwrap_or_else(|| "submit".to_owned())
                .to_ascii_lowercase();
            if ty == "submit" || ty.is_empty() {
                return Some(anc);
            }
            return None;
        }
        if tag == "input" {
            let ty = doc
                .attr(anc, "type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            if ty == "submit" {
                return Some(anc);
            }
            return None;
        }
    }
    None
}

pub(crate) fn collect_form_fields(
    doc: &TestDocument,
    form: NodeId,
    submitter: Option<NodeId>,
) -> Vec<(String, String)> {
    let mut fields = Vec::new();
    let Ok(controls) = doc.query_all_from(form, "input, textarea, select") else {
        return fields;
    };
    for control in controls {
        if doc.attr(control, "disabled").is_some_and(|v| v != "false") {
            continue;
        }
        let Some(name) = doc.attr(control, "name").filter(|n| !n.is_empty()) else {
            continue;
        };
        let tag = doc.tag_name(control).unwrap_or_default();
        if tag == "input" {
            let ty = doc
                .attr(control, "type")
                .unwrap_or_else(|| "text".to_owned())
                .to_ascii_lowercase();
            if matches!(ty.as_str(), "submit" | "button" | "reset" | "image") {
                continue;
            }
            if matches!(ty.as_str(), "checkbox" | "radio") {
                if doc.is_checked(control) {
                    let val = doc.value(control);
                    fields.push((name, if val.is_empty() { "on".to_owned() } else { val }));
                }
                continue;
            }
        }
        fields.push((name, doc.value(control)));
    }

    if let Some(sub) = submitter
        && let Some(name) = doc.attr(sub, "name").filter(|n| !n.is_empty())
    {
        fields.push((name, doc.value(sub)));
    }
    fields
}

pub(crate) fn keyboard_data_from_str(key: &str) -> HeadlessKeyboardData {
    let (parsed_key, code) = match key {
        "Enter" => (Key::Named(NamedKey::Enter), Code::Enter),
        "Escape" => (Key::Named(NamedKey::Escape), Code::Escape),
        "Tab" => (Key::Named(NamedKey::Tab), Code::Tab),
        "Backspace" => (Key::Named(NamedKey::Backspace), Code::Backspace),
        "ArrowUp" => (Key::Named(NamedKey::ArrowUp), Code::ArrowUp),
        "ArrowDown" => (Key::Named(NamedKey::ArrowDown), Code::ArrowDown),
        "ArrowLeft" => (Key::Named(NamedKey::ArrowLeft), Code::ArrowLeft),
        "ArrowRight" => (Key::Named(NamedKey::ArrowRight), Code::ArrowRight),
        " " | "Space" => (Key::Character(" ".to_owned()), Code::Space),
        other => (Key::Character(other.to_owned()), Code::Unidentified),
    };
    HeadlessKeyboardData {
        key: parsed_key,
        code,
        modifiers: Modifiers::empty(),
        ..Default::default()
    }
}
