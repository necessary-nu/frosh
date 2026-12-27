use keyboard_types::{Code, Key, Modifiers, NamedKey};
use url::Url;

use super::http::HttpResponse;
use crate::dom::events::HeadlessKeyboardData;
use crate::dom::{NodeId, TestDocument, TestFile};

pub(crate) enum FormPart {
    Text { name: String, value: String },
    File { name: String, file: TestFile },
}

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

pub(crate) fn collect_form_parts(
    doc: &TestDocument,
    form: NodeId,
    submitter: Option<NodeId>,
) -> Vec<FormPart> {
    let mut parts = Vec::new();
    let Ok(controls) = doc.query_all_from(form, "input, textarea, select") else {
        return parts;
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
                    parts.push(FormPart::Text {
                        name,
                        value: if val.is_empty() { "on".to_owned() } else { val },
                    });
                }
                continue;
            }
            if ty == "file" {
                let files = doc.files(control);
                if files.is_empty() {
                    parts.push(FormPart::File {
                        name,
                        file: TestFile::new("", "application/octet-stream", Vec::new()),
                    });
                } else {
                    for file in files {
                        parts.push(FormPart::File {
                            name: name.clone(),
                            file,
                        });
                    }
                }
                continue;
            }
        }
        parts.push(FormPart::Text {
            name,
            value: doc.value(control),
        });
    }

    if let Some(sub) = submitter
        && let Some(name) = doc.attr(sub, "name").filter(|n| !n.is_empty())
    {
        parts.push(FormPart::Text {
            name,
            value: doc.value(sub),
        });
    }
    parts
}

pub(crate) fn collect_form_fields(
    doc: &TestDocument,
    form: NodeId,
    submitter: Option<NodeId>,
) -> Vec<(String, String)> {
    collect_form_parts(doc, form, submitter)
        .into_iter()
        .map(|part| match part {
            FormPart::Text { name, value } => (name, value),
            FormPart::File { name, file } => (name, file.name),
        })
        .collect()
}

pub(crate) fn keyboard_data_from_str(key: &str) -> HeadlessKeyboardData {
    let (parsed_key, code) = match key {
        "Enter" => (Key::Named(NamedKey::Enter), Code::Enter),
        "Escape" => (Key::Named(NamedKey::Escape), Code::Escape),
        "Tab" => (Key::Named(NamedKey::Tab), Code::Tab),
        "Backspace" => (Key::Named(NamedKey::Backspace), Code::Backspace),
        "Delete" => (Key::Named(NamedKey::Delete), Code::Delete),
        "Home" => (Key::Named(NamedKey::Home), Code::Home),
        "End" => (Key::Named(NamedKey::End), Code::End),
        "PageUp" => (Key::Named(NamedKey::PageUp), Code::PageUp),
        "PageDown" => (Key::Named(NamedKey::PageDown), Code::PageDown),
        "ArrowUp" => (Key::Named(NamedKey::ArrowUp), Code::ArrowUp),
        "ArrowDown" => (Key::Named(NamedKey::ArrowDown), Code::ArrowDown),
        "ArrowLeft" => (Key::Named(NamedKey::ArrowLeft), Code::ArrowLeft),
        "ArrowRight" => (Key::Named(NamedKey::ArrowRight), Code::ArrowRight),
        "F1" => (Key::Named(NamedKey::F1), Code::F1),
        "F2" => (Key::Named(NamedKey::F2), Code::F2),
        "F3" => (Key::Named(NamedKey::F3), Code::F3),
        "F4" => (Key::Named(NamedKey::F4), Code::F4),
        "F5" => (Key::Named(NamedKey::F5), Code::F5),
        "F6" => (Key::Named(NamedKey::F6), Code::F6),
        "F7" => (Key::Named(NamedKey::F7), Code::F7),
        "F8" => (Key::Named(NamedKey::F8), Code::F8),
        "F9" => (Key::Named(NamedKey::F9), Code::F9),
        "F10" => (Key::Named(NamedKey::F10), Code::F10),
        "F11" => (Key::Named(NamedKey::F11), Code::F11),
        "F12" => (Key::Named(NamedKey::F12), Code::F12),
        " " | "Space" => (Key::Character(" ".to_owned()), Code::Space),
        other => match other.parse::<NamedKey>() {
            Ok(named) => (Key::Named(named), Code::Unidentified),
            Err(_) => (Key::Character(other.to_owned()), Code::Unidentified),
        },
    };
    HeadlessKeyboardData {
        key: parsed_key,
        code,
        modifiers: Modifiers::empty(),
        ..Default::default()
    }
}
