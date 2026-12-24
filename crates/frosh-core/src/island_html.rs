//! How islands, their slots and their state are written into a page.

use crate::html_scan::{is_wrapper_name, shell_ends};
use crate::island::{FroshPageState, SlotTemplate};

pub(crate) struct RenderedIsland {
    pub(crate) id: usize,
    pub(crate) name: String,
    pub(crate) wrapper: Option<String>,
    pub(crate) key: Option<String>,
    pub(crate) html: String,
}

pub(crate) struct RenderedJsIsland {
    pub(crate) id: usize,
    pub(crate) module: String,
    pub(crate) export: Option<String>,
    pub(crate) wrapper: Option<String>,
    pub(crate) key: Option<String>,
    pub(crate) has_ssr: bool,
    pub(crate) html: String,
}

fn write_escaped_attr(out: &mut String, value: &str) {
    if !value.contains(['&', '"', '<', '>']) {
        out.push_str(value);
        return;
    }
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
}

/// The wrapper goes into the page as it is, so one that is not a usable name
/// must not get there. It may come from data, so the page renders without it.
// [spec:frosh:req:islands.wrapper-names]
fn usable_wrapper<'a>(wrapper: Option<&'a str>, island: &str) -> Option<&'a str> {
    let usable = wrapper.filter(|name| is_wrapper_name(name));
    if usable != wrapper {
        tracing::error!(
            island,
            wrapper,
            "an island's wrapper must be the lowercase name of an element that holds markup; \
             using the default"
        );
    }
    usable
}

pub(crate) fn write_wrapper_html(out: &mut String, island: &RenderedIsland, html: &str) {
    use std::fmt::Write;
    let wrapper = usable_wrapper(island.wrapper.as_deref(), &island.name);
    let tag = wrapper.unwrap_or("frosh-island");
    out.push('<');
    out.push_str(tag);
    out.push_str(" data-frosh-island=\"");
    write_escaped_attr(out, &island.name);
    let _ = write!(out, "\" data-frosh-id=\"{}\"", island.id);
    if let Some(k) = &island.key
        && !k.is_empty()
    {
        out.push_str(" data-frosh-key=\"");
        write_escaped_attr(out, k);
        out.push('"');
    }
    if wrapper.is_none() {
        out.push_str(" style=\"display:contents\"");
    }
    out.push('>');
    out.push_str(html);
    out.push_str("</");
    out.push_str(tag);
    out.push('>');
}

pub(crate) fn write_js_wrapper_html(out: &mut String, island: &RenderedJsIsland, html: &str) {
    use std::fmt::Write;
    let wrapper = usable_wrapper(island.wrapper.as_deref(), &island.module);
    let tag = wrapper.unwrap_or("frosh-js-island");
    out.push('<');
    out.push_str(tag);
    out.push_str(" data-frosh-js-island=\"");
    write_escaped_attr(out, &island.module);
    let _ = write!(out, "\" data-frosh-js-id=\"{}\"", island.id);
    if let Some(e) = &island.export
        && !e.is_empty()
    {
        out.push_str(" data-frosh-js-export=\"");
        write_escaped_attr(out, e);
        out.push('"');
    }
    if island.has_ssr {
        out.push_str(" data-frosh-js-ssr=\"true\"");
    }
    if let Some(k) = &island.key
        && !k.is_empty()
    {
        out.push_str(" data-frosh-key=\"");
        write_escaped_attr(out, k);
        out.push('"');
    }
    if wrapper.is_none() {
        out.push_str(" style=\"display:contents\"");
    }
    out.push('>');
    out.push_str(html);
    out.push_str("</");
    out.push_str(tag);
    out.push('>');
}

fn insert_at_body_end(mut html: String, piece: &str) -> String {
    html.insert_str(shell_ends(&html).body.unwrap_or(html.len()), piece);
    html
}

// [spec:frosh:req:islands.slot-reviver+2]
pub fn append_slot_templates(html: String, slots: &[SlotTemplate]) -> String {
    use std::fmt::Write;
    if slots.is_empty() {
        return html;
    }
    let mut templates = String::new();
    for SlotTemplate { id, html } in slots {
        let _ = write!(
            &mut templates,
            "<template data-frosh-slot=\"{id}\">{html}</template>"
        );
    }
    insert_at_body_end(html, &templates)
}

pub fn format_state_script(state: &FroshPageState) -> Option<String> {
    if state.is_empty() {
        return None;
    }
    let json = serde_json::to_string(state).unwrap_or_else(|_| "{}".to_owned());
    let safe = escape_json_for_script(&json);
    Some(format!(
        "<script id=\"__FROSH_STATE__\" type=\"application/json\">{safe}</script>"
    ))
}

pub fn inject_state_script(html: String, state: &FroshPageState) -> String {
    match format_state_script(state) {
        Some(script) => insert_at_body_end(html, &script),
        None => html,
    }
}

pub fn escape_json_for_script(json: &str) -> String {
    if !json.contains(['<', '>', '\u{2028}', '\u{2029}']) {
        return json.to_owned();
    }
    let mut out = String::with_capacity(json.len() + 16);
    for ch in json.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            other => out.push(other),
        }
    }
    out
}
