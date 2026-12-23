use std::collections::HashMap;
use std::ops::Range;
#[cfg(target_arch = "wasm32")]
use std::sync::RwLock;

use dioxus::prelude::*;

use crate::html_scan::{Edits, Token, Tokens};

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

// [spec:frosh:req:ssr.head-dedup]
pub fn compute_head_dedup_key(raw_element: &str) -> Option<String> {
    let tag = Tokens::new(raw_element).find_map(|token| match token {
        Token::Open(tag) => Some(tag),
        _ => None,
    })?;
    let value = |name: &str| {
        tag.attr(name)
            .map(|attr| attr.value)
            .filter(|value| !value.is_empty())
    };

    if tag.is("title") {
        return Some("title".to_owned());
    }
    if let Some(key) = value("data-frosh-key").or_else(|| value("key")) {
        return Some(format!("key:{key}"));
    }
    if let Some(id) = value("id") {
        return Some(format!("id:{id}"));
    }
    if tag.is("meta") {
        if let Some(name) = value("name") {
            return Some(format!("meta:name:{}", name.to_ascii_lowercase()));
        }
        if let Some(property) = value("property") {
            return Some(format!("meta:property:{}", property.to_ascii_lowercase()));
        }
    }
    if tag.is("link") && value("rel").is_some_and(|rel| rel.eq_ignore_ascii_case("canonical")) {
        return Some("link:canonical".to_owned());
    }
    None
}

/// The elements at the top level of `fragment`. One that is never closed runs
/// to the end of it, as it would in a browser.
// [spec:frosh:req:ssr.html-scanning]
pub fn split_head_elements(fragment: &str) -> Vec<HeadElement> {
    let mut elements = Vec::new();
    let mut tokens = Tokens::new(fragment);
    while let Some(token) = tokens.next() {
        let Token::Open(tag) = token else {
            continue;
        };
        let end = if tag.is_empty {
            tag.end
        } else {
            tokens
                .close_of(tag)
                .map_or(fragment.len(), |close| close.end)
        };
        let raw = fragment[tag.start..end].to_owned();
        let dedup_key = compute_head_dedup_key(&raw);
        elements.push(HeadElement { raw, dedup_key });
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

const HEAD_MARKER: &str = "data-frosh-head";

// [spec:frosh:req:ssr.html-scanning]
fn take_head_templates(html: &str) -> Option<(String, Vec<HeadElement>)> {
    if !html.contains(HEAD_MARKER) {
        return None;
    }
    let mut edits = Edits::new(html);
    let mut collected = Vec::new();
    let mut tokens = Tokens::new(html);
    while let Some(token) = tokens.next() {
        let Token::Open(open) = token else {
            continue;
        };
        if !open.is("template") || !open.attr(HEAD_MARKER).is_some_and(|a| a.value == "true") {
            continue;
        }
        let Some(close) = tokens.close_of(open) else {
            break;
        };
        collected.extend(split_head_elements(&html[open.end..close.start]));
        edits.replace(open.start..close.end);
    }
    Some((edits.finish()?, collected))
}

pub fn extract_head_templates(html: &str) -> (String, Vec<HeadElement>) {
    take_head_templates(html).unwrap_or_else(|| (html.to_owned(), Vec::new()))
}

#[derive(Debug, Default)]
struct HeadPlace {
    /// The content of the page's `<head>`, or an empty range where the tags go
    /// without one.
    inner: Range<usize>,
    needs_element: bool,
}

// [spec:frosh:req:ssr.head-placement]
fn find_head_place(page: &str) -> HeadPlace {
    let mut place = HeadPlace::default();
    let mut tokens = Tokens::new(page);
    for token in tokens.by_ref() {
        match token {
            Token::Doctype { end } => place.inner = end..end,
            Token::Open(tag) if tag.is("html") => {
                place.inner = tag.end..tag.end;
                place.needs_element = true;
            }
            Token::Open(tag) if tag.is("head") => {
                place.inner = tag.end..tag.end;
                place.needs_element = false;
                break;
            }
            Token::Open(tag) if tag.is("body") => return place,
            _ => {}
        }
    }
    // A page may leave out `</head>`, and the head then ends at the body.
    let end = tokens.find_map(|token| match token {
        Token::Close(tag) if tag.is("head") => Some(tag.start),
        Token::Open(tag) if tag.is("body") => Some(tag.start),
        _ => None,
    });
    place.inner.end = end.unwrap_or(place.inner.start);
    place
}

/// What is inside the page's `<head>`, which is nothing if it has none.
// [spec:frosh:req:ssr.html-scanning]
pub fn head_content(page: &str) -> &str {
    &page[find_head_place(page).inner]
}

// [spec:frosh:req:ssr.head-dedup]
pub fn inject_head_into_document(html: String) -> String {
    let Some((page, collected)) = take_head_templates(&html) else {
        return html;
    };
    if collected.is_empty() {
        return page;
    }

    let place = find_head_place(&page);
    let mut elements = split_head_elements(&page[place.inner.clone()]);
    elements.extend(collected);
    let mut edits = Edits::new(&page);
    let head = edits.replace(place.inner);
    if place.needs_element {
        head.push_str("<head>");
    }
    for element in deduplicate_head_elements(elements) {
        head.push_str(&element.raw);
    }
    if place.needs_element {
        head.push_str("</head>");
    }
    edits.finish().unwrap_or(page)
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

    // [spec:frosh:req:ssr.html-scanning/test]
    #[test]
    fn head_templates_are_only_taken_from_markup() -> Result<(), String> {
        struct Report {
            pages: Vec<(String, &'static str)>,
        }

        fn produce() -> Report {
            const TEXT: [&str; 4] = [
                "<head></head><!-- <template data-frosh-head=\"true\"><title>x</title></template> -->",
                "<head></head><style>/* <template data-frosh-head=\"true\"><title>x</title></template> */</style>",
                "<head></head><script>t='<template data-frosh-head=\"true\"><title>x</title></template>'</script>",
                "<head></head><p title='<template data-frosh-head=\"true\"><title>x</title></template>'>t</p>",
            ];
            const PAGE: (&str, &str) = (
                concat!(
                    "<HEAD><TITLE>Old</TITLE><meta name=description content='a > b'></HEAD>",
                    "<template data-frosh-head=\"true\"><title>New</title>",
                    "<meta name=\"description\" content=\"new\">",
                    "<noscript><template><i>n</i></template></noscript></template><p>x</p>",
                ),
                concat!(
                    "<HEAD><title>New</title><meta name=\"description\" content=\"new\">",
                    "<noscript><template><i>n</i></template></noscript></HEAD><p>x</p>",
                ),
            );
            let pages = [PAGE]
                .into_iter()
                .chain(TEXT.map(|html| (html, html)))
                .map(|(page, expected)| (inject_head_into_document(page.to_owned()), expected))
                .collect();
            Report { pages }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            for (found, expected) in pages {
                if found != expected {
                    return Err(format!("expected {expected}\n     got {found}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:ssr.head-placement/test]
    #[test]
    fn head_tags_land_inside_any_document() -> Result<(), String> {
        struct Report {
            pages: Vec<(String, &'static str)>,
        }

        fn produce() -> Report {
            let pages = [
                (
                    "<!doctype html><html lang=en><body><header>H</header>HEAD</body></html>",
                    "<!doctype html><html lang=en><head><title>T</title></head><body><header>H</header></body></html>",
                ),
                (
                    "<!doctype html><header>H</header>HEAD",
                    "<!doctype html><title>T</title><header>H</header>",
                ),
                (
                    "<header>H</header>HEAD",
                    "<title>T</title><header>H</header>",
                ),
                (
                    "<html><head><title>Old</title><body>HEAD</body></html>",
                    "<html><head><title>T</title><body></body></html>",
                ),
                (
                    "<html><head><i>HEAD</html>",
                    "<html><head><title>T</title><i></html>",
                ),
            ]
            .map(|(page, expected)| {
                let page = page.replace(
                    "HEAD",
                    "<template data-frosh-head=\"true\"><title>T</title></template>",
                );
                (inject_head_into_document(page), expected)
            })
            .to_vec();
            Report { pages }
        }

        fn assert_report(Report { pages }: Report) -> Result<(), String> {
            for (found, expected) in pages {
                if found != expected {
                    return Err(format!("expected {expected}\n     got {found}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
