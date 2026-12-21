use std::collections::HashMap;
#[cfg(target_arch = "wasm32")]
use std::sync::RwLock;

use dioxus::prelude::*;

#[cfg(target_arch = "wasm32")]
static CLIENT_HEAD_SYNC: RwLock<Option<fn()>> = RwLock::new(None);

#[cfg(target_arch = "wasm32")]
pub fn register_client_head_sync(sync_fn: fn()) {
    if let Ok(mut guard) = CLIENT_HEAD_SYNC.write() {
        *guard = Some(sync_fn);
    }
}

#[cfg(target_arch = "wasm32")]
pub fn notify_client_head_sync() {
    if let Ok(guard) = CLIENT_HEAD_SYNC.read()
        && let Some(f) = *guard
    {
        f();
    }
}

// [spec:frosh:def:ssr.head-component]
#[component]
pub fn Head(children: Element) -> Element {
    #[cfg(not(target_arch = "wasm32"))]
    {
        rsx! {
            template { "data-frosh-head": "true",
                {children}
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    {
        use_effect(move || {
            notify_client_head_sync();
        });
        rsx! {
            template {
                "data-frosh-client-head": "true",
                onmounted: move |_| notify_client_head_sync(),
                {children}
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadElement {
    pub raw: String,
    pub dedup_key: Option<String>,
}

fn find_attr_value(tag_open: &str, name: &str) -> Option<String> {
    let bytes = tag_open.as_bytes();
    let needle = format!("{name}=\"");
    let mut pos = 0;
    while let Some(rel) = tag_open[pos..].find(&needle) {
        let abs = pos + rel;
        let boundary_ok = abs == 0 || bytes[abs - 1].is_ascii_whitespace();
        if !boundary_ok {
            pos = abs + needle.len();
            continue;
        }
        let val_start = abs + needle.len();
        let rel_end = tag_open[val_start..].find('"')?;
        return Some(tag_open[val_start..val_start + rel_end].to_owned());
    }
    None
}

fn parse_tag_name(raw: &str) -> Option<String> {
    let after_lt = raw.strip_prefix('<')?;
    let name: String = after_lt
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    if name.is_empty() {
        None
    } else {
        Some(name.to_ascii_lowercase())
    }
}

// [spec:frosh:req:ssr.head-dedup]
pub fn compute_head_dedup_key(raw_element: &str) -> Option<String> {
    let open_end = raw_element.find('>')?;
    let open_tag = &raw_element[..=open_end];
    let tag_name = parse_tag_name(open_tag)?;

    if tag_name == "title" {
        return Some("title".to_owned());
    }
    if let Some(k) =
        find_attr_value(open_tag, "data-frosh-key").or_else(|| find_attr_value(open_tag, "key"))
    {
        return Some(format!("key:{k}"));
    }
    if let Some(id) = find_attr_value(open_tag, "id") {
        return Some(format!("id:{id}"));
    }
    if tag_name == "meta" {
        if let Some(name) = find_attr_value(open_tag, "name") {
            return Some(format!("meta:name:{}", name.to_ascii_lowercase()));
        }
        if let Some(prop) = find_attr_value(open_tag, "property") {
            return Some(format!("meta:property:{}", prop.to_ascii_lowercase()));
        }
    }
    if tag_name == "link"
        && let Some(rel) = find_attr_value(open_tag, "rel")
        && rel.eq_ignore_ascii_case("canonical")
    {
        return Some("link:canonical".to_owned());
    }
    None
}

fn is_void_head_tag(tag: &str) -> bool {
    matches!(tag, "meta" | "link" | "base")
}

pub fn split_head_elements(fragment: &str) -> Vec<HeadElement> {
    let mut elements = Vec::new();
    let mut pos = 0;
    while let Some(rel_lt) = fragment[pos..].find('<') {
        let start = pos + rel_lt;
        let rest = &fragment[start..];
        if rest.starts_with("<!--") {
            if let Some(end_c) = rest.find("-->") {
                pos = start + end_c + 3;
                continue;
            }
            break;
        }
        if rest.starts_with("</") {
            if let Some(gt) = rest.find('>') {
                pos = start + gt + 1;
                continue;
            }
            break;
        }
        let Some(gt) = rest.find('>') else {
            break;
        };
        let open_end = start + gt + 1;
        let open_slice = &fragment[start..open_end];
        let Some(tag_name) = parse_tag_name(open_slice) else {
            pos = open_end;
            continue;
        };

        let elem_end = if open_slice.ends_with("/>") || is_void_head_tag(&tag_name) {
            open_end
        } else {
            let close_tag = format!("</{tag_name}>");
            if let Some(rel_close) = fragment[open_end..].find(&close_tag) {
                open_end + rel_close + close_tag.len()
            } else {
                open_end
            }
        };

        let raw = fragment[start..elem_end].to_owned();
        let dedup_key = compute_head_dedup_key(&raw);
        elements.push(HeadElement { raw, dedup_key });
        pos = elem_end;
    }
    elements
}

// [spec:frosh:req:ssr.head-dedup]
pub fn deduplicate_head_elements(elements: Vec<HeadElement>) -> Vec<HeadElement> {
    let mut out: Vec<Option<HeadElement>> = Vec::with_capacity(elements.len());
    let mut key_positions: HashMap<String, usize> = HashMap::new();

    for elem in elements {
        if let Some(key) = &elem.dedup_key {
            if let Some(&prev_idx) = key_positions.get(key) {
                out[prev_idx] = None;
            }
            let idx = out.len();
            key_positions.insert(key.clone(), idx);
            out.push(Some(elem));
        } else {
            out.push(Some(elem));
        }
    }

    out.into_iter().flatten().collect()
}

const HEAD_OPEN_MARKER: &str = "<template data-frosh-head=\"true\">";
const TEMPLATE_CLOSE: &str = "</template>";

pub fn extract_head_templates(html: &str) -> (String, Vec<HeadElement>) {
    if !html.contains(HEAD_OPEN_MARKER) {
        return (html.to_owned(), Vec::new());
    }
    let mut stripped = String::with_capacity(html.len());
    let mut collected = Vec::new();
    let mut pos = 0;

    while let Some(rel_start) = html[pos..].find(HEAD_OPEN_MARKER) {
        let start = pos + rel_start;
        stripped.push_str(&html[pos..start]);
        let inner_start = start + HEAD_OPEN_MARKER.len();
        let Some(rel_end) = html[inner_start..].find(TEMPLATE_CLOSE) else {
            stripped.push_str(&html[start..]);
            return (stripped, collected);
        };
        let inner_end = inner_start + rel_end;
        let inner = &html[inner_start..inner_end];
        collected.extend(split_head_elements(inner));
        pos = inner_end + TEMPLATE_CLOSE.len();
    }
    stripped.push_str(&html[pos..]);
    (stripped, collected)
}

fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w.eq_ignore_ascii_case(n))
}

// [spec:frosh:req:ssr.head-dedup]
pub fn inject_head_into_document(html: String) -> String {
    let (body_stripped, collected) = extract_head_templates(&html);
    if collected.is_empty() {
        return body_stripped;
    }

    if let Some(head_open_start) = find_ascii_case_insensitive(&body_stripped, "<head")
        && let Some(rel_gt) = body_stripped[head_open_start..].find('>')
    {
        let head_inner_start = head_open_start + rel_gt + 1;
        if let Some(rel_close) =
            find_ascii_case_insensitive(&body_stripped[head_inner_start..], "</head>")
        {
            let head_close_start = head_inner_start + rel_close;
            let existing_inner = &body_stripped[head_inner_start..head_close_start];
            let mut combined = split_head_elements(existing_inner);
            combined.extend(collected);
            let deduped = deduplicate_head_elements(combined);
            let merged_len: usize = deduped.iter().map(|e| e.raw.len()).sum();
            let mut out =
                String::with_capacity(body_stripped.len() - existing_inner.len() + merged_len);
            out.push_str(&body_stripped[..head_inner_start]);
            for elem in deduped {
                out.push_str(&elem.raw);
            }
            out.push_str(&body_stripped[head_close_start..]);
            return out;
        }
    }

    let deduped = deduplicate_head_elements(collected);
    let head_len: usize = deduped.iter().map(|e| e.raw.len()).sum();
    let mut out = String::with_capacity(head_len + body_stripped.len());
    for elem in deduped {
        out.push_str(&elem.raw);
    }
    out.push_str(&body_stripped);
    out
}

#[cfg(test)]
mod tests {
    use super::{deduplicate_head_elements, inject_head_into_document, split_head_elements};

    // [spec:frosh:req:ssr.head-dedup/test]
    #[test]
    fn head_deduplicates_title_meta_canonical_id_and_key() {
        let html = concat!(
            "<html><head>",
            "<title>Shell Title</title>",
            "<meta name=\"description\" content=\"shell\"/>",
            "<link rel=\"canonical\" href=\"https://a.example/old\"/>",
            "<meta id=\"theme\" content=\"light\"/>",
            "</head><body>",
            "<template data-frosh-head=\"true\">",
            "<title>Layout Title</title>",
            "<meta property=\"og:title\" content=\"Layout OG\"/>",
            "<script data-frosh-key=\"analytics\" src=\"/a1.js\"></script>",
            "</template>",
            "<main>",
            "<template data-frosh-head=\"true\">",
            "<title>Page Title</title>",
            "<meta name=\"description\" content=\"page\"/>",
            "<meta property=\"og:title\" content=\"Page OG\"/>",
            "<link rel=\"canonical\" href=\"https://a.example/new\"/>",
            "<meta id=\"theme\" content=\"dark\"/>",
            "<script data-frosh-key=\"analytics\" src=\"/a2.js\"></script>",
            "</template>",
            "<h1>Hello</h1>",
            "</main></body></html>"
        )
        .to_owned();

        let rendered = inject_head_into_document(html);
        assert!(!rendered.contains("data-frosh-head"));
        assert!(!rendered.contains("Shell Title"));
        assert!(!rendered.contains("Layout Title"));
        assert!(rendered.contains("<title>Page Title</title>"));
        assert!(!rendered.contains("content=\"shell\""));
        assert!(rendered.contains("content=\"page\""));
        assert!(!rendered.contains("Layout OG"));
        assert!(rendered.contains("Page OG"));
        assert!(!rendered.contains("/old"));
        assert!(rendered.contains("/new"));
        assert!(!rendered.contains("content=\"light\""));
        assert!(rendered.contains("content=\"dark\""));
        assert!(!rendered.contains("/a1.js"));
        assert!(rendered.contains("/a2.js"));
        assert!(rendered.contains("<main><h1>Hello</h1></main>"));

        let extra =
            split_head_elements("<meta charset=\"utf-8\"><link rel=\"icon\" href=\"/a.ico\">");
        assert_eq!(deduplicate_head_elements(extra).len(), 2);
    }
}
